//! Parallel directory walk and the APFS size model.
//!
//! Values for a directory D:
//! - `alloc`: allocated bytes, counted like `du` (each clone in full, a hard-linked file one time).
//! - `reclaim`: bytes that become free when D is deleted and no snapshot holds them.
//! - `uncertain`: more bytes that possibly become free (files that were not mapped, or a scan
//!   that is not a full volume).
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
use crate::tree::{Node, Unread, SHARE_ALLOC, SHARE_HARD, SHARE_MISSING, SHARE_SOFT, F_CLONE, F_COMPRESSED, F_DATALESS, F_DIR, F_FILE, F_HARDLINK, F_OTHER_VOLUME, F_SPARSE, F_UNREADABLE};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

pub struct Options {
    pub threads: usize,
    pub background: bool,
    /// Files with fewer allocated bytes get no node of their own. Directories below this size
    /// (with nothing special in them) are also folded into their parent.
    pub min_file: u64,
    /// The scan root is the root of a volume: all owners of a block are in the scan.
    pub whole_volume: bool,
    /// Files that can share blocks and are smaller than this are not opened to read their extents.
    /// Their bytes go into the range (`uncertain`). 0 = map all files (exact, slower).
    pub map_min: u64,
    /// Stop the walk when it has read more entries than this. 0 = no limit.
    pub max_entries: u64,
}

#[derive(Default)]
pub struct Stats { pub entries: u64, pub dirs: u64, pub skipped_other: u32, pub skipped_dataless: u32, pub clone_files: u64, pub changed_clone_files: u64, pub hard_link_names: u64, pub extents: u64, pub unmapped_files: u64, pub small_not_mapped: u64, pub backoffs: u64 }

pub struct ScanOut { pub nodes: Vec<Node>, pub names: Vec<u8>, pub unscanned: Vec<Unread>, pub share: Vec<u32>, pub stats: Stats }

/// The walk read more entries than `Options::max_entries` and stopped. It has no result.
pub struct Stopped { pub entries: u64 }

const NONE: u32 = u32::MAX;
const HARD_KEY: u64 = 1 << 63;
const PURE_KEY: u64 = 1 << 62;
const BLOCK: u64 = 4096;
const HARD_CLONE: u32 = 1 << 31;
/// Internal flag: this node, or a node below it, must stay in the result (not read, other volume, ...).
const F_KEEP: u16 = 1 << 9;
/// The bits above hold the index of the thread whose buffer has the name.
/// Internal: a clone or hard-link record refers to a directory at or below this one.
const F_MEMBER: u16 = 1 << 10;
const TID_SHIFT: u16 = 11;
const FLAG_MASK: u16 = (1 << 9) - 1;
const MAX_THREADS: usize = 1 << (16 - TID_SHIFT);
const NAME_BITS: u32 = 20;
const NAME_CHUNK: usize = 1 << NAME_BITS;

#[derive(Clone, Copy)]
struct Raw { parent: u32, name_off: u32, logical: u64, alloc: u64, reclaim: u64, uncertain: u64, shared_out: u64, files: u32, name_len: u16, flags: u16, pending: u32 }

fn raw(parent: u32, name: (u32, u16), flags: u16) -> Raw { Raw { parent, name_off: name.0, logical: 0, alloc: 0, reclaim: 0, uncertain: 0, shared_out: 0, files: 0, name_len: name.1, flags, pending: 0 } }

/// Node table that all threads write to. Each node ID is written one time, by one thread, so
/// there is no per-thread copy to merge. Memory comes in chunks when IDs reach them.
struct Table { chunks: Vec<AtomicPtr<Raw>> }

const CH_BITS: usize = 16; // 4 MB of address space for each chunk; pages are used only when written
const CH: usize = 1 << CH_BITS;

impl Table {
    fn new() -> Table { Table { chunks: (0..(1usize << 32 >> CH_BITS)).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect() } }
    fn slot(&self, i: usize) -> *mut Raw {
        let c = &self.chunks[i >> CH_BITS];
        let mut p = c.load(Ordering::Acquire);
        if p.is_null() {
            let layout = std::alloc::Layout::array::<Raw>(CH).unwrap();
            // Zero = an empty slot (flags 0).
            let fresh = unsafe { std::alloc::alloc_zeroed(layout) } as *mut Raw;
            assert!(!fresh.is_null(), "out of memory");
            match c.compare_exchange(std::ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => p = fresh,
                Err(other) => { unsafe { std::alloc::dealloc(fresh as *mut u8, layout) }; p = other; }
            }
        }
        unsafe { p.add(i & (CH - 1)) }
    }
    /// Safety: each ID is written by exactly one thread, and read only after all threads end.
    fn put(&self, id: u32, r: Raw) { unsafe { self.slot(id as usize).write(r) } }
}

