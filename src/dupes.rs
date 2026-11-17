//! `dupes`: files with equal content that do not share blocks.
//! This is the only command that reads file contents. The reads are staged, so most files
//! are read only at their edges, and a budget limits the total (docs/proprietary/DUPES.md).
use crate::query::esc;
use crate::tree::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

pub struct Options { pub min: u64, pub max_read: u64, pub confirm: bool, pub limit: usize }

/// Stage 2 reads the first and the last 64 KiB. Stage 3 reads 16 blocks of 64 KiB.
const BLOCK: u64 = 64 << 10;
const SAMPLES: u64 = 16;
const PATHS: usize = 10;

type Key = [u8; 16];

#[derive(Clone, Copy, PartialEq)]
enum Stage { Edges, Samples, Full }

struct Reader { left: u64, read: u64, buf: Vec<u8> }

/// The answer of one read of one file.
enum Read { Key(Key), /// The read budget does not permit the read.
    Budget, /// A second name of a file that is in the list already (a hard link): not a copy.
    SameFile, /// The file cannot be opened or read, or it changed after the scan.
    Failed }

/// Zeros for the holes of a sparse file. A static block: no memory is used for it.
static ZEROS: [u8; 64 << 10] = [0; 64 << 10];

/// The reads must not load the machine or push the data of other programs out of memory.
fn be_gentle() {
    const IOPOL_TYPE_DISK: i32 = 0;
    const IOPOL_SCOPE_PROCESS: i32 = 0;
    const IOPOL_THROTTLE: i32 = 3;
    extern "C" { fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32; }
    unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS, IOPOL_THROTTLE); }
    crate::sys::set_qos(false);
}

impl Reader {
    /// Reads `len` bytes at `off` into the hash. False: the file is shorter than the scan said.
    fn part(&mut self, f: &File, off: u64, len: u64, h: &mut blake3::Hasher) -> bool {
        let (mut off, end) = (off, off + len);
        while off < end {
            let want = (end - off).min(self.buf.len() as u64) as usize;
            match f.read_at(&mut self.buf[..want], off) {
                Ok(0) | Err(_) => return false,
                Ok(k) => { h.update(&self.buf[..k]); off += k as u64; self.read += k as u64; self.left = self.left.saturating_sub(k as u64); }
            }
        }
        true
    }

