//! Parallel directory walk and size model.
//!
//! Size model for a directory D:
//! - `alloc`: allocated bytes, counted like `du` (each clone in full, a hard-linked file one time).
//! - `reclaim`: bytes that become free when D is deleted (minimum).
//! - `uncertain`: more bytes that possibly become free (changed clones; partner not known).
//! - `shared_out`: bytes in D that are also used by clones or hard links outside D.
use crate::sys::{self, Entry};
use crate::tree::{Node, F_CLONE, F_COMPRESSED, F_DATALESS, F_DIR, F_FILE, F_HARDLINK, F_OTHER_VOLUME, F_SPARSE, F_UNREADABLE};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

pub struct Options { pub threads: usize, pub background: bool, pub min_file: u64 }

pub struct ScanOut {
    pub nodes: Vec<Node>,
    pub names: Vec<u8>,
    pub unscanned: Vec<crate::tree::Unread>,
    pub entries: u64,
    pub dirs: u64,
    pub skipped_other: u32,
    pub skipped_dataless: u32,
}

const NO_PARENT: u32 = u32::MAX;
const HARDLINK_KEY: u64 = 1 << 63;

struct Raw { parent: u32, name_off: u32, logical: u64, alloc: u64, reclaim: u64, uncertain: u64, shared_out: u64, files: u32, name_len: u16, flags: u16 }

/// One member of a group that shares blocks (clone set or hard-link set).
struct Shared { key: u64, bytes: u64, alloc: u64, logical: u64, dir: u32, expected: u32 }

struct Job { id: u32, parent: u32, path: Vec<u8>, name_len: usize }

#[derive(Default)]
struct Local { nodes: Vec<(u32, Raw)>, names: Vec<u8>, shared: Vec<Shared>, unread: Vec<(u32, i32)>, entries: u64, dirs: u64, other: u32, dataless: u32 }

struct Queue { jobs: Vec<Job>, active: usize }

struct Ctx { q: Mutex<Queue>, cv: Condvar, waiting: AtomicUsize, next_id: AtomicU32, min_file: u64 }

impl Local {
    fn name(&mut self, n: &[u8]) -> (u32, u16) {
        let off = self.names.len() as u32;
        let n = &n[..n.len().min(u16::MAX as usize)];
        self.names.extend_from_slice(n);
        (off, n.len() as u16)
    }
}

