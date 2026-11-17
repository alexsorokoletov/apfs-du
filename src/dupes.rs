//! `dupes`: files with equal content that do not share blocks.
//! This is the only command that reads file contents. The reads are staged, so most files
//! are read only at their edges, and a budget limits the total (docs/proprietary/DUPES.md).
use crate::query::esc;
use crate::tree::*;
use std::collections::HashMap;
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

struct Reader { left: u64, read: u64, buf: Vec<u8>, zeros: Vec<u8> }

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

    /// The key of one file for one stage. Err(true): the budget does not permit the read.
    /// Err(false): the file cannot be read, or it changed after the scan.
    fn key(&mut self, path: &[u8], size: u64, stage: Stage, seen: &mut HashMap<(u64, u64), ()>) -> Result<Key, bool> {
        let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(std::ffi::OsStr::from_bytes(path)).map_err(|_| false)?;
        let md = f.metadata().map_err(|_| false)?;
        if !md.file_type().is_file() || md.len() != size { return Err(false); }
        // A second name of a file that is in the list already (a hard link) is not a copy.
        if stage == Stage::Edges && seen.insert((md.dev(), md.ino()), ()).is_some() { return Err(false); }
        let need = match stage { Stage::Edges => size.min(2 * BLOCK), Stage::Samples => size.min(SAMPLES * BLOCK), Stage::Full => (md.blocks() * 512).min(size) };
        if need > self.left { return Err(true); }
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1); }
        let mut h = blake3::Hasher::new();
        let ok = match stage {
            Stage::Edges if size <= 2 * BLOCK => self.part(&f, 0, size, &mut h),
            Stage::Edges => self.part(&f, 0, BLOCK, &mut h) && self.part(&f, size - BLOCK, BLOCK, &mut h),
            Stage::Samples if size <= SAMPLES * BLOCK => self.part(&f, 0, size, &mut h),
            // Fixed places, spread over the file, the same for all files of this size.
            Stage::Samples => (1..=SAMPLES).all(|k| self.part(&f, (size / (SAMPLES + 1) * k) & !(BLOCK - 1), BLOCK, &mut h)),
            Stage::Full => self.full(&f, size, &mut h),
        };
        if !ok { return Err(false); }
        let mut k = [0u8; 16];
        k.copy_from_slice(&h.finalize().as_bytes()[..16]);
        Ok(k)
    }

    /// The full content. A hole of a sparse file is not read: zeros go into the hash.
    fn full(&mut self, f: &File, size: u64, h: &mut blake3::Hasher) -> bool {
        let fd = f.as_raw_fd();
        let mut pos = 0u64;
        while pos < size {
            let data = unsafe { libc::lseek(fd, pos as i64, libc::SEEK_DATA) };
            let data = if data < 0 { size } else { (data as u64).min(size) };
            let mut hole = data - pos;
            while hole > 0 { let k = hole.min(self.zeros.len() as u64); h.update(&self.zeros[..k as usize]); hole -= k; }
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

pub fn dupes(t: &Tree, base: u32, o: &Options) -> String {
    // Stage 1, no read: files that share all their blocks (clones, hard links) are one file.
    let whole = |i: u32, bytes: u64| { let n = &t.nodes[i as usize]; n.flags & F_FILE != 0 && n.alloc == bytes };
    let mut same: HashMap<u32, u32> = HashMap::new();
    for (_, bytes, nodes) in t.groups() {
        if nodes.iter().all(|&i| whole(i, bytes)) { for &i in nodes { same.insert(i, nodes[0]); } }
    }
    // Stage 0: files below `base` of the minimum size and larger, one for each set of blocks.
    let mut cand: Vec<(u64, u32)> = Vec::new();
    let mut stack = vec![base];
    while let Some(i) = stack.pop() {
        let n = &t.nodes[i as usize];
        if n.flags & F_DIR != 0 { stack.extend(t.children(i)); continue; }
        if n.flags & (F_DATALESS | F_UNREADABLE) != 0 || n.logical < o.min.max(1) || n.alloc == 0 { continue; }
        cand.push((n.logical, *same.get(&i).unwrap_or(&i)));
    }
    cand.sort_unstable();
    cand.dedup();
    let files = cand.len();
    let mut groups: Vec<Vec<u32>> = Vec::new();
    for c in cand.chunk_by(|a, b| a.0 == b.0) { if c.len() > 1 { groups.push(c.iter().map(|x| x.1).collect()); } }
    let candidates: usize = groups.iter().map(|g| g.len()).sum();

    let mut r = Reader { left: o.max_read, read: 0, buf: vec![0u8; 1 << 20], zeros: vec![0u8; 1 << 20] };
    if candidates > 0 { be_gentle(); }
    let mut seen = HashMap::new();
    let (mut skipped, mut skipped_bytes) = (0u64, 0u64);
    let mut stages = vec![Stage::Edges, Stage::Samples];
    if o.confirm { stages.push(Stage::Full); }
    for stage in stages {
        let mut next: Vec<Vec<u32>> = Vec::new();
        for g in groups {
            let size = t.nodes[g[0] as usize].logical;
            // A small file was read in full by an earlier stage: no more reads.
            if (stage == Stage::Samples && size <= 2 * BLOCK) || (stage == Stage::Full && size <= SAMPLES * BLOCK) { next.push(g); continue; }
            let mut by: HashMap<Key, Vec<u32>> = HashMap::new();
            let mut out_of_budget = false;
            for &i in &g {
                match r.key(&abs(t, i), size, stage, &mut seen) {
                    Ok(k) => by.entry(k).or_default().push(i),
                    Err(true) => { out_of_budget = true; break; }
                    Err(false) => {}
                }
            }
            if out_of_budget { skipped += 1; skipped_bytes += g.iter().map(|&i| t.nodes[i as usize].alloc).sum::<u64>(); continue; }
            let mut parts: Vec<Vec<u32>> = by.into_values().filter(|v| v.len() > 1).collect();
            parts.sort_unstable();
            next.extend(parts);
        }
        groups = next;
    }

    let wasted = |g: &Vec<u32>| g.iter().map(|&i| t.nodes[i as usize].alloc).sum::<u64>() - g.iter().map(|&i| t.nodes[i as usize].alloc).max().unwrap_or(0);
    groups.sort_by(|a, b| wasted(b).cmp(&wasted(a)).then_with(|| a.cmp(b)));
    let total: u64 = groups.iter().map(wasted).sum();
    let rows: Vec<String> = groups.iter().take(o.limit).map(|g| {
        let size = t.nodes[g[0] as usize].logical;
        let sure = o.confirm || size <= SAMPLES * BLOCK;
        let paths: Vec<String> = g.iter().take(PATHS).map(|&i| esc(&String::from_utf8_lossy(&abs(t, i)))).collect();
        format!("{{\"size\":{size},\"copies\":{},\"wasted\":{},\"certainty\":\"{}\",\"paths\":[{}]{}}}", g.len(), wasted(g), if sure { "confirmed" } else { "probable" }, paths.join(","),
            if g.len() > PATHS { format!(",\"paths_more\":{}", g.len() - PATHS) } else { String::new() })
    }).collect();
    let mut notes: Vec<&str> = Vec::new();
    if groups.iter().any(|g| !o.confirm && t.nodes[g[0] as usize].logical > SAMPLES * BLOCK) { notes.push("probable: the size, the first and last 64 KiB, and 16 samples are equal. --confirm reads the full files."); }
    if skipped > 0 { notes.push("not_checked: the read budget was used. Give a larger --max-read, or a larger --min."); }
    if !groups.is_empty() { notes.push("wasted: the bytes that come back if only one copy of each group stays. A clone or a hard link of a file is not a copy: it uses no more blocks."); }
    format!("{{\"schema\":1,\"command\":\"dupes\",\"path\":{},\"scan_root\":{},\"scan_age_s\":{},\"min_size\":{},\"files\":{files},\"candidates\":{candidates},\"read_bytes\":{},\"read_budget\":{},\"complete\":{},\"wasted\":{total},\"groups\":[{}]{},\"not_checked\":{{\"groups\":{skipped},\"bytes\":{skipped_bytes}}},\"notes\":[{}]}}",
        esc(&t.abs_path(base)), esc(&String::from_utf8_lossy(t.root)), crate::query::age(t), o.min, r.read, o.max_read, skipped == 0,
        if rows.is_empty() { String::new() } else { format!("\n{}\n", rows.join(",\n")) },
        if groups.len() > o.limit { format!(",\"groups_more\":{}", groups.len() - o.limit) } else { String::new() },
        notes.iter().map(|x| esc(x)).collect::<Vec<_>>().join(","))
}
