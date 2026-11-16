//! Parallel directory walk and the APFS size model.
//!
//! Values for a directory D:
//! - `alloc`: allocated bytes, counted like `du` (each clone in full, a hard-linked file one time).
//! - `reclaim`: bytes that become free when D is deleted and no snapshot holds them.
//! - `uncertain`: more bytes that possibly become free (only in a scan that is not a full volume).
//! - `shared_out`: bytes in D that files outside D also use (clones, hard links).
//!
//! How sharing is found:
//! - A file that cannot share blocks: all its allocated bytes are reclaimable.
//! - A file that can share blocks (clone flag): its physical extents are read. Blocks with the
//!   same physical address are the same blocks. A block becomes free only when all its owners
//!   are deleted.
//! - A set of pure clones (identical extents) is one owner with N members. One member is mapped.
//! - A hard-linked file is one owner with N names.
use crate::sys::{self, Entry, ExtentReader};
use crate::tree::{Node, Unread, F_CLONE, F_COMPRESSED, F_DATALESS, F_DIR, F_FILE, F_HARDLINK, F_OTHER_VOLUME, F_SPARSE, F_UNREADABLE};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

pub struct Options {
    pub threads: usize,
    pub background: bool,
    pub min_file: u64,
    /// The scan root is the root of a volume: all owners of a block are in the scan.
    pub whole_volume: bool,
    /// Files that can share blocks and are smaller than this are not opened to read their extents.
    /// Their bytes go into the range (`uncertain`). 0 = map all files (exact, slower).
    pub map_min: u64,
}

#[derive(Default)]
pub struct Stats { pub entries: u64, pub dirs: u64, pub skipped_other: u32, pub skipped_dataless: u32, pub clone_files: u64, pub changed_clone_files: u64, pub hard_link_names: u64, pub extents: u64, pub unmapped_files: u64, pub small_not_mapped: u64 }

pub struct ScanOut { pub nodes: Vec<Node>, pub names: Vec<u8>, pub unscanned: Vec<Unread>, pub stats: Stats }

const NONE: u32 = u32::MAX;
const HARD_KEY: u64 = 1 << 63;
const PURE_KEY: u64 = 1 << 62;
const BLOCK: u64 = 4096;

struct Raw { parent: u32, name_off: u32, logical: u64, alloc: u64, reclaim: u64, uncertain: u64, shared_out: u64, files: u32, name_len: u16, flags: u16 }

fn raw(parent: u32, name: (u32, u16), flags: u16) -> Raw { Raw { parent, name_off: name.0, logical: 0, alloc: 0, reclaim: 0, uncertain: 0, shared_out: 0, files: 0, name_len: name.1, flags } }

#[derive(Clone, Copy, PartialEq)]
enum Kind { Hard, Pure, File }

/// One name of an owner of blocks. An owner is a hard-linked file, a set of pure clones, or one file.
struct Member { key: u64, alloc: u64, aux: u64, private: u64, dir: u32, node: u32, expected: u32, kind: Kind }

/// One physical run of blocks of an owner.
struct Ext { key: u64, start: u64, blocks: u32 }

/// `expect`: entry count of the directory, known from the listing of its parent (u32::MAX = not known).
struct Job { id: u32, parent: u32, path: Vec<u8>, name_len: usize, expect: u32 }

#[derive(Default)]
struct Local { nodes: Vec<(u32, Raw)>, names: Vec<u8>, members: Vec<Member>, exts: Vec<Ext>, mapped: HashSet<u64>, unread: Vec<(u32, i32)>, cname: Vec<u8>, st: Stats }

struct Queue { jobs: Vec<Job>, active: usize }

struct Ctx { q: Mutex<Queue>, cv: Condvar, waiting: AtomicUsize, next_id: AtomicU32, min_file: u64, map_min: u64 }