fn process(job: Job, ctx: &Ctx, l: &mut Local, stack: &mut Vec<Job>, buf: &mut [u8]) {
    let Job { id, parent, mut path, name_len } = job;
    let (name_off, nlen) = { let s = path.len() - name_len; let n = path[s..].to_vec(); l.name(&n) };
    let mut me = Raw { parent, name_off, logical: 0, alloc: 0, reclaim: 0, uncertain: 0, shared_out: 0, files: 0, name_len: nlen, flags: F_DIR };
    l.dirs += 1;
    path.push(0);
    let fd = unsafe { libc::open(path.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    path.pop();
    if fd < 0 {
        me.flags |= F_UNREADABLE;
        l.unread.push((id, sys::errno()));
        l.nodes.push((id, me));
        return;
    }
    loop {
        let n = match sys::read_dir_bulk(fd, buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => { me.flags |= F_UNREADABLE; l.unread.push((id, e)); break; }
        };
        let mut p = 0;
        for _ in 0..n {
            let (e, len) = sys::parse_entry(buf, p);
            p += len;
            l.entries += 1;
            if e.typ == sys::VDIR {
                let cid = ctx.next_id.fetch_add(1, Ordering::Relaxed);
                let skip = if e.mount & 0x3 != 0 { l.other += 1; F_OTHER_VOLUME } else if e.flags & sys::SF_DATALESS != 0 { l.dataless += 1; F_DATALESS } else { 0 };
                if skip != 0 || e.err != 0 {
                    let (off, nl) = l.name(e.name);
                    let mut flags = F_DIR | skip;
                    if e.err != 0 { flags |= F_UNREADABLE; l.unread.push((cid, e.err as i32)); }
                    l.nodes.push((cid, Raw { parent: id, name_off: off, logical: 0, alloc: 0, reclaim: 0, uncertain: 0, shared_out: 0, files: 0, name_len: nl, flags }));
                    continue;
                }
                let mut cp = Vec::with_capacity(path.len() + 1 + e.name.len() + 1);
                cp.extend_from_slice(&path);
                if cp.last() != Some(&b'/') { cp.push(b'/'); }
                cp.extend_from_slice(e.name);
                stack.push(Job { id: cid, parent: id, path: cp, name_len: e.name.len() });
            } else {
                file(&e, id, ctx, l, &mut me);
            }
        }
    }
    unsafe { libc::close(fd) };
    l.nodes.push((id, me));
}

#[inline]
fn file(e: &Entry, dir: u32, ctx: &Ctx, l: &mut Local, me: &mut Raw) {
    me.files += 1;
    if e.err != 0 {
        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
        let (off, nl) = l.name(e.name);
        l.unread.push((id, e.err as i32));
        l.nodes.push((id, Raw { parent: dir, name_off: off, logical: 0, alloc: 0, reclaim: 0, uncertain: 0, shared_out: 0, files: 1, name_len: nl, flags: F_FILE | F_UNREADABLE }));
        return;
    }
    let may_share = e.ext & sys::EF_MAY_SHARE_BLOCKS != 0 || e.refcnt > 1;
    let private = if may_share { e.private.min(e.alloc) } else { e.alloc };
    let shared = e.alloc - private;
    let hard = e.typ == sys::VREG && e.nlink > 1;
    let mut flags = F_FILE;
    if hard {
        flags |= F_HARDLINK;
        l.shared.push(Shared { key: e.fileid | HARDLINK_KEY, bytes: private, alloc: e.alloc, logical: e.total, dir, expected: e.nlink });
    } else {
        me.logical += e.total;
        me.alloc += e.alloc;
        me.reclaim += private;
        if shared > 0 {
            flags |= F_CLONE;
            if e.refcnt > 1 {
                l.shared.push(Shared { key: e.cloneid & !HARDLINK_KEY, bytes: shared, alloc: 0, logical: 0, dir, expected: e.refcnt });
            } else {
                me.uncertain += shared;
            }
        }
    }
    if e.alloc >= ctx.min_file {
        if e.flags & sys::UF_COMPRESSED != 0 { flags |= F_COMPRESSED; }
        if e.flags & sys::SF_DATALESS != 0 { flags |= F_DATALESS; }
        if e.ext & sys::EF_IS_SPARSE != 0 { flags |= F_SPARSE; }
        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
        let (off, nl) = l.name(e.name);
        // A file alone: only its private blocks become free. A hard-linked name alone frees nothing.
        let (reclaim, shared_out) = if hard { (0, e.alloc) } else { (private, shared) };
        l.nodes.push((id, Raw { parent: dir, name_off: off, logical: e.total, alloc: e.alloc, reclaim, uncertain: 0, shared_out, files: 1, name_len: nl, flags }));
    }
}

fn worker(ctx: &Ctx, background: bool) -> Local {
    if background { sys::set_background(); }
    let mut l = Local::default();
    let mut stack: Vec<Job> = Vec::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let job = {
            let mut g = ctx.q.lock().unwrap();
            loop {
                if let Some(j) = g.jobs.pop() { g.active += 1; break Some(j); }
                if g.active == 0 { ctx.cv.notify_all(); break None; }
                ctx.waiting.fetch_add(1, Ordering::Relaxed);
                g = ctx.cv.wait(g).unwrap();
                ctx.waiting.fetch_sub(1, Ordering::Relaxed);
            }
        };
        let Some(job) = job else { return l };
        stack.push(job);
        while let Some(j) = stack.pop() {
            process(j, ctx, &mut l, &mut stack, &mut buf);
            if stack.len() > 1 && ctx.waiting.load(Ordering::Relaxed) > 0 {
                // Give the oldest half (nearest to the root, largest subtrees) to idle threads.
                let half = stack.len() / 2;
                let mut g = ctx.q.lock().unwrap();
                g.jobs.extend(stack.drain(..half));
                drop(g);
                ctx.cv.notify_all();
            }
        }
        let mut g = ctx.q.lock().unwrap();
        g.active -= 1;
        if g.active == 0 && g.jobs.is_empty() { ctx.cv.notify_all(); }
    }
}

pub fn scan(root: &[u8], opt: &Options) -> ScanOut {
    let ctx = Ctx {
        q: Mutex::new(Queue { jobs: vec![Job { id: 0, parent: NO_PARENT, path: root.to_vec(), name_len: root.len() }], active: 0 }),
        cv: Condvar::new(),
        waiting: AtomicUsize::new(0),
        next_id: AtomicU32::new(1),
        min_file: opt.min_file,
    };
    let locals: Vec<Local> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..opt.threads.max(1)).map(|_| s.spawn(|| worker(&ctx, opt.background))).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    build(locals, ctx.next_id.load(Ordering::Relaxed) as usize)
}