impl Drop for Table {
    fn drop(&mut self) {
        let layout = std::alloc::Layout::array::<Raw>(CH).unwrap();
        for c in &self.chunks { let p = c.load(Ordering::Relaxed); if !p.is_null() { unsafe { std::alloc::dealloc(p as *mut u8, layout) } } }
    }
}

impl std::ops::Index<usize> for Table { type Output = Raw; fn index(&self, i: usize) -> &Raw { unsafe { &*self.slot(i) } } }
impl std::ops::IndexMut<usize> for Table { fn index_mut(&mut self, i: usize) -> &mut Raw { unsafe { &mut *self.slot(i) } } }

#[derive(Clone, Copy, PartialEq)]
enum Kind { Hard, Pure, File }

fn kind_of(key: u64) -> Kind { if key & HARD_KEY != 0 { Kind::Hard } else if key & PURE_KEY != 0 { Kind::Pure } else { Kind::File } }

/// One name of an owner of blocks. An owner is a hard-linked file, a set of pure clones, or one file.
/// The kind is in the top bits of `key`. The record is small because a disk can have millions.
/// `a`: Hard, Pure = number of names or clones the owner has; File = node ID of the file (or NONE).
///      Hard: the top bit (HARD_CLONE) tells that the file is also a clone.
/// `b`: File = blocks the kernel calls private; Hard, Pure = node ID of the file (or NONE).
struct Member { key: u64, dir: u32, a: u32, alloc_blocks: u32, b: u32 }

/// One physical run of blocks of an owner.
struct Ext { key: u64, start: u64, blocks: u32 }

/// `expect`: entry count of the directory, known from the listing of its parent (u32::MAX = not known).
struct Job { id: u32, parent: u32, path: Vec<u8>, name_len: usize, expect: u32 }

#[derive(Default)]
struct Local { tid: u16, free: Vec<u32>, names: Vec<Vec<u8>>, hard_logical: Vec<(u64, u64)>, members: Vec<Member>, exts: Vec<Ext>, mapped: HashSet<u64>, unread: Vec<(u32, i32)>, cname: Vec<u8>, st: Stats }

struct Queue { jobs: Vec<Job>, active: usize }

struct Ctx { q: Mutex<Queue>, cv: Condvar, waiting: AtomicUsize, next_id: AtomicU32, table: Table, locks: Vec<Mutex<()>>, min_file: u64, map_min: u64, gov: Governor, max_entries: u64, seen: std::sync::atomic::AtomicU64, stop: std::sync::atomic::AtomicBool }

/// Keeps the scan from loading the kernel when the kernel is slow.
/// Each worker measures its wall time for each entry. When that time is much larger than the
/// best time seen (cold cache, or the kernel file-system locks are busy), only worker 0
/// continues. The other workers wait, and come back one at a time when the time is good again.
struct Governor { threads: usize, allowed: AtomicUsize, best_ns: std::sync::atomic::AtomicU64, backoffs: std::sync::atomic::AtomicU64 }

const GOV_WINDOW: u64 = 4096; // entries for each measurement
const GOV_SLOW: u64 = 10; // back off above 10x the best time
const GOV_FLOOR_NS: u64 = 50_000; // and only above 50 microseconds for each entry

impl Governor {
    fn report(&self, entries: u64, ns: u64) {
        let cur = ns / entries.max(1);
        let best = self.best_ns.fetch_min(cur, Ordering::Relaxed).min(cur);
        if cur > best.saturating_mul(GOV_SLOW) && cur > GOV_FLOOR_NS {
            if self.allowed.swap(1, Ordering::Relaxed) > 1 { self.backoffs.fetch_add(1, Ordering::Relaxed); }
        } else if cur < best.saturating_mul(3) {
            let a = self.allowed.load(Ordering::Relaxed);
            if a < self.threads { self.allowed.store(a + 1, Ordering::Relaxed); }
        }
    }
    fn parked(&self, tid: u16) -> bool { tid as usize >= self.allowed.load(Ordering::Relaxed) }
}