impl Local {
    fn name(&mut self, n: &[u8]) -> (u32, u16) {
        let off = self.names.len() as u32;
        let n = &n[..n.len().min(u16::MAX as usize)];
        self.names.extend_from_slice(n);
        (off, n.len() as u16)
    }
    /// Reads the physical extents of one file. Returns (mapped bytes, private bytes now).
    fn map(&mut self, dirfd: i32, e: &Entry, key: u64, want_private: bool) -> Option<(u64, u64)> {
        self.cname.clear();
        self.cname.extend_from_slice(e.name);
        self.cname.push(0);
        let r = ExtentReader::open(dirfd, &self.cname).ok()?;
        let first = self.exts.len();
        let mut mapped = 0u64;
        let exts = &mut self.exts;
        let ok = r.extents(e.total, |phys, len| {
            let start = phys / BLOCK;
            let mut blocks = (phys + len).div_ceil(BLOCK) - start;
            mapped += blocks * BLOCK;
            // Join with the run before it, if the two are contiguous.
            if let Some(last) = exts.last_mut() {
                if last.key == key && last.start + last.blocks as u64 == start && last.blocks as u64 + blocks <= u32::MAX as u64 {
                    last.blocks += blocks as u32;
                    return;
                }
            }
            let mut s = start;
            while blocks > 0 {
                let b = blocks.min(u32::MAX as u64);
                exts.push(Ext { key, start: s, blocks: b as u32 });
                s += b;
                blocks -= b;
            }
        });
        if !ok { self.exts.truncate(first); return None; }
        self.st.extents += (self.exts.len() - first) as u64;
        Some((mapped, if want_private { r.private_size() } else { 0 }))
    }
}

fn process(job: Job, ctx: &Ctx, l: &mut Local, stack: &mut Vec<Job>, buf: &mut [u8]) {
    let Job { id, parent, mut path, name_len, expect } = job;
    let nm = { let s = path.len() - name_len; let n = path[s..].to_vec(); l.name(&n) };
    let mut me = raw(parent, nm, F_DIR);
    l.st.dirs += 1;
    // An empty directory: no system call at all.
    if expect == 0 { l.nodes.push((id, me)); return; }
    let mut seen = 0u32;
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
        seen = seen.saturating_add(n as u32);
        let mut p = 0;
        for _ in 0..n {
            let (e, len) = sys::parse_entry(buf, p);
            p += len;
            l.st.entries += 1;
            if e.typ == sys::VDIR {
                let cid = ctx.next_id.fetch_add(1, Ordering::Relaxed);
                let skip = if e.mount & 0x3 != 0 { l.st.skipped_other += 1; F_OTHER_VOLUME } else if e.flags & sys::SF_DATALESS != 0 { l.st.skipped_dataless += 1; F_DATALESS } else { 0 };
                if skip != 0 || e.err != 0 {
                    let nm = l.name(e.name);
                    let mut flags = F_DIR | skip;
                    if e.err != 0 { flags |= F_UNREADABLE; l.unread.push((cid, e.err as i32)); }
                    l.nodes.push((cid, raw(id, nm, flags)));
                    continue;
                }
                let mut cp = Vec::with_capacity(path.len() + 1 + e.name.len() + 1);
                cp.extend_from_slice(&path);
                if cp.last() != Some(&b'/') { cp.push(b'/'); }
                cp.extend_from_slice(e.name);
                stack.push(Job { id: cid, parent: id, path: cp, name_len: e.name.len(), expect: e.entries });
            } else {
                file(&e, id, fd, ctx, l, &mut me);
            }
        }
        // All entries are read: do not make one more call only to get "end of directory".
        if seen >= expect { break; }
    }
    unsafe { libc::close(fd) };
    l.nodes.push((id, me));
}