fn build(locals: Vec<Local>, count: usize) -> ScanOut {
    let mut out = ScanOut { nodes: Vec::new(), names: Vec::new(), unscanned: Vec::new(), entries: 0, dirs: 0, skipped_other: 0, skipped_dataless: 0 };
    // 1. Merge the per-thread results into one table, indexed by node ID.
    let mut raw: Vec<Raw> = Vec::with_capacity(count);
    raw.resize_with(count, || Raw { parent: NO_PARENT, name_off: 0, logical: 0, alloc: 0, reclaim: 0, uncertain: 0, shared_out: 0, files: 0, name_len: 0, flags: 0 });
    let mut names: Vec<u8> = Vec::with_capacity(locals.iter().map(|l| l.names.len()).sum());
    let mut shared: Vec<Shared> = Vec::with_capacity(locals.iter().map(|l| l.shared.len()).sum());
    let mut unread: Vec<(u32, i32)> = Vec::new();
    for mut l in locals {
        let base = names.len() as u32;
        names.append(&mut l.names);
        for (id, mut r) in l.nodes.drain(..) { r.name_off += base; raw[id as usize] = r; }
        shared.append(&mut l.shared);
        unread.append(&mut l.unread);
        out.entries += l.entries;
        out.dirs += l.dirs;
        out.skipped_other += l.other;
        out.skipped_dataless += l.dataless;
    }
    // 2. Sum directories upward. A child ID is always larger than its parent ID.
    for i in (1..count).rev() {
        if raw[i].flags & F_DIR == 0 { continue; }
        let p = raw[i].parent as usize;
        if p >= count { continue; }
        let (l, a, r, u, f) = (raw[i].logical, raw[i].alloc, raw[i].reclaim, raw[i].uncertain, raw[i].files);
        let pr = &mut raw[p];
        pr.logical += l; pr.alloc += a; pr.reclaim += r; pr.uncertain += u; pr.files = pr.files.saturating_add(f);
    }
    // 3. Groups that share blocks. For each directory above a member:
    //    all members inside -> the shared bytes are reclaimable; if not -> shared with outside.
    shared.sort_unstable_by_key(|s| (s.key, s.dir));
    let mut stamp = vec![0u32; count];
    let mut cnt = vec![0u32; count];
    let mut visited: Vec<u32> = Vec::new();
    let (mut i, mut g) = (0usize, 0u32);
    while i < shared.len() {
        let mut j = i;
        while j < shared.len() && shared[j].key == shared[i].key { j += 1; }
        g += 1;
        visited.clear();
        let hard = shared[i].key & HARDLINK_KEY != 0;
        let mut bytes = 0u64;
        for s in &shared[i..j] {
            bytes = bytes.max(s.bytes);
            let mut d = s.dir;
            while d != NO_PARENT {
                let di = d as usize;
                if stamp[di] != g { stamp[di] = g; cnt[di] = 0; visited.push(d); }
                cnt[di] += 1;
                d = raw[di].parent;
            }
        }
        let expected = shared[i].expected;
        for &d in &visited {
            let r = &mut raw[d as usize];
            if hard { r.alloc += shared[i].alloc; r.logical += shared[i].logical; }
            if cnt[d as usize] >= expected { r.reclaim += bytes; } else { r.shared_out += bytes; }
        }
        i = j;
    }
    drop((shared, stamp, cnt));
    // 4. New order: breadth first, children together, largest reclaimable first.
    let mut deg = vec![0u32; count + 1];
    for r in raw.iter().skip(1) { if (r.parent as usize) < count { deg[r.parent as usize + 1] += 1; } }
    for k in 0..count { deg[k + 1] += deg[k]; }
    let mut kids = vec![0u32; deg[count] as usize];
    let mut fill = deg.clone();
    for (k, r) in raw.iter().enumerate().skip(1) {
        if (r.parent as usize) < count { kids[fill[r.parent as usize] as usize] = k as u32; fill[r.parent as usize] += 1; }
    }
    drop(fill);
    let mut order: Vec<u32> = Vec::with_capacity(count);
    let mut newid = vec![0u32; count];
    order.push(0);
    out.nodes.reserve_exact(count);
    out.names.reserve_exact(names.len());
    let mut head = 0;
    while head < order.len() {
        let o = order[head] as usize;
        let ch = &mut kids[deg[o] as usize..deg[o + 1] as usize];
        let nm = |k: u32| { let r = &raw[k as usize]; &names[r.name_off as usize..r.name_off as usize + r.name_len as usize] };
        ch.sort_unstable_by(|&a, &b| {
            let (x, y) = (&raw[a as usize], &raw[b as usize]);
            y.reclaim.cmp(&x.reclaim).then(y.alloc.cmp(&x.alloc)).then_with(|| nm(a).cmp(nm(b)))
        });
        let first = order.len() as u32;
        for &c in ch.iter() { newid[c as usize] = order.len() as u32; order.push(c); }
        let r = &raw[o];
        let name_off = out.names.len() as u32;
        out.names.extend_from_slice(&names[r.name_off as usize..r.name_off as usize + r.name_len as usize]);
        out.nodes.push(Node {
            logical: r.logical, alloc: r.alloc, reclaim: r.reclaim, uncertain: r.uncertain, shared_out: r.shared_out,
            parent: if head == 0 { NO_PARENT } else { newid[r.parent as usize] },
            first_child: first, child_count: ch.len() as u32, name_off, files: r.files, name_len: r.name_len, flags: r.flags,
        });
        head += 1;
    }
    out.unscanned = unread.into_iter().map(|(id, e)| crate::tree::Unread { id: newid[id as usize], errno: e }).collect();
    out.unscanned.sort_unstable();
    out
}