    /// The key of one file for one stage. `holes`: the scan says that the file is sparse
    /// and not compressed, so its holes can be skipped. For a compressed file the kernel
    /// gives no data map, and a hole there is not a hole.
    fn key(&mut self, path: &[u8], size: u64, stage: Stage, holes: bool, seen: &mut HashSet<(u64, u64)>) -> Read {
        let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(std::ffi::OsStr::from_bytes(path)) else { return Read::Failed };
        let Ok(md) = f.metadata() else { return Read::Failed };
        // The size of the scan is the data and the resource fork together.
        let Some(fork) = size.checked_sub(md.len()) else { return Read::Failed };
        if !md.file_type().is_file() { return Read::Failed; }
        if stage == Stage::Edges && !seen.insert((md.dev(), md.ino())) { return Read::SameFile; }
        let size = md.len();
        let need = match stage { Stage::Edges => size.min(2 * BLOCK) + fork, Stage::Samples => size.min(SAMPLES * BLOCK), Stage::Full if holes => (md.blocks() * 512).min(size), Stage::Full => size };
        if need > self.left { return Read::Budget; }
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1); }
        // The edges and samples are 64 KiB each. Only a full read uses a larger buffer.
        if stage == Stage::Full && self.buf.len() < 1 << 20 { self.buf.resize(1 << 20, 0); }
        let mut h = blake3::Hasher::new();
        h.update(&size.to_le_bytes());
        // The resource fork is read in full with the edges: later stages see only files with equal forks.
        if stage == Stage::Edges && fork > 0 {
            let mut p = path.to_vec();
            p.extend_from_slice(b"/..namedfork/rsrc");
            let Ok(rf) = File::open(std::ffi::OsStr::from_bytes(&p)) else { return Read::Failed };
            if rf.metadata().map(|m| m.len()).ok() != Some(fork) || !self.part(&rf, 0, fork, &mut h) { return Read::Failed; }
        }
        let ok = match stage {
            Stage::Edges if size <= 2 * BLOCK => self.part(&f, 0, size, &mut h),
            Stage::Edges => self.part(&f, 0, BLOCK, &mut h) && self.part(&f, size - BLOCK, BLOCK, &mut h),
            Stage::Samples if size <= SAMPLES * BLOCK => self.part(&f, 0, size, &mut h),
            // Fixed places, spread over the file, the same for all files of this size.
            Stage::Samples => (1..=SAMPLES).all(|k| self.part(&f, (size / (SAMPLES + 1) * k) & !(BLOCK - 1), BLOCK, &mut h)),
            Stage::Full if holes => self.sparse(&f, size, &mut h),
            Stage::Full => self.part(&f, 0, size, &mut h),
        };
        if !ok { return Read::Failed; }
        let mut k = [0u8; 16];
        k.copy_from_slice(&h.finalize().as_bytes()[..16]);
        Read::Key(k)
    }

    /// The full content of a sparse file. A hole is not read: zeros go into the hash.
    fn sparse(&mut self, f: &File, size: u64, h: &mut blake3::Hasher) -> bool {
        let fd = f.as_raw_fd();
        let mut pos = 0u64;
        while pos < size {
            let data = unsafe { libc::lseek(fd, pos as i64, libc::SEEK_DATA) };
            // ENXIO: no data after `pos`. Each other error: the map is not usable, read it all.
            let data = if data >= 0 { (data as u64).min(size) } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) { size } else { return self.part(f, pos, size - pos, h) };
            let mut hole = data - pos;
            while hole > 0 { let k = hole.min(ZEROS.len() as u64); h.update(&ZEROS[..k as usize]); hole -= k; }
            if data >= size { break; }
            let end = unsafe { libc::lseek(fd, data as i64, libc::SEEK_HOLE) };
            let end = if end <= data as i64 { size } else { (end as u64).min(size) };
            if !self.part(f, data, end - data, h) { return false; }
            pos = end;
        }
        true
    }
}

fn abs(t: &Tree, i: u32) -> Vec<u8> {
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut c = i;
    while c != 0 { parts.push(t.name(c)); c = t.nodes[c as usize].parent; }
    let mut p = t.root.to_vec();
    for x in parts.iter().rev() { if !p.ends_with(b"/") { p.push(b'/'); } p.extend_from_slice(x); }
    p
}

/// True if node `i` is `base` or below it. A parent has a smaller ID than its children.
fn below(t: &Tree, mut i: u32, base: u32) -> bool {
    while i > base { i = t.nodes[i as usize].parent; }
    i == base
}

/// One candidate: its node, and the key of its blocks. Files that share all their blocks
/// (clones, hard links) have the same key.
type Cand = (u32, u32);