#[inline]
fn file(e: &Entry, dir: u32, dirfd: i32, ctx: &Ctx, l: &mut Local, me: &mut Raw) {
    me.files += 1;
    if e.err != 0 {
        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
        let nm = l.name(e.name);
        l.unread.push((id, e.err as i32));
        let mut r = raw(dir, nm, F_FILE | F_UNREADABLE);
        r.files = 1;
        l.nodes.push((id, r));
        return;
    }
    let reg = e.typ == sys::VREG;
    let dataless = e.flags & sys::SF_DATALESS != 0;
    let can_share = reg && e.alloc > 0 && !dataless && (e.ext & sys::EF_MAY_SHARE_BLOCKS != 0 || e.refcnt > 1);
    let hard = reg && e.nlink > 1;
    let pure = can_share && !hard && e.ext & sys::EF_SHARES_ALL_BLOCKS != 0 && e.refcnt > 1;
    // To open a file is expensive (the kernel makes a vnode). Small files are not mapped.
    let big = e.alloc >= ctx.map_min;
    let keep = e.alloc >= ctx.min_file;
    let node = if keep { ctx.next_id.fetch_add(1, Ordering::Relaxed) } else { NONE };
    let mut flags = F_FILE;
    // Values of the file node alone: (reclaim, uncertain, shared_out).
    let (mut n_reclaim, mut n_uncertain, mut n_shared) = (e.alloc, 0, 0);
    if hard {
        flags |= F_HARDLINK;
        l.st.hard_link_names += 1;
        let key = e.fileid | HARD_KEY;
        if can_share && big && !l.mapped.contains(&key) && l.map(dirfd, e, key, false).is_some() { l.mapped.insert(key); }
        l.members.push(Member { key, alloc: e.alloc, aux: e.total, private: 0, dir, node, expected: e.nlink, kind: Kind::Hard });
        (n_reclaim, n_shared) = (0, e.alloc); // one name alone frees nothing
    } else {
        me.logical += e.total;
        me.alloc += e.alloc;
        if pure {
            flags |= F_CLONE;
            l.st.clone_files += 1;
            let key = (e.cloneid & !(HARD_KEY | PURE_KEY)) | PURE_KEY;
            if big && !l.mapped.contains(&key) && l.map(dirfd, e, key, false).is_some() { l.mapped.insert(key); }
            l.members.push(Member { key, alloc: e.alloc, aux: 0, private: 0, dir, node, expected: e.refcnt, kind: Kind::Pure });
            (n_reclaim, n_shared) = (0, e.alloc);
        } else if can_share {
            flags |= F_CLONE;
            l.st.changed_clone_files += 1;
            match if big { l.map(dirfd, e, e.fileid, true) } else { None } {
                Some((mapped, private)) => {
                    // Bytes outside the data extents (extended attributes, resource fork) are private.
                    let rem = e.alloc.saturating_sub(mapped);
                    me.reclaim += rem;
                    l.members.push(Member { key: e.fileid, alloc: e.alloc, aux: rem, private, dir, node, expected: 1, kind: Kind::File });
                    (n_reclaim, n_shared) = (rem, e.alloc - rem); // the extent pass moves owned bytes to reclaim
                }
                None => {
                    if big { l.st.unmapped_files += 1; } else { l.st.small_not_mapped += 1; }
                    me.uncertain += e.alloc;
                    (n_reclaim, n_uncertain) = (0, e.alloc);
                }
            }
        } else {
            me.reclaim += e.alloc;
        }
    }
    if keep {
        if e.flags & sys::UF_COMPRESSED != 0 { flags |= F_COMPRESSED; }
        if dataless { flags |= F_DATALESS; }
        if e.ext & sys::EF_IS_SPARSE != 0 { flags |= F_SPARSE; }
        let nm = l.name(e.name);
        let mut r = raw(dir, nm, flags);
        (r.logical, r.alloc, r.reclaim, r.uncertain, r.shared_out, r.files) = (e.total, e.alloc, n_reclaim, n_uncertain, n_shared, 1);
        l.nodes.push((node, r));
    }
}

fn worker(ctx: &Ctx, background: bool) -> Local {
    if background { sys::set_background(); }
    let mut l = Local::default();
    let mut stack: Vec<Job> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024]; // measured: a larger buffer gives no speed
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
        q: Mutex::new(Queue { jobs: vec![Job { id: 0, parent: NONE, path: root.to_vec(), name_len: root.len(), expect: u32::MAX }], active: 0 }),
        cv: Condvar::new(),
        waiting: AtomicUsize::new(0),
        next_id: AtomicU32::new(1),
        min_file: opt.min_file,
        map_min: opt.map_min,
    };
    let locals: Vec<Local> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..opt.threads.max(1)).map(|_| s.spawn(|| worker(&ctx, opt.background))).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    build(locals, ctx.next_id.load(Ordering::Relaxed) as usize, opt.whole_volume)
}