impl Local {
    fn name(&mut self, n: &[u8]) -> (u32, u16) {
        // Names go into 1 MB chunks: no large buffer that doubles when it grows.
        let n = &n[..n.len().min(u16::MAX as usize)];
        if self.names.last().map_or(true, |c| c.len() + n.len() > NAME_CHUNK) { self.names.push(Vec::with_capacity(NAME_CHUNK)); }
        let ci = self.names.len() - 1;
        let c = &mut self.names[ci];
        let off = ((ci as u32) << NAME_BITS) | c.len() as u32;
        c.extend_from_slice(n);
        (off, n.len() as u16)
    }
    fn flags(&self, f: u16) -> u16 { f | (self.tid << TID_SHIFT) }
    /// A record ID: one that a folded directory released, or a new one.
    fn new_id(&mut self, ctx: &Ctx) -> u32 { self.free.pop().unwrap_or_else(|| ctx.next_id.fetch_add(1, Ordering::Relaxed)) }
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

const LOCKS: usize = 256;

/// True when the directory will be folded into its parent in the result, whatever the rest of
/// the scan finds: no entry that must stay visible, no clone or hard-link record below it
/// (so `reclaim + uncertain == alloc`), and a size below the cutoff.
fn foldable(r: &Raw, min_file: u64) -> bool { r.flags & (F_KEEP | F_MEMBER) == 0 && r.alloc < min_file }

/// The directory `id` is complete: all entries below it are counted. Gives its sums to the
/// parent, and releases its record if the result will not show it. Then the parent can be
/// complete too. `written`: the record is in the table.
fn done(ctx: &Ctx, l: &mut Local, mut id: u32, mut r: Raw, mut written: bool) {
    loop {
        let p = r.parent;
        if p == NONE { return; }
        if foldable(&r, ctx.min_file) {
            // No record refers to this ID: no child stays, and no member or unread entry is below.
            if written { unsafe { (*ctx.table.slot(id as usize)).flags = 0 } }
            l.free.push(id);
        }
        let g = ctx.locks[p as usize % LOCKS].lock().unwrap();
        // Safety: the parent record was written before its children started, and all changes
        // to it after that are made with this lock held.
        let pr = unsafe { &mut *ctx.table.slot(p as usize) };
        pr.logical += r.logical; pr.alloc += r.alloc; pr.reclaim += r.reclaim; pr.uncertain += r.uncertain;
        pr.files = pr.files.saturating_add(r.files);
        pr.flags |= r.flags & (F_KEEP | F_MEMBER);
        pr.pending -= 1;
        if pr.pending != 0 { return; }
        r = *pr;
        drop(g);
        id = p;
        written = true;
    }
}

fn process(job: Job, ctx: &Ctx, l: &mut Local, stack: &mut Vec<Job>, buf: &mut [u8]) {
    let Job { id, parent, mut path, name_len, expect } = job;
    let mut me = raw(parent, (0, 0), l.flags(F_DIR));
    l.st.dirs += 1;
    // An empty directory: no system call at all.
    let kids = if expect == 0 { 0 } else { list(id, &mut path, expect, &mut me, ctx, l, stack, buf) };
    me.pending = kids;
    // Most directories are small and have no directory below them: no record, no name.
    if kids == 0 && parent != NONE && foldable(&me, ctx.min_file) {
        done(ctx, l, id, me, false); // releases the ID
        return;
    }
    let nm = l.name(&path[path.len() - name_len..]);
    (me.name_off, me.name_len) = nm;
    ctx.table.put(id, me);
    if kids == 0 { done(ctx, l, id, me, true); }
}

/// Reads one directory. Returns the number of directories below it that go to the work stack.
#[allow(clippy::too_many_arguments)]
fn list(id: u32, path: &mut Vec<u8>, expect: u32, me: &mut Raw, ctx: &Ctx, l: &mut Local, stack: &mut Vec<Job>, buf: &mut [u8]) -> u32 {
    let mut kids = 0u32;
    let mut seen = 0u32;
    path.push(0);
    let fd = unsafe { libc::open(path.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    path.pop();
    if fd < 0 {
        me.flags |= F_UNREADABLE | F_KEEP;
        l.unread.push((id, sys::errno()));
        return 0;
    }
    loop {
        let n = match sys::read_dir_bulk(fd, buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => { me.flags |= F_UNREADABLE | F_KEEP; l.unread.push((id, e)); break; }
        };
        seen = seen.saturating_add(n as u32);
        let mut p = 0;
        for _ in 0..n {
            let (e, len) = sys::parse_entry(buf, p);
            p += len;
            l.st.entries += 1;
            if e.typ == sys::VDIR {
                let cid = l.new_id(ctx);
                let skip = if e.mount & 0x3 != 0 { l.st.skipped_other += 1; F_OTHER_VOLUME } else if e.flags & sys::SF_DATALESS != 0 { l.st.skipped_dataless += 1; F_DATALESS } else { 0 };
                if skip != 0 || e.err != 0 {
                    let nm = l.name(e.name);
                    let mut flags = l.flags(F_DIR | F_KEEP | skip);
                    if e.err != 0 { flags |= F_UNREADABLE; l.unread.push((cid, e.err as i32)); }
                    ctx.table.put(cid, raw(id, nm, flags));
                    me.flags |= F_KEEP;
                    continue;
                }
                let mut cp = Vec::with_capacity(path.len() + 1 + e.name.len() + 1);
                cp.extend_from_slice(path);
                if cp.last() != Some(&b'/') { cp.push(b'/'); }
                cp.extend_from_slice(e.name);
                stack.push(Job { id: cid, parent: id, path: cp, name_len: e.name.len(), expect: e.entries });
                kids += 1;
            } else {
                file(&e, id, fd, ctx, l, me);
            }
        }
        // All entries are read: do not make one more call only to get "end of directory".
        if seen >= expect { break; }
    }
    unsafe { libc::close(fd) };
    kids
}

#[inline]
fn file(e: &Entry, dir: u32, dirfd: i32, ctx: &Ctx, l: &mut Local, me: &mut Raw) {
    me.files += 1;
    if e.err != 0 {
        let id = l.new_id(ctx);
        let nm = l.name(e.name);
        l.unread.push((id, e.err as i32));
        me.flags |= F_KEEP;
        let mut r = raw(dir, nm, l.flags(F_FILE | F_UNREADABLE));
        r.files = 1;
        ctx.table.put(id, r);
        return;
    }
    let reg = e.typ == sys::VREG;
    let dataless = e.flags & sys::SF_DATALESS != 0;
    let can_share = reg && e.alloc > 0 && !dataless && (e.ext & sys::EF_MAY_SHARE_BLOCKS != 0 || e.refcnt > 1);
    let hard = reg && e.nlink > 1;
    let pure = can_share && !hard && e.ext & sys::EF_SHARES_ALL_BLOCKS != 0 && e.refcnt > 1;
    // To open a file is expensive (the kernel makes a vnode). Small files are not mapped.
    let big = e.alloc >= ctx.map_min;
    // A record for a file that is large on the disk, or large for a reader (a sparse or
    // compressed file): `dupes` and `--by logical` need it.
    let keep = e.alloc >= ctx.min_file || (reg && e.total >= ctx.min_file);
    let node = if keep { l.new_id(ctx) } else { NONE };
    let ab = e.alloc.div_ceil(BLOCK).min(u32::MAX as u64) as u32;
    let mut flags = F_FILE;
    // Values of the file node alone: (reclaim, uncertain, shared_out).
    let (mut n_reclaim, mut n_uncertain, mut n_shared) = (e.alloc, 0, 0);
    if hard {
        flags |= F_HARDLINK;
        if can_share && e.refcnt > 1 { flags |= F_CLONE; }
        l.st.hard_link_names += 1;
        let key = e.fileid | HARD_KEY;
        if can_share && big && !l.mapped.contains(&key) && l.map(dirfd, e, key, false).is_some() { l.mapped.insert(key); }
        // b = 1: the file is also one of a set of clones, and the clone count of the set includes it.
        l.members.push(Member { key, dir, a: e.nlink & !HARD_CLONE | if can_share && e.refcnt > 1 { HARD_CLONE } else { 0 }, alloc_blocks: ab, b: node });
        me.flags |= F_MEMBER;
        l.hard_logical.push((key, e.total));
        (n_reclaim, n_shared) = (0, e.alloc); // one name alone frees nothing
    } else {
        me.logical += e.total;
        me.alloc += e.alloc;
        if pure {
            flags |= F_CLONE;
            l.st.clone_files += 1;
            let key = (e.cloneid & !(HARD_KEY | PURE_KEY)) | PURE_KEY;
            if big && !l.mapped.contains(&key) && l.map(dirfd, e, key, false).is_some() { l.mapped.insert(key); }
            l.members.push(Member { key, dir, a: e.refcnt, alloc_blocks: ab, b: node });
            me.flags |= F_MEMBER;
            (n_reclaim, n_shared) = (0, e.alloc);
        } else if can_share {
            flags |= F_CLONE;
            l.st.changed_clone_files += 1;
            match if big { l.map(dirfd, e, e.fileid & !(HARD_KEY | PURE_KEY), true) } else { None } {
                Some((mapped, private)) => {
                    // Bytes outside the data extents (extended attributes, resource fork) are private.
                    let rem = e.alloc.saturating_sub(mapped);
                    me.reclaim += rem;
                    me.flags |= F_MEMBER;
                    l.members.push(Member { key: e.fileid & !(HARD_KEY | PURE_KEY), dir, a: node, alloc_blocks: ab, b: (private / BLOCK).min(u32::MAX as u64) as u32 });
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
        // The record must stay when its directory is small on the disk.
        if e.alloc < ctx.min_file { me.flags |= F_KEEP; }
        if e.flags & sys::UF_COMPRESSED != 0 { flags |= F_COMPRESSED; }
        if dataless { flags |= F_DATALESS; }
        if e.ext & sys::EF_IS_SPARSE != 0 { flags |= F_SPARSE; }
        let nm = l.name(e.name);
        let mut r = raw(dir, nm, l.flags(flags));
        (r.logical, r.alloc, r.reclaim, r.uncertain, r.shared_out, r.files) = (e.total, e.alloc, n_reclaim, n_uncertain, n_shared, 1);
        ctx.table.put(node, r);
    }
}

fn worker(ctx: &Ctx, tid: u16, background: bool) -> Local {
    sys::set_qos(background);
    let (mut win_entries, mut win_ns) = (0u64, 0u64);
    let mut l = Local { tid, ..Local::default() };
    let mut stack: Vec<Job> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024]; // measured: a larger buffer gives no speed
    loop {
        // The governor told this worker to wait. Stop when all work is done.
        while ctx.gov.parked(tid) {
            { let g = ctx.q.lock().unwrap(); if g.active == 0 && g.jobs.is_empty() { ctx.cv.notify_all(); return l; } }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let job = {
            let mut g = ctx.q.lock().unwrap();
            loop {
                // After a stop, no job is started: the queue is emptied.
                if ctx.stop.load(Ordering::Relaxed) { g.jobs.clear(); }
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
            let (t0, e0) = (std::time::Instant::now(), l.st.entries);
            process(j, ctx, &mut l, &mut stack, &mut buf);
            win_entries += l.st.entries - e0;
            win_ns += t0.elapsed().as_nanos() as u64;
            if win_entries >= GOV_WINDOW { ctx.gov.report(win_entries, win_ns); (win_entries, win_ns) = (0, 0); }
            if ctx.max_entries > 0 {
                let seen = ctx.seen.fetch_add(l.st.entries - e0, Ordering::Relaxed) + (l.st.entries - e0);
                if seen > ctx.max_entries { ctx.stop.store(true, Ordering::Relaxed); }
            }
            if ctx.stop.load(Ordering::Relaxed) {
                // The walk is over the entry limit: drop all work.
                stack.clear();
                ctx.q.lock().unwrap().jobs.clear();
                ctx.cv.notify_all();
                break;
            }
            if ctx.gov.parked(tid) && !stack.is_empty() {
                // Give all work back before the wait.
                let mut g = ctx.q.lock().unwrap();
                g.jobs.append(&mut stack);
                drop(g);
                ctx.cv.notify_all();
                break;
            }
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

pub fn scan(root: &[u8], opt: &Options) -> Result<ScanOut, Stopped> {
    let ctx = Ctx {
        q: Mutex::new(Queue { jobs: vec![Job { id: 0, parent: NONE, path: root.to_vec(), name_len: root.len(), expect: u32::MAX }], active: 0 }),
        cv: Condvar::new(),
        waiting: AtomicUsize::new(0),
        next_id: AtomicU32::new(1),
        table: Table::new(),
        locks: (0..LOCKS).map(|_| Mutex::new(())).collect(),
        min_file: opt.min_file,
        map_min: opt.map_min,
        gov: Governor { threads: opt.threads.clamp(1, MAX_THREADS), allowed: AtomicUsize::new(opt.threads.clamp(1, MAX_THREADS)), best_ns: std::sync::atomic::AtomicU64::new(u64::MAX), backoffs: std::sync::atomic::AtomicU64::new(0) },
        max_entries: opt.max_entries,
        seen: std::sync::atomic::AtomicU64::new(0),
        stop: std::sync::atomic::AtomicBool::new(false),
    };
    let threads = opt.threads.clamp(1, MAX_THREADS);
    let locals: Vec<Local> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads).map(|t| { let c = &ctx; s.spawn(move || worker(c, t as u16, opt.background)) }).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    if ctx.stop.load(Ordering::Relaxed) { return Err(Stopped { entries: ctx.seen.load(Ordering::Relaxed) }); }
    let count = ctx.next_id.load(Ordering::Relaxed) as usize;
    let backoffs = ctx.gov.backoffs.load(Ordering::Relaxed);
    let mut out = build(ctx.table, locals, count, opt);
    out.stats.backoffs = backoffs;
    Ok(out)
}

struct Owner { key: u64, first: u32, count: u32, expected: u32, kind: Kind, has_ext: bool, solo: u64, hard_clone: bool }

/// Counts, for each directory above a set of members, how many members are below it.
struct Walker { stamp: Vec<u32>, cnt: Vec<u32>, visited: Vec<u32>, gen: u32 }

impl Walker {
    fn new(n: usize) -> Walker { Walker { stamp: vec![0; n], cnt: vec![0; n], visited: Vec::new(), gen: 0 } }
    fn count(&mut self, raw: &Table, dirs: impl Iterator<Item = u32>) {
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

fn build(mut raw: Table, mut locals: Vec<Local>, count: usize, opt: &Options) -> ScanOut {
    let whole = opt.whole_volume;
    let mut st = Stats::default();
    // 1. Collect the per-thread lists. The names stay in the per-thread buffers.
    locals.sort_by_key(|l| l.tid);
    let mut members: Vec<Member> = Vec::with_capacity(locals.iter().map(|l| l.members.len()).sum());
    let mut exts: Vec<Ext> = Vec::with_capacity(locals.iter().map(|l| l.exts.len()).sum());
    let mut unread: Vec<(u32, i32)> = Vec::new();
    let mut names: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut hard_logical: Vec<(u64, u64)> = Vec::new();
    for mut l in locals {
        hard_logical.append(&mut l.hard_logical);
        members.append(&mut l.members); l.members.shrink_to_fit();
        exts.append(&mut l.exts); l.exts.shrink_to_fit();
        unread.append(&mut l.unread);
        names.push(std::mem::take(&mut l.names));
        st.entries += l.st.entries; st.dirs += l.st.dirs; st.skipped_other += l.st.skipped_other; st.skipped_dataless += l.st.skipped_dataless;
        st.clone_files += l.st.clone_files; st.changed_clone_files += l.st.changed_clone_files; st.hard_link_names += l.st.hard_link_names;
        st.unmapped_files += l.st.unmapped_files; st.small_not_mapped += l.st.small_not_mapped;
    }
    raw[0].parent = NONE;
    // 2. The directory sums are complete: each directory gave its sums to its parent in the walk.
    // 3. Owners of shared blocks.
    members.sort_unstable_by_key(|m| (m.key, m.dir, m.a));
    hard_logical.sort_unstable();
    hard_logical.dedup_by_key(|h| h.0);
    let mut owners: Vec<Owner> = Vec::new();
    let mut i = 0;
    while i < members.len() {
        let mut j = i;
        while j < members.len() && members[j].key == members[i].key { j += 1; }
        let kind = kind_of(members[i].key);
        owners.push(Owner { key: members[i].key, first: i as u32, count: (j - i) as u32, expected: match kind { Kind::File => 1, Kind::Hard => members[i].a & !HARD_CLONE, Kind::Pure => members[i].a }, kind, has_ext: false, solo: 0, hard_clone: kind == Kind::Hard && members[i].a & HARD_CLONE != 0 });
        i = j;
    }
    // 4. Physical runs, sorted by address. Two threads can map the same owner: remove the copies.
    exts.sort_unstable_by_key(|e| (e.key, e.start));
    exts.dedup_by(|b, a| a.key == b.key && a.start == b.start);
    let mut runs: Vec<(u64, u32, u32)> = Vec::with_capacity(exts.len());
    for e in &exts {
        if let Ok(o) = owners.binary_search_by_key(&e.key, |o| o.key) {
            owners[o].has_ext = true;
            runs.push((e.start, e.blocks, o as u32));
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
        while k < runs.len() && runs[k].0 <= pos {
            let end = runs[k].0 + runs[k].1 as u64;
            if end > pos { active.push((end, runs[k].2)); }
            k += 1;
        }
        let mut next = active.iter().map(|a| a.0).min().unwrap_or(pos);
        if k < runs.len() { next = next.min(runs[k].0); }
        if next > pos && !active.is_empty() {
            let bytes = (next - pos) * BLOCK;
            if active.len() == 1 {
                owners[active[0].1 as usize].solo += bytes;
            } else {
                cur.clear();
                cur.extend(active.iter().map(|a| a.1));
                cur.sort_unstable();
                cur.dedup();
                if cur.len() == 1 { owners[cur[0] as usize].solo += bytes; } else { *sets.entry(cur.clone()).or_insert(0) += bytes; }
            }
        }
        pos = next;
        active.retain(|a| a.0 > pos);
    }
    drop(runs);
    // 6. Give the bytes to the directories.
    let mut w = Walker::new(count);
    // Share groups, for the partner list of `explain`: (first anchor, anchor count, flags, bytes).
    // An anchor is the record of the file, or of its directory if the file has no record.
    let anchor = |m: &Member, kind: Kind| { let n = if kind == Kind::File { m.a } else { m.b }; if n == NONE { m.dir } else { n } };
    let mut anchors: Vec<u32> = Vec::new();
    let mut groups: Vec<(u32, u32, u32, u64)> = Vec::new();
    for o in &owners {
        let ms = &members[o.first as usize..(o.first + o.count) as usize];
        let alloc = ms.iter().map(|m| m.alloc_blocks).max().unwrap_or(0) as u64 * BLOCK;
        // Bytes that only this owner has. With no extent data: all its allocated bytes.
        let bytes = if o.has_ext { o.solo } else if o.kind == Kind::File { 0 } else { alloc };
        // A file that can share blocks, in a scan of a part of a volume: a file outside the scan
        // can share the blocks. Then only the bytes that the kernel calls private are certain.
        let certain = if o.kind == Kind::File && !whole { bytes.min(ms[0].b as u64 * BLOCK) } else { bytes };
        if o.kind == Kind::File && o.count == 1 {
            // One file, one name: all directories above it hold the full owner.
            let mut d = ms[0].dir;
            while d != NONE { let r = &mut raw[d as usize]; r.reclaim += certain; r.uncertain += bytes - certain; d = r.parent; }
            if ms[0].a != NONE {
                let r = &mut raw[ms[0].a as usize];
                r.reclaim += certain; r.uncertain += bytes - certain; r.shared_out = r.shared_out.saturating_sub(bytes);
            }
            continue;
        }
        w.count(&raw, ms.iter().map(|m| m.dir));
        let logical = if o.kind == Kind::Hard { hard_logical.binary_search_by_key(&o.key, |h| h.0).map(|k| hard_logical[k].1).unwrap_or(0) } else { 0 };
        for &d in &w.visited {
            let r = &mut raw[d as usize];
            if o.kind == Kind::Hard { r.alloc += alloc; r.logical += logical; }
            if w.cnt[d as usize] >= o.expected { r.reclaim += certain; r.uncertain += bytes - certain; } else { r.shared_out += bytes; }
        }
        // A hard-linked file that has all its bytes for itself: one group tells the bytes that
        // its names free together, and the bytes that `allocated` counts for each name.
        let plain_hard = o.kind == Kind::Hard && bytes == alloc;
        if bytes > 0 && o.count > 1 {
            groups.push((anchors.len() as u32, o.count, if o.count < o.expected { SHARE_MISSING } else { 0 } | if plain_hard { SHARE_HARD } else { 0 }, bytes));
            anchors.extend(ms.iter().map(|m| anchor(m, o.kind)));
        }
        // A hard-linked file that is also a clone: a second group, for `allocated` only.
        if o.kind == Kind::Hard && !plain_hard && alloc > 0 && o.count > 1 {
            groups.push((anchors.len() as u32, o.count, SHARE_ALLOC, alloc));
            anchors.extend(ms.iter().map(|m| anchor(m, o.kind)));
        }
    }
    let mut keys: Vec<(&Vec<u32>, &u64)> = sets.iter().collect();
    keys.sort_unstable();
    for (set, &bytes) in keys {
        let mut needed: u32 = set.iter().map(|&o| owners[o as usize].expected).sum();
        // A hard-linked file that is also a clone is counted two times: by its names, and as one
        // of the clones in the count of the clone set. Remove the second count.
        if set.iter().any(|&o| owners[o as usize].kind == Kind::Pure) {
            needed -= set.iter().filter(|&&o| owners[o as usize].hard_clone).count() as u32;
        }
        let soft = !whole && set.iter().any(|&o| owners[o as usize].kind == Kind::File);
        w.count(&raw, set.iter().flat_map(|&o| { let o = &owners[o as usize]; members[o.first as usize..(o.first + o.count) as usize].iter().map(|m| m.dir) }));
        for &d in &w.visited {
            let r = &mut raw[d as usize];
            if w.cnt[d as usize] >= needed { if soft { r.uncertain += bytes; } else { r.reclaim += bytes; } } else { r.shared_out += bytes; }
        }
        let first = anchors.len();
        for &o in set { let o = &owners[o as usize]; anchors.extend(members[o.first as usize..(o.first + o.count) as usize].iter().map(|m| anchor(m, o.kind))); }
        let have = (anchors.len() - first) as u32;
        groups.push((first as u32, have, if soft { SHARE_SOFT } else { 0 } | if have < needed { SHARE_MISSING } else { 0 }, bytes));
    }
    drop((sets, w, owners, members));
    // 7. Result order: breadth first, children together, largest reclaimable first.
    //    Small directories with nothing special below them are folded into their parent
    //    (their bytes stay in the totals of the parent).
    let small = |r: &Raw| r.flags & F_DIR != 0 && r.flags & F_KEEP == 0 && r.alloc < opt.min_file && r.reclaim + r.uncertain < opt.min_file;
    let used = |r: &Raw| r.flags != 0 && !small(r);
    let mut deg = vec![0u32; count + 1];
    for k in 1..count { let r = &raw[k]; if used(r) { deg[r.parent as usize + 1] += 1; } }
    for k in 0..count { deg[k + 1] += deg[k]; }
    let mut kids = vec![0u32; deg[count] as usize];
    {
        let mut fill = deg.clone();
        for k in 1..count { let r = &raw[k]; if used(r) { let p = r.parent as usize; kids[fill[p] as usize] = k as u32; fill[p] += 1; } }
    }
    let name_of = |r: &Raw| -> &[u8] { let o = (r.name_off & (NAME_CHUNK as u32 - 1)) as usize; &names[(r.flags >> TID_SHIFT) as usize][(r.name_off >> NAME_BITS) as usize][o..o + r.name_len as usize] };
    let mut order: Vec<u32> = Vec::with_capacity(kids.len() + 1);
    let mut new_of = vec![NONE; count]; // record ID -> node ID in the result
    new_of[0] = 0;
    order.push(0);
    let mut out = ScanOut { nodes: Vec::with_capacity(kids.len() + 1), names: Vec::new(), unscanned: Vec::new(), share: Vec::new(), stats: st };
    let mut parent_new: Vec<u32> = Vec::with_capacity(kids.len() + 1);
    parent_new.push(NONE);
    let mut head = 0;
    while head < order.len() {
        let o = order[head] as usize;
        // A small directory is not in `kids` of its parent, so its own children are never reached.
        let ch = &mut kids[deg[o] as usize..deg[o + 1] as usize];
        ch.sort_unstable_by(|&a, &b| {
            let (x, y) = (&raw[a as usize], &raw[b as usize]);
            y.reclaim.cmp(&x.reclaim).then(y.alloc.cmp(&x.alloc)).then_with(|| name_of(x).cmp(name_of(y)))
        });
        let first = order.len() as u32;
        for &c in ch.iter() {
            new_of[c as usize] = order.len() as u32;
            order.push(c);
            parent_new.push(head as u32);
        }
        let r = &raw[o];
        let name = name_of(r);
        let name_off = out.names.len() as u32;
        out.names.extend_from_slice(name);
        out.nodes.push(Node {
            logical: r.logical, alloc: r.alloc, reclaim: r.reclaim, uncertain: r.uncertain, shared_out: r.shared_out,
            parent: parent_new[head], first_child: first, child_count: ch.len() as u32, name_off, files: r.files, name_len: r.name_len, flags: r.flags & FLAG_MASK,
        });
        head += 1;
    }
    out.unscanned = unread.into_iter().filter(|u| new_of[u.0 as usize] != NONE).map(|(id, e)| Unread { id: new_of[id as usize], errno: e }).collect();
    out.unscanned.sort_unstable();
    // 8. Share groups with node IDs of the result. A record that the result does not show
    //    stands for the nearest directory above it. Groups inside one node tell nothing: removed.
    //    Groups with the same nodes become one group.
    let mut packed: Vec<u32> = Vec::new();
    let mut at: Vec<u32> = Vec::new();
    let mut ids: Vec<u32> = Vec::new();
    for &(first, n, flags, bytes) in &groups {
        ids.clear();
        for &a in &anchors[first as usize..(first + n) as usize] {
            let mut a = a;
            while new_of[a as usize] == NONE { a = raw[a as usize].parent; }
            ids.push(new_of[a as usize]);
        }
        ids.sort_unstable();
        ids.dedup();
        if ids.len() < 2 { continue; }
        at.push(packed.len() as u32);
        packed.extend([ids.len() as u32, flags, bytes as u32, (bytes >> 32) as u32]);
        packed.extend(&ids);
    }
    drop((anchors, groups));
    let key = |p: u32| { let p = p as usize; (&packed[p + 4..p + 4 + packed[p] as usize], packed[p + 1]) };
    at.sort_unstable_by(|&a, &b| key(a).cmp(&key(b)));
    let wide = |w: &[u32]| w[0] as u64 | (w[1] as u64) << 32; // the bytes of a group: low word, high word
    let mut last: Option<usize> = None; // position in out.share of the group before
    for &p in &at {
        let (nodes, flags) = key(p);
        let bytes = wide(&packed[p as usize + 2..]);
        if let Some(q) = last.filter(|&q| out.share[q + 1] == flags && &out.share[q + 4..] == nodes) {
            let sum = wide(&out.share[q + 2..]) + bytes;
            (out.share[q + 2], out.share[q + 3]) = (sum as u32, (sum >> 32) as u32);
            continue;
        }
        last = Some(out.share.len());
        out.share.extend_from_slice(&packed[p as usize..p as usize + 4 + nodes.len()]);
    }
    out
}