pub fn dupes(t: &Tree, base: u32, o: &Options) -> String {
    let min = o.min.max(1);
    let wanted = |i: u32| { let n = &t.nodes[i as usize]; n.flags & F_FILE != 0 && n.flags & (F_DATALESS | F_UNREADABLE) == 0 && n.logical >= min && n.alloc > 0 };
    // Stage 1, no read: files that share all their blocks (clones, hard links) are one file.
    // Only files that can be candidates go into the map: on a full disk most groups are small files.
    let mut same: HashMap<u32, u32> = HashMap::new();
    for (_, bytes, nodes) in t.groups() {
        if wanted(nodes[0]) && nodes.iter().all(|&i| t.nodes[i as usize].flags & F_FILE != 0 && t.nodes[i as usize].alloc == bytes) { for &i in nodes { same.insert(i, nodes[0]); } }
    }
    // Stage 0: files below `base` of the minimum size and larger, one for each set of blocks.
    // The file that stands for a set is one below `base`, so no path outside it is read or shown.
    let mut cand: Vec<(u64, u32, u32)> = Vec::new(); // (size, key, node)
    let mut stack = vec![base];
    while let Some(i) = stack.pop() {
        if t.nodes[i as usize].flags & F_DIR != 0 { stack.extend(t.children(i)); continue; }
        if wanted(i) { cand.push((t.nodes[i as usize].logical, *same.get(&i).unwrap_or(&i), i)); }
    }
    drop(same);
    cand.sort_unstable();
    cand.dedup_by_key(|c| (c.0, c.1));
    let files = cand.len();
    let mut groups: Vec<Vec<Cand>> = Vec::new();
    for c in cand.chunk_by(|a, b| a.0 == b.0) { if c.len() > 1 { groups.push(c.iter().map(|x| (x.2, x.1)).collect()); } }
    drop(cand);
    let candidates: usize = groups.iter().map(|g| g.len()).sum();

    let mut r = Reader { left: o.max_read, read: 0, buf: vec![0u8; BLOCK as usize] };
    if candidates > 0 { be_gentle(); }
    let mut seen = HashSet::new();
    let (mut skipped, mut skipped_bytes, mut failed) = (0u64, 0u64, 0u64);
    let alloc = |i: u32| t.nodes[i as usize].alloc;
    let mut stages = vec![Stage::Edges, Stage::Samples];
    if o.confirm { stages.push(Stage::Full); }
    for stage in stages {
        let mut next: Vec<Vec<Cand>> = Vec::new();
        for g in groups {
            let size = t.nodes[g[0].0 as usize].logical;
            // A small file was read in full by an earlier stage: no more reads.
            if (stage == Stage::Samples && size <= 2 * BLOCK) || (stage == Stage::Full && size <= SAMPLES * BLOCK) { next.push(g); continue; }
            let mut by: HashMap<Key, Vec<Cand>> = HashMap::new();
            let mut out_of_budget = false;
            for &c in &g {
                let f = t.nodes[c.0 as usize].flags;
                match r.key(&abs(t, c.0), size, stage, f & F_SPARSE != 0 && f & F_COMPRESSED == 0, &mut seen) {
                    Read::Key(k) => by.entry(k).or_default().push(c),
                    Read::Budget => { out_of_budget = true; break; }
                    Read::SameFile => {}
                    Read::Failed => failed += 1,
                }
            }
            if out_of_budget { skipped += 1; skipped_bytes += g.iter().map(|c| alloc(c.0)).sum::<u64>(); continue; }
            let mut parts: Vec<Vec<Cand>> = by.into_values().filter(|v| v.len() > 1).collect();
            parts.sort_unstable();
            next.extend(parts);
        }
        groups = next;
    }

    // Bytes that the copies of a group share with each other (a clone with a changed block):
    // they are on the disk one time, so they are not waste. One pass over the share groups.
    let group_of: HashMap<u32, usize> = groups.iter().enumerate().flat_map(|(gi, g)| g.iter().map(move |c| (c.1, gi))).collect();
    let mut shared = vec![0u64; groups.len()];
    // Bytes of a copy that stay in use when all its names below `base` are deleted: a hard
    // link or a clone outside `base` (or outside the scan) holds them. Key: the key of the copy.
    let mut held: HashMap<u32, u64> = HashMap::new();
    if !groups.is_empty() {
        let mut keys: Vec<(usize, u32)> = Vec::new();
        for (flags, bytes, nodes) in t.groups() {
            keys.clear();
            // A node that is not in the map of whole sets has itself as its key.
            keys.extend(nodes.iter().filter_map(|&i| group_of.get(&i).map(|&gi| (gi, i))));
            if keys.is_empty() { continue; }
            keys.sort_unstable();
            keys.dedup();
            let outside = flags & (SHARE_MISSING | SHARE_SOFT) != 0 || nodes.iter().any(|&i| !below(t, i, base));
            for &(_, k) in &keys { *held.entry(k).or_default() += if outside { bytes } else { 0 }; }
            if outside || flags & SHARE_ALLOC != 0 { continue; }
            for k in keys.chunk_by(|a, b| a.0 == b.0) { shared[k[0].0] += bytes * (k.len() as u64 - 1); }
        }
    }
    // The bytes that come back when the names of one copy below `base` are deleted.
    let free = |c: &Cand| {
        // A hard link in no group: its other names are not in the scan.
        let lone_link = t.nodes[c.0 as usize].flags & F_HARDLINK != 0 && !held.contains_key(&c.1);
        if lone_link { 0 } else { alloc(c.0).saturating_sub(held.get(&c.1).copied().unwrap_or(0)) }
    };
    let any_held = groups.iter().flatten().any(|c| free(c) < alloc(c.0));
    // Waste: the free bytes of all copies, less the shared ones, less the one copy that stays
    // (the copy that frees the smallest number of bytes).
    let wasted: Vec<u64> = groups.iter().zip(&shared).map(|(g, &sh)| {
        g.iter().map(free).sum::<u64>().saturating_sub(sh).saturating_sub(g.iter().map(free).min().unwrap_or(0))
    }).collect();
    let dirs_not_read = t.unscanned.iter().filter(|u| below(t, u.id, base)).count();
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_by(|&a, &b| wasted[b].cmp(&wasted[a]).then_with(|| groups[a].cmp(&groups[b])));
    let total: u64 = wasted.iter().sum();
    let big = |g: &Vec<Cand>| t.nodes[g[0].0 as usize].logical > SAMPLES * BLOCK;
    let rows: Vec<String> = order.iter().take(o.limit).map(|&gi| {
        let g = &groups[gi];
        let paths: Vec<String> = g.iter().take(PATHS).map(|c| esc(&String::from_utf8_lossy(&abs(t, c.0)))).collect();
        format!("{{\"size\":{},\"copies\":{},\"wasted\":{},\"certainty\":\"{}\",\"paths\":[{}]{}}}", t.nodes[g[0].0 as usize].logical, g.len(), wasted[gi], if o.confirm || !big(g) { "confirmed" } else { "probable" }, paths.join(","),
            if g.len() > PATHS { format!(",\"paths_more\":{}", g.len() - PATHS) } else { String::new() })
    }).collect();
    let mut notes: Vec<&str> = Vec::new();
    if !o.confirm && groups.iter().any(big) { notes.push("probable: the size, the first and last 64 KiB, and 16 samples are equal. --confirm reads the full files."); }
    if skipped > 0 { notes.push("not_checked: the read budget was used. Give a larger --max-read, or a larger --min."); }
    if failed > 0 { notes.push("files_not_read: files that could not be opened or read, or that changed after the scan. They are in no group."); }
    if dirs_not_read > 0 { notes.push("dirs_not_read: directories and files below the path that the scan could not read. Their files are in no group."); }
    if any_held { notes.push("Some copies have hard links or clones outside the path (or possibly outside the scan). wasted does not count the bytes that these hold."); }
    if !groups.is_empty() { notes.push("wasted: the bytes that come back if only one copy of each group stays. A clone or a hard link of a file is not a copy: it uses no more blocks."); }
    format!("{{\"schema\":1,\"command\":\"dupes\",\"path\":{},\"scan_root\":{},\"scan_age_s\":{},\"min_size\":{},\"files\":{files},\"candidates\":{candidates},\"read_bytes\":{},\"read_budget\":{},\"complete\":{},\"wasted\":{total},\"groups\":[{}]{},\"not_checked\":{{\"groups\":{skipped},\"bytes\":{skipped_bytes},\"files_not_read\":{failed},\"dirs_not_read\":{dirs_not_read}}},\"notes\":[{}]}}",
        esc(&t.abs_path(base)), esc(&String::from_utf8_lossy(t.root)), crate::query::age(t), o.min, r.read, o.max_read, skipped == 0 && failed == 0 && dirs_not_read == 0,
        if rows.is_empty() { String::new() } else { format!("\n{}\n", rows.join(",\n")) },
        if groups.len() > o.limit { format!(",\"groups_more\":{}", groups.len() - o.limit) } else { String::new() },
        notes.iter().map(|x| esc(x)).collect::<Vec<_>>().join(","))
}