struct Owner { key: u64, first: u32, count: u32, expected: u32, kind: Kind, has_ext: bool, solo: u64 }

/// Adds `bytes` of one group of owners to each directory above a member.
/// A directory that holds all names of all owners gets the bytes as reclaimable
/// (`certain`) or uncertain (the rest). Other directories get them as shared with outside.
struct Walker { stamp: Vec<u32>, cnt: Vec<u32>, visited: Vec<u32>, gen: u32 }

impl Walker {
    fn new(n: usize) -> Walker { Walker { stamp: vec![0; n], cnt: vec![0; n], visited: Vec::new(), gen: 0 } }
    fn count(&mut self, raw: &[Raw], dirs: impl Iterator<Item = u32>) {
        self.gen += 1;
        self.visited.clear();
        for dir in dirs {
            let mut d = dir;
            while d != NONE {
                let di = d as usize;
                if self.stamp[di] != self.gen { self.stamp[di] = self.gen; self.cnt[di] = 0; self.visited.push(d); }
                self.cnt[di] += 1;
                d = raw[di].parent;
            }
        }
    }
}

fn build(locals: Vec<Local>, count: usize, whole: bool) -> ScanOut {
    let mut st = Stats::default();
    // 1. Merge the per-thread results into one table, indexed by node ID.
    let mut raw: Vec<Raw> = Vec::with_capacity(count);
    raw.resize_with(count, || self::raw(NONE, (0, 0), 0));
    let mut names: Vec<u8> = Vec::with_capacity(locals.iter().map(|l| l.names.len()).sum());
    let mut members: Vec<Member> = Vec::with_capacity(locals.iter().map(|l| l.members.len()).sum());
    let mut exts: Vec<Ext> = Vec::with_capacity(locals.iter().map(|l| l.exts.len()).sum());
    let mut unread: Vec<(u32, i32)> = Vec::new();
    for mut l in locals {
        let base = names.len() as u32;
        names.append(&mut l.names);
        for (id, mut r) in l.nodes.drain(..) { r.name_off += base; raw[id as usize] = r; }
        members.append(&mut l.members);
        exts.append(&mut l.exts);
        unread.append(&mut l.unread);
        st.entries += l.st.entries; st.dirs += l.st.dirs; st.skipped_other += l.st.skipped_other; st.skipped_dataless += l.st.skipped_dataless;
        st.clone_files += l.st.clone_files; st.changed_clone_files += l.st.changed_clone_files; st.hard_link_names += l.st.hard_link_names; st.unmapped_files += l.st.unmapped_files; st.small_not_mapped += l.st.small_not_mapped;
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
    // 3. Owners of shared blocks.
    members.sort_unstable_by_key(|m| (m.key, m.dir, m.node));
    let mut owners: Vec<Owner> = Vec::new();
    let mut i = 0;
    while i < members.len() {
        let mut j = i;
        while j < members.len() && members[j].key == members[i].key { j += 1; }
        owners.push(Owner { key: members[i].key, first: i as u32, count: (j - i) as u32, expected: members[i].expected, kind: members[i].kind, has_ext: false, solo: 0 });
        i = j;
    }
    // 4. Physical runs, sorted by address. Two threads can map the same owner: remove the copies.
    exts.sort_unstable_by_key(|e| (e.key, e.start));
    exts.dedup_by(|b, a| a.key == b.key && a.start == b.start);
    let mut runs: Vec<(u64, u64, u32)> = Vec::with_capacity(exts.len());
    for e in &exts {
        if let Ok(o) = owners.binary_search_by_key(&e.key, |o| o.key) {
            owners[o].has_ext = true;
            runs.push((e.start, e.start + e.blocks as u64, o as u32));
        }
    }
    st.extents = runs.len() as u64;
    drop(exts);
    runs.sort_unstable();
    // 5. Sweep: cut the runs into segments that have one fixed set of owners.
    let mut sets: HashMap<Vec<u32>, u64> = HashMap::new();
    let mut active: Vec<(u64, u32)> = Vec::new();
    let mut cur: Vec<u32> = Vec::new();
    let (mut k, mut pos) = (0usize, 0u64);
    loop {
        if active.is_empty() { if k == runs.len() { break; } pos = runs[k].0; }
        while k < runs.len() && runs[k].0 <= pos { if runs[k].1 > pos { active.push((runs[k].1, runs[k].2)); } k += 1; }
        let mut next = active.iter().map(|a| a.0).min().unwrap_or(pos);
        if k < runs.len() { next = next.min(runs[k].0); }
        if next > pos && !active.is_empty() {
            cur.clear();
            cur.extend(active.iter().map(|a| a.1));
            cur.sort_unstable();
            cur.dedup();
            let bytes = (next - pos) * BLOCK;
            if cur.len() == 1 { owners[cur[0] as usize].solo += bytes; } else { *sets.entry(cur.clone()).or_insert(0) += bytes; }
        }
        pos = next;
        active.retain(|a| a.0 > pos);
    }
    drop(runs);
    // 6. Give the bytes to the directories.
    let mut w = Walker::new(count);
    for o in &owners {
        let ms = &members[o.first as usize..(o.first + o.count) as usize];
        w.count(&raw, ms.iter().map(|m| m.dir));
        // Bytes that only this owner has. With no extent data: all its allocated bytes.
        let bytes = if o.has_ext { o.solo } else if o.kind == Kind::File { 0 } else { ms.iter().map(|m| m.alloc).max().unwrap_or(0) };
        // A file that can share blocks, in a scan of a part of a volume: a file outside the scan
        // can share the blocks. Then only the bytes that the kernel calls private are certain.
        let certain = if o.kind == Kind::File && !whole { bytes.min(ms[0].private) } else { bytes };
        for &d in &w.visited {
            let r = &mut raw[d as usize];
            if o.kind == Kind::Hard { r.alloc += ms[0].alloc; r.logical += ms[0].aux; }
            if w.cnt[d as usize] >= o.expected { r.reclaim += certain; r.uncertain += bytes - certain; } else { r.shared_out += bytes; }
        }
        if o.kind == Kind::File && ms[0].node != NONE {
            let r = &mut raw[ms[0].node as usize];
            r.reclaim += certain; r.uncertain += bytes - certain; r.shared_out = r.shared_out.saturating_sub(bytes);
        }
    }
    let mut keys: Vec<(&Vec<u32>, &u64)> = sets.iter().collect();
    keys.sort_unstable();
    for (set, &bytes) in keys {
        let needed: u32 = set.iter().map(|&o| owners[o as usize].expected).sum();
        let soft = !whole && set.iter().any(|&o| owners[o as usize].kind == Kind::File);
        w.count(&raw, set.iter().flat_map(|&o| { let o = &owners[o as usize]; members[o.first as usize..(o.first + o.count) as usize].iter().map(|m| m.dir) }));
        for &d in &w.visited {
            let r = &mut raw[d as usize];
            if w.cnt[d as usize] >= needed { if soft { r.uncertain += bytes; } else { r.reclaim += bytes; } } else { r.shared_out += bytes; }
        }
    }
    drop((sets, w, owners, members));
    // 7. New order: breadth first, children together, largest reclaimable first.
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
    let mut out = ScanOut { nodes: Vec::with_capacity(count), names: Vec::with_capacity(names.len()), unscanned: Vec::new(), stats: st };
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
            parent: if head == 0 { NONE } else { newid[r.parent as usize] },
            first_child: first, child_count: ch.len() as u32, name_off, files: r.files, name_len: r.name_len, flags: r.flags,
        });
        head += 1;
    }
    out.unscanned = unread.into_iter().map(|(id, e)| Unread { id: newid[id as usize], errno: e }).collect();
    out.unscanned.sort_unstable();
    out
}
