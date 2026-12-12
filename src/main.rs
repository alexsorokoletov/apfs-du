//! chonkmap: read-only APFS disk space analyzer for coding agents.
//! Copyright © 2026 Alex Sorokoletov. MIT License.
mod dupes;
mod human;
mod query;
mod scan;
mod sys;
mod tree;

use query::{esc, Metric};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use tree::{Mapped, Tree};

const DATA: &str = "/System/Volumes/Data";
/// Files that can share blocks are opened to read their extents only from this size.
const MAP_MIN: u64 = 128 * 1024;
/// A query scans again when the cache is older than this number of seconds.
const MAX_AGE: u64 = 60;
/// A query does not start a scan of a full volume with more files than this (about 2 seconds
/// of scan), and a scan that a query starts stops after this number of entries.
/// CHONKMAP_BIG_VOLUME sets another limit.
const BIG_VOLUME: u64 = 500_000;
/// A kept scan is deleted after this number of seconds. CHONKMAP_CACHE_TTL sets another limit.
const CACHE_TTL: u64 = 24 * 3600;

const HELP: &str = r#"chonkmap - what uses the real space on an APFS disk.
It never changes or deletes your files. It writes no file, unless you give --keep. It reads no file contents, but for dupes.

SIZES (bytes), for each file or directory:
  reclaimable      Bytes that become free if you delete the item. Use this number.
  reclaimable_max  Upper limit. Shown when the value is a range (see NOTES).
  allocated        Blocks the item refers to. Same as `du`. Clones are counted each time.
  logical          Apparent size (`ls -l`). A directory counts a hard-linked file one time.
  shared_outside   Bytes also used by clones or hard links that are not below the item.
                   They become free only when the partners are deleted too.
  APFS rules applied: clones, hard links, sparse, compressed and dataless (cloud) files.

COMMANDS
  scan DIR         Walk DIR and print a summary. `scan /` is the whole disk: exact
                   values, but minutes of work. Give --keep to save it for queries.
  top [PATH]       The N largest items below PATH that do not overlap. Large directories
                   are split until no directory is larger than total/N.
  tree [PATH]      Nested view of PATH, largest first.
  explain PATH...  All sizes for one path, the items it shares blocks with, and notes
                   that tell why. Two or more paths: the bytes that the set frees when
                   all of it is deleted ("together").
  diff [OLD NEW]   What changed between two cache files. With no arguments: the last
                   two kept scans of the same PATH.
  dupes DIR        Files with equal content that are real copies (not clones or hard
                   links), and the bytes that one copy alone would save. Reads file
                   contents: 128K, then 1M of samples for each candidate ("probable").
                   --confirm reads the full files. --min SIZE: smallest file (10M).
                   --max-read SIZE: read budget (2G).
  batch DIR -- QUERY -- QUERY ...
                   One scan of DIR answers many top, tree and explain queries (their
                   paths are relative to DIR). Use it for more than one question:
                   chonkmap batch ~/proj -- top . -n 5 -- explain a b -- tree src
  clean            Delete the kept scans in the current directory now.
  volume [PATH]    Container size, free space, snapshots, and the gap between the scan
                   and the bytes the volume uses (gap = snapshots, purgeable, metadata).

OUTPUT
  JSON when an agent or a pipe reads the output. Text when a person runs the tool in
  a terminal. To force one: --json, --text, --format json|text, or CHONKMAP_FORMAT.
  JSON has exact bytes. Text has rounded sizes in decimal units (1 MB = 1,000,000).
  Fields:
  kind         file, dir, or rest.
  rest         The bytes of a directory that are not in its listed items. top: a row
               (path "dir/*", or "*" for PATH). tree: a field of each directory.
               Parts: shared_between_children (blocks that the items share with each
               other; free when all of them are deleted), small_files (files below
               --min-file), and in tree not_shown (items cut by -n or --min).
  flags        clone, hard_link, sparse, compressed, dataless, unscanned, other_volume.
  exact        false = the value is a range from reclaimable to reclaimable_max.
  shared_with  explain: the items that use the same blocks, with the shared bytes.
  shared_inside  explain DIR: groups of items below DIR that share blocks with each
               other. A group frees its bytes when all its items are deleted.
  live         explain FILE, read now: frees_now (bytes free at once; snapshots can hold
               the others), links (hard-link names), clones (files with these blocks,
               this file included; 1 = no clone).
  scan_root, scan_age_s  The scan that gave the answer.
  volume       snapshots: null = the count cannot be read. volume_used is read now;
               reconcile.volume_used_at_scan was read when the scan ran.
  sharing      scan: files that can share blocks. full_clones: all blocks are shared
               with a clone. part_clones: some blocks are shared. hard_link_names.
               part_clones_not_mapped: part clones below 128K, not opened; their
               bytes are the range (--exact opens them). full_volume: DIR is a
               volume root, so all partners are in the scan.

OPTIONS
  -n N             Item limit (top: 10, tree: 10 for each directory, diff: 10).
  --by M           Sort by reclaimable (default), allocated, or logical.
  --files          top: list files only.
  --depth D        tree: levels below PATH (default 2).
  --min SIZE       tree: hide items smaller than SIZE (example: 100M).
  --keep           scan, top, tree, explain: save the scan as a cache file (it holds
                   names of files and directories) in the current directory:
                   ./chonkmap-scan-ID.cache. Queries find it only from that directory.
                   Delete it when you are done (chonkmap clean). A run of the tool
                   in that directory deletes it after 24 hours.
  --cache FILE     Cache file to write or read, in place of the default one.
  --no-cache       Read no kept scan: scan PATH now and answer from memory.
  --max-age AGE    top, tree, explain: the oldest cache to use (default 60s).
                   Examples: 30s, 5m, 1h. 0 = scan again each time. never = any age.
  --min-file SIZE  Files smaller than this are summed, not listed (default 1M).
  --threads N      Worker threads of a scan (default 2; 4 is faster, loads the kernel).
  --background     Scan at low priority, on the efficiency cores.
  --exact          Read the block addresses of all files that can share blocks
                   (default: only files of 128K and larger; smaller ones give a range).
  An option that the command does not use is an error.

NOTES
  top, tree and explain scan PATH and answer from memory ("scanned" in the result).
  For many queries on a large directory, run `chonkmap scan DIR --keep` first: then
  they read the kept scan and answer in milliseconds.
  If the kept scan is older than --max-age, they scan again first ("rescanned").
  If fresh scans overlap, the one with the widest root answers (see scan_root).
  They never start a scan of a full volume with more than 500,000 files: run
  `chonkmap scan / --keep` one time. An old kept scan of it gives "stale" with the age.
  A scan that a query starts (no kept scan) stops after 500,000 entries with an
  error: for a large directory (the home folder), run `chonkmap scan DIR --keep`
  first. CHONKMAP_BIG_VOLUME sets another limit for both.
  "partial": true means some paths were not read (see "unscanned"). Give the terminal
  Full Disk Access to read them.
  A scan of a directory cannot see partners of clones outside it, so it can give a
  range. Exact values need a scan of the full volume.
  Files below --min-file have no record: explain reads such a file live, without
  its partners. The value of its directory includes it.
  Snapshots hold blocks of deleted files until the snapshot is deleted.

EXAMPLE
  chonkmap top ~/Library -n 15 && chonkmap explain ~/Library/Caches
  chonkmap explain build-a build-b     (what do the two free together?)

Exit codes: 0 success, 1 error, 2 usage error, 3 partial scan (results are valid, not complete).
"#;

#[derive(Clone)]
struct Args { cmd: String, pos: Vec<String>, n: Option<usize>, by: Metric, files: bool, depth: u32, min: u64, cache: Option<PathBuf>, no_cache: bool, keep: bool, max_read: u64, confirm: bool, min_set: bool, min_file: u64, threads: Option<usize>, background: bool, exact: bool, map_min: u64, max_age: Option<u64>, max_age_set: bool, given: Vec<String> }

/// True = text for a person. False = JSON.
static TEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Variables that coding agents set for the commands they run.
const AGENT_ENV: [&str; 8] = ["CLAUDECODE", "CODEX_SANDBOX", "CODEX_THREAD_ID", "OPENCODE", "AI_AGENT", "AGENT", "CURSOR_AGENT", "GEMINI_CLI"];

/// Order: an option, then CHONKMAP_FORMAT, then JSON for an agent or a pipe, then text.
fn pick_format() {
    let args: Vec<String> = std::env::args().collect();
    let mut want: Option<String> = env_opt("FORMAT");
    for (i, x) in args.iter().enumerate() {
        match x.as_str() {
            "--json" => want = Some("json".into()),
            "--text" => want = Some("text".into()),
            "--format" => want = args.get(i + 1).cloned(),
            _ => {}
        }
    }
    let text = match want.as_deref() {
        Some("json") => false,
        Some("text") => true,
        Some(other) => usage(&format!("format {other} is not known. Use json or text")),
        None => !AGENT_ENV.iter().any(|v| std::env::var_os(v).is_some()) && unsafe { libc::isatty(1) } == 1,
    };
    TEXT.store(text, std::sync::atomic::Ordering::Relaxed);
}

fn emit(json: &str) {
    if TEXT.load(std::sync::atomic::Ordering::Relaxed) { print!("{}", human::render(json)) } else { println!("{json}") }
}

fn usage(msg: &str) -> ! { emit(&format!("{{\"schema\":1,\"error\":{},\"hint\":\"run chonkmap --help\"}}", esc(msg))); std::process::exit(2) }
fn fail(msg: &str) -> ! { emit(&format!("{{\"schema\":1,\"error\":{}}}", esc(msg))); std::process::exit(1) }

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mul) = match s.chars().last()?.to_ascii_uppercase() {
        'K' => (&s[..s.len() - 1], 1u64 << 10),
        'M' => (&s[..s.len() - 1], 1 << 20),
        'G' => (&s[..s.len() - 1], 1 << 30),
        'T' => (&s[..s.len() - 1], 1 << 40),
        _ => (s, 1),
    };
    num.parse::<f64>().ok().filter(|v| *v >= 0.0).map(|v| (v * mul as f64) as u64)
}

/// "never" = no limit. A number is seconds; s, m and h are units.
fn parse_age(s: &str) -> Option<Option<u64>> {
    if s == "never" { return Some(None); }
    let (num, mul) = match s.chars().last()? { 's' => (&s[..s.len() - 1], 1), 'm' => (&s[..s.len() - 1], 60), 'h' => (&s[..s.len() - 1], 3600), _ => (s, 1) };
    num.parse::<u64>().ok().map(|v| Some(v * mul))
}

fn parse_args(argv: Vec<String>) -> Args {
    let mut a = Args { cmd: String::new(), pos: vec![], n: None, by: Metric::Reclaim, files: false, depth: 2, min: 0, cache: None, no_cache: false, keep: false, max_read: 2 << 30, confirm: false, min_set: false, min_file: 1 << 20, threads: None, background: false, exact: false, map_min: MAP_MIN, max_age: Some(MAX_AGE), max_age_set: false, given: vec![] };
    let mut it = argv.into_iter();
    while let Some(x) = it.next() {
        let mut val = |name: &str| it.next().unwrap_or_else(|| usage(&format!("{name} needs a value")));
        if x.starts_with('-') && x.len() > 1 { a.given.push(x.clone()); }
        match x.as_str() {
            "-h" | "--help" | "help" => { print!("{HELP}"); std::process::exit(0) }
            "-V" | "--version" => { println!("chonkmap {}", env!("CHONKMAP_VERSION")); std::process::exit(0) }
            "-n" => a.n = Some(val("-n").parse().unwrap_or_else(|_| usage("-n needs a number"))),
            "--by" => a.by = Metric::parse(&val("--by")).unwrap_or_else(|| usage("--by needs reclaimable, allocated or logical")),
            "--json" | "--text" => {}
            "--format" => { val("--format"); }
            "--files" => a.files = true,
            "--depth" => a.depth = val("--depth").parse().unwrap_or_else(|_| usage("--depth needs a number")),
            "--min" => { a.min = parse_size(&val("--min")).unwrap_or_else(|| usage("--min needs a size, for example 100M")); a.min_set = true }
            "--max-read" => a.max_read = parse_size(&val("--max-read")).unwrap_or_else(|| usage("--max-read needs a size, for example 2G")),
            "--confirm" => a.confirm = true,
            "--cache" => a.cache = Some(PathBuf::from(val("--cache"))),
            "--no-cache" => a.no_cache = true,
            "--keep" => a.keep = true,
            "--min-file" => a.min_file = parse_size(&val("--min-file")).unwrap_or_else(|| usage("--min-file needs a size, for example 1M")),
            "--threads" => a.threads = Some(val("--threads").parse().unwrap_or_else(|_| usage("--threads needs a number"))),
            "--background" => a.background = true,
            "--exact" => a.exact = true,
            "--max-age" => { a.max_age = parse_age(&val("--max-age")).unwrap_or_else(|| usage("--max-age needs seconds (60, 30s, 5m, 1h) or never")); a.max_age_set = true }
            "--map-min" => a.map_min = parse_size(&val("--map-min")).unwrap_or_else(|| usage("--map-min needs a size")), // for tests and tuning
            s if s.starts_with('-') && s.len() > 1 => usage(&format!("unknown option {s}")),
            _ if a.cmd.is_empty() => a.cmd = x,
            _ => a.pos.push(x),
        }
    }
    // An option that the command does not use is an error: a silent "no effect" misleads.
    const SCAN: [&str; 8] = ["--keep", "--cache", "--no-cache", "--min-file", "--threads", "--background", "--exact", "--map-min"];
    let own: &[&str] = match a.cmd.as_str() {
        "top" => &["-n", "--by", "--files", "--max-age"],
        "tree" => &["-n", "--by", "--depth", "--min", "--max-age"],
        "explain" => &["--max-age"],
        "dupes" => &["-n", "--min", "--max-read", "--confirm", "--max-age"],
        "batch" => &["--max-age"],
        "diff" => &["-n", "--by", "--cache"],
        "volume" => &["--cache"],
        _ => &[],
    };
    let scans = matches!(a.cmd.as_str(), "scan" | "top" | "tree" | "explain" | "dupes" | "batch");
    for g in &a.given {
        let g = g.as_str();
        if matches!(g, "--json" | "--text" | "--format") || own.contains(&g) || (scans && SCAN.contains(&g)) { continue; }
        if !a.cmd.is_empty() { usage(&format!("option {g} does not apply to {}", a.cmd)); }
    }
    if a.keep && a.no_cache { usage("--keep and --no-cache do not go together"); }
    a
}

fn is_dir(p: &[u8]) -> bool { Path::new(std::ffi::OsStr::from_bytes(p)).is_dir() }
/// A full volume that is too large for a scan that the caller did not ask for.
fn is_big_volume(p: &[u8]) -> bool {
    sys::volume_info(p).is_none_or(|v| v.mount.as_bytes() == p && v.files > big_limit())
}
/// CHONKMAP_<NAME>, or the old name APFS_DU_<NAME> (the tool was apfs-du before 0.2).
fn env_opt(name: &str) -> Option<String> { std::env::var(format!("CHONKMAP_{name}")).or_else(|_| std::env::var(format!("APFS_DU_{name}"))).ok() }
fn big_limit() -> u64 { env_opt("BIG_VOLUME").and_then(|x| x.parse().ok()).unwrap_or(BIG_VOLUME) }

/// The entry limit of a scan that the caller did not ask for (a query with no kept scan).
/// A large directory (the home folder) takes minutes and loads the machine: the caller must
/// start that scan with `scan PATH --keep`. The limit is CHONKMAP_BIG_VOLUME (at least 1).
#[derive(Clone, Copy, PartialEq)]
enum Limit { None, Query }
fn show(p: &[u8]) -> std::borrow::Cow<'_, str> { String::from_utf8_lossy(p) }

/// Absolute path with symlinks resolved. "/" becomes the Data volume.
fn canon(p: &str) -> Vec<u8> {
    let pb = std::fs::canonicalize(p).unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p)));
    let b = pb.as_os_str().as_bytes();
    if b == b"/" { DATA.as_bytes().to_vec() } else { b.to_vec() }
}

/// Name of a kept scan. It is in the current directory, where the caller sees it as a new
/// file and can delete it. Only files with this name are read or deleted by the tool.
const KEPT: &str = "chonkmap-scan-";

/// The kept scans (and their ".prev" copies) in the current directory. Only a regular file
/// of this user that no other user can read or write counts: a file that a different user
/// put there (a shared directory) is never read or deleted.
fn kept_files() -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    // In a directory that other users can write to, a file with the name of a kept scan can
    // be the file of a different user: nothing there is read or deleted.
    if !own_dir(Path::new(".")) { return Vec::new(); }
    std::fs::read_dir(".").into_iter().flatten().flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(KEPT) && (n.ends_with(".cache") || n.ends_with(".prev"))))
        .map(|e| e.path())
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|md| md.file_type().is_file() && md.uid() == unsafe { libc::getuid() } && md.mode() & 0o077 == 0))
        .collect()
}

/// A directory of this user that no other user can write to.
fn own_dir(d: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(d).is_ok_and(|md| md.is_dir() && md.uid() == unsafe { libc::getuid() } && md.mode() & 0o022 == 0)
}

/// The path for a new kept scan. Refused in a directory of a different user, or one that
/// other users can write to: there, another user can put a file in its place.
fn default_cache(root: &[u8]) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|e| fail(&format!("cannot find the current directory: {e}")));
    if !own_dir(&cwd) { fail(&format!("--keep: {} is not a directory of this user alone (other users can write to it). Run in a directory of your own, or give --cache FILE", cwd.display())); }
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in root { h ^= b as u64; h = h.wrapping_mul(0x100000001b3); }
    cwd.join(format!("{KEPT}{h:016x}.cache"))
}

fn cache_ttl() -> u64 { env_opt("CACHE_TTL").and_then(|x| x.parse().ok()).unwrap_or(CACHE_TTL) }

/// Deletes the kept scans in the current directory that are older than `ttl` seconds
/// (0 = all). Returns the number of files and their bytes. A kept scan holds names of files:
/// it must not stay on the disk for longer than the caller asked.
fn delete_caches(ttl: u64) -> (u64, u64) {
    let (mut count, mut bytes) = (0, 0);
    for p in kept_files() {
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        let old = md.modified().ok().and_then(|m| m.elapsed().ok()).is_none_or(|d| d.as_secs() >= ttl);
        if md.is_file() && old && std::fs::remove_file(&p).is_ok() { count += 1; bytes += md.len(); }
    }
    (count, bytes)
}

/// Finds the cache that covers `path`.
/// `fresh`: a cache that is not older than this many seconds wins, and of those the one with
/// the widest root: it knows more partners of shared blocks, so more values are exact.
/// If no cache is fresh (or `fresh` is None): the most specific root, which is the quickest to
/// scan again; then the newest.
fn find_cache(path: Option<&[u8]>, fresh: Option<u64>) -> Result<PathBuf, String> {
    let mut best: Option<((bool, usize, u64), PathBuf)> = None;
    // A scan stops at mount points. A cache of another volume does not hold this path.
    let mount = path.and_then(sys::volume_info).map(|v| v.mount);
    for p in kept_files() {
        if p.extension().and_then(|x| x.to_str()) != Some("cache") { continue; }
        let Ok(m) = Mapped::open(&p, true) else { continue };
        let Ok(t) = m.tree() else { continue };
        let rank = match path {
            Some(q) if !t.covers(q) || mount.as_ref().is_some_and(|m| m.as_bytes() != t.mount) => continue,
            Some(_) => {
                let len = if t.root == DATA.as_bytes() { 0 } else { t.root.len() };
                let wide = fresh.is_some_and(|max| query::age(&t) <= max);
                (wide, if wide { usize::MAX - len } else { len }, t.hdr.scanned_at)
            }
            None => (false, 0, t.hdr.scanned_at),
        };
        if best.as_ref().map_or(true, |b| rank > b.0) { best = Some((rank, p)); }
    }
    best.map(|b| b.1).ok_or_else(|| match path {
        Some(q) => format!("no kept scan in the current directory covers {}. Run here: chonkmap scan {} --keep", String::from_utf8_lossy(q), String::from_utf8_lossy(q)),
        None => "no kept scan in the current directory. Give a PATH, or run here: chonkmap scan PATH --keep".to_string(),
    })
}

/// One finished scan with all the data for a `Tree` view.
struct Scanned { out: scan::ScanOut, hdr: tree::Header, root: Vec<u8>, vol: sys::VolInfo, snapshots: Option<i32>, threads: usize, elapsed: std::time::Duration }

impl Scanned {
    fn tree(&self) -> Tree<'_> {
        Tree { hdr: self.hdr, nodes: &self.out.nodes, unscanned: &self.out.unscanned, share: &self.out.share, names: &self.out.names, root: &self.root, mount: self.vol.mount.as_bytes() }
    }
}

fn run_scan(root: Vec<u8>, a: &Args, snapshots_known: Option<i32>, limit: Limit) -> Scanned {
    let vol = sys::volume_info(&root).unwrap_or_default();
    let mount = vol.mount.clone();
    let snap = if snapshots_known.is_none() { Some(std::thread::spawn(move || sys::snapshot_count(&mount))) } else { None };
    // Measured on an M1 Max, 1.3M entries: 1 thread 9.4 s, 2 threads 5.2 s, 4 threads 3.5 s,
    // 8 threads 4.0 s. Above 2 threads the kernel file-system locks start to contend, and
    // that load is also on all other programs. The default stays at 2.
    let threads = a.threads.unwrap_or_else(|| sys::perf_cores().min(2)).clamp(1, 32);
    let whole_volume = root == vol.mount.as_bytes();
    let t0 = std::time::Instant::now();
    let max_entries = if limit == Limit::Query { big_limit().max(1) } else { 0 };
    let out = scan::scan(&root, &scan::Options { threads, background: a.background, min_file: a.min_file, whole_volume, map_min: if a.exact { 0 } else { a.map_min }, max_entries })
        .unwrap_or_else(|st| fail(&format!("{} has more than {} entries (stopped after {}). A query does not make a scan this large (minutes, loads the machine). Run: chonkmap scan {} --keep  Then queries read the kept scan. Or set CHONKMAP_BIG_VOLUME to a larger limit", show(&root), max_entries, st.entries, show(&root))));
    let elapsed = t0.elapsed();
    let snapshots = match snap { Some(h) => h.join().ok().flatten(), None => snapshots_known.filter(|&s| s >= 0) };
    let st = &out.stats;
    let mut hdr = tree::new_header();
    hdr.node_count = out.nodes.len() as u32;
    hdr.names_len = out.names.len() as u64;
    hdr.unscanned_count = out.unscanned.len() as u32;
    hdr.share_words = out.share.len() as u32;
    hdr.root_len = root.len() as u32;
    hdr.mount_len = vol.mount.len() as u32;
    hdr.threads = threads as u32;
    hdr.scanned_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    hdr.elapsed_us = elapsed.as_micros() as u64;
    hdr.entries = st.entries;
    hdr.dirs = st.dirs;
    hdr.vol_size = vol.size;
    hdr.vol_free = vol.free;
    hdr.vol_used = vol.used;
    hdr.snapshots = snapshots.unwrap_or(-1);
    hdr.flags = if whole_volume { tree::HEADER_VOLUME_ROOT } else { 0 } | if a.exact { tree::HEADER_EXACT } else { 0 };
    hdr.min_file = a.min_file;
    hdr.skipped_other = st.skipped_other;
    hdr.skipped_dataless = st.skipped_dataless;
    Scanned { out, hdr, root, vol, snapshots, threads, elapsed }
}

/// Writes the cache. The cache before it stays as ".prev", for `diff`.
fn save(t: &Tree, path: &Path) -> u64 {
    if path.exists() { let _ = std::fs::rename(path, path.with_extension("prev")); }
    t.write(path).unwrap_or_else(|e| fail(&format!("cannot write cache {}: {e}", path.display())))
}

fn cmd_scan(a: &Args) -> i32 {
    // No default path: a scan of the full disk takes minutes and loads the machine.
    let [dir] = &a.pos[..] else { usage("scan needs one DIR. Example: chonkmap scan ~/Library. The full disk (minutes, loads the machine): chonkmap scan /") };
    let root = canon(dir);
    if !is_dir(&root) { fail(&format!("{} is not a directory. scan needs a directory. For one file: chonkmap explain FILE", show(&root))); }
    let s = run_scan(root, a, None, Limit::None);
    let (t, st) = (s.tree(), &s.out.stats);
    let mut cache_json = "null,\"cache_hint\":\"Not saved: no file was written. To save the scan (24 h) so that top, tree and explain answer at once: add --keep\"".to_string();
    if a.keep || a.cache.is_some() {
        let path = a.cache.clone().unwrap_or_else(|| default_cache(&s.root));
        let len = save(&t, &path);
        // A query does not scan a large full volume again: that scan is long and loads the machine.
        let fresh = match a.max_age { Some(max) if !is_big_volume(&s.root) => max.to_string(), _ => "null".into() };
        // A file that the caller names with --cache is not deleted by the tool.
        let expires = if a.cache.is_none() { cache_ttl().to_string() } else { "null".into() };
        cache_json = format!("{{\"path\":{},\"bytes\":{len},\"fresh_for_s\":{fresh},\"expires_in_s\":{expires},\"note\":\"This file holds names of your files and directories. Delete it when you are done: chonkmap clean (run in this directory). The tool deletes it after the expiry only when it runs in this directory again\"}}", esc(&path.to_string_lossy()));
    }
    let secs = s.elapsed.as_secs_f64().max(1e-9);
    let top: Vec<String> = t.children(0).take(10).map(|c| {
        let n = &t.nodes[c as usize];
        format!("{{\"path\":{},\"kind\":\"{}\",\"reclaimable\":{}}}", esc(&String::from_utf8_lossy(t.name(c))), query::kind(n), n.reclaim)
    }).collect();
    let partial = !s.out.unscanned.is_empty();
    emit(&format!("{{\"schema\":1,\"command\":\"scan\",\"root\":{{\"path\":{},{}}},\n\"full_volume\":{},\"partial\":{partial},\"unscanned\":{},\n\"skipped\":{{\"other_volumes\":{},\"dataless_dirs\":{}}},\n\"sharing\":{{\"full_clones\":{},\"part_clones\":{},\"hard_link_names\":{},\"extents_read\":{},\"part_clones_not_mapped\":{},\"files_not_readable\":{}}},\n\"scan\":{{\"entries\":{},\"dirs\":{},\"elapsed_ms\":{},\"threads\":{},\"entries_per_sec\":{},\"backoffs\":{}}},\n\"cache\":{cache_json},\n\"volume\":{},\n\"top\":[{}]}}",
        esc(&String::from_utf8_lossy(&s.root)), query::full_sizes(&t.nodes[0]), s.hdr.flags & tree::HEADER_VOLUME_ROOT != 0, query::unscanned_json(&t, 10),
        st.skipped_other, st.skipped_dataless, st.clone_files, st.changed_clone_files, st.hard_link_names, st.extents, st.small_not_mapped, st.unmapped_files,
        st.entries, st.dirs, s.elapsed.as_millis(), s.threads, (st.entries as f64 / secs) as u64, st.backoffs,
        query::volume_json(Some(&t), &s.vol, s.snapshots), top.join(",")));
    if partial { 3 } else { 0 }
}

fn run_query(a: &Args, t: &Tree, i: u32, path: Option<&[u8]>, source: &str) -> String {
    match a.cmd.as_str() {
        "top" => query::top(t, i, a.n.unwrap_or(10).max(1), a.by, a.files),
        "tree" => query::tree(t, i, a.depth, a.n.unwrap_or(10), a.min, a.by),
        _ => {
            // For a file, add a live read: it tells how many bytes become free at once.
            let live = match path { Some(p) if t.nodes[i as usize].flags & tree::F_FILE != 0 => query::live(p).ok(), _ => None };
            query::explain_node(t, i, live.as_ref(), source)
        }
    }
}

/// A scan for a query: a mapped cache file, or a scan made now and held in memory.
enum Loaded { Map(Mapped), Mem(Box<Scanned>) }

impl Loaded {
    fn tree(&self) -> Tree<'_> { match self { Loaded::Map(m) => m.tree().unwrap_or_else(|e| fail(&e)), Loaded::Mem(s) => s.tree() } }
}

/// The directory that holds all the paths.
fn common_dir(paths: &[Vec<u8>]) -> Vec<u8> {
    let mut c: Vec<&[u8]> = paths[0].split(|&b| b == b'/').collect();
    for p in &paths[1..] {
        let same = c.iter().zip(p.split(|&b| b == b'/')).take_while(|(a, b)| **a == *b).count();
        c.truncate(same);
    }
    let j = c.join(&b'/');
    if j.is_empty() { b"/".to_vec() } else { j }
}

/// Finds or makes the scan that answers for `path`. Returns the scan, a note for the result
/// ("scanned", "rescanned" or "stale"), and the source name.
/// With no kept scan for the path, the path is scanned now and the answer comes from memory.
/// No file is written, unless the caller gives --keep.
fn load(a: &Args, path: Option<&[u8]>) -> (Loaded, String, &'static str) {
    let found = match &a.cache {
        Some(c) => Ok(c.clone()),
        None if a.no_cache => Err(String::new()),
        None => find_cache(path, Some(a.max_age.unwrap_or(u64::MAX))),
    };
    let mut note = String::new();
    let cpath = match found {
        Ok(c) => c,
        Err(e) => {
            // No kept scan covers the path: scan it now. Not a large full volume: that scan is
            // long and loads the machine, so the caller must ask for it.
            let Some(p) = path else { fail(&e) };
            if !is_dir(p) { fail(&format!("{} is a file. Use explain for one file.", show(p))); }
            if is_big_volume(p) { fail(&format!("{} is a large full volume. A query does not start a scan of it (minutes, loads the machine). Run: chonkmap scan {} --keep", show(p), show(p))); }
            let s = run_scan(p.to_vec(), a, None, Limit::Query);
            let why = if a.no_cache { "--no-cache: no cache was read or written" } else if a.keep { "no kept scan covers this path. The scan is saved now in the current directory (--keep). It holds names of files: delete it when you are done with chonkmap clean" } else { "no kept scan covers this path. No file was written. For more questions with one scan: chonkmap batch DIR -- QUERY -- QUERY (see --help)" };
            if a.keep { save(&s.tree(), &default_cache(&s.root)); }
            let note = format!("\"scanned\":{{\"reason\":\"{why}\",\"scan_ms\":{}}},", s.elapsed.as_millis());
            return (Loaded::Mem(Box::new(s)), note, "live");
        }
    };
    let m = Mapped::open(&cpath, a.cache.is_none()).unwrap_or_else(|e| fail(&e));
    // The result names the kept scan that answered, so the caller knows that the file is there.
    if a.cache.is_none() { note = format!("\"kept_scan\":{},", esc(&cpath.file_name().unwrap_or_default().to_string_lossy())); }
    // The cache is too old: scan again, or tell the reader. A cache file that the caller
    // names is used as it is, unless the caller also gives --max-age.
    let old = { let t = m.tree().unwrap_or_else(|e| fail(&e)); (query::age(&t), t.root.to_vec(), t.hdr) };
    if let Some(max) = a.max_age.filter(|&max| old.0 > max && (a.cache.is_none() || a.max_age_set)) {
        if old.2.flags & tree::HEADER_VOLUME_ROOT != 0 && is_big_volume(&old.1) {
            // The hint names a path. A bare "scan" must never read as "scan the full disk".
            let dir = match path { Some(p) if p != &old.1[..] && is_dir(p) => show(p).into_owned(), _ => "DIR".into() };
            let hint = format!("This is a kept scan of a large full volume. A query does not start it again. For new values of one directory: chonkmap scan {dir}  For the full volume (minutes, loads the machine): chonkmap scan {} --keep", show(&old.1));
            note = format!("\"stale\":{{\"age_s\":{},\"max_age_s\":{max},\"hint\":{}}},", old.0, esc(&hint));
        } else if is_dir(&old.1) {
            let again = Args { min_file: old.2.min_file, exact: old.2.flags & tree::HEADER_EXACT != 0, ..a.clone() };
            let s = run_scan(old.1, &again, None, Limit::None);
            drop(m);
            // The file is written again only if the caller asks for it now.
            if a.keep { save(&s.tree(), &cpath); }
            let note = format!("\"rescanned\":{{\"old_age_s\":{},\"max_age_s\":{max},\"scan_ms\":{},\"saved\":{}}},", old.0, s.elapsed.as_millis(), a.keep);
            return (Loaded::Mem(Box::new(s)), note, "live");
        }
    }
    (Loaded::Map(m), note, "cache")
}

/// Sizes of a path that has no record in the scan: a small directory or a small file.
fn loose(a: &Args, p: &[u8], snapshots: i32) -> query::Part {
    let l = query::live(p).unwrap_or_else(|e| fail(&e));
    if l.is_dir {
        let s = run_scan(p.to_vec(), a, Some(snapshots), Limit::Query);
        let r = &s.out.nodes[0];
        query::Part::Loose { kind: "dir", reclaim: r.reclaim, max: r.reclaim + r.uncertain, alloc: r.alloc, logical: r.logical }
    } else {
        let (reclaim, max, _) = query::live_sizes(&l);
        query::Part::Loose { kind: "file", reclaim, max, alloc: l.alloc, logical: l.total }
    }
}

/// The paths of a query, with no path two times. `base`: the directory for relative paths
/// (None = the current directory).
fn query_paths(a: &Args, base: Option<&[u8]>) -> Vec<Vec<u8>> {
    let mut paths: Vec<Vec<u8>> = Vec::new();
    for s in &a.pos {
        let p = match base { Some(b) if !s.starts_with('/') => canon(&format!("{}/{s}", show(b))), _ => canon(s) };
        if !paths.contains(&p) { paths.push(p); }
    }
    if a.cmd == "explain" && paths.is_empty() { usage("explain needs a PATH"); }
    if a.cmd != "explain" && paths.len() > 1 { usage(&format!("{} takes one PATH", a.cmd)); }
    paths
}

fn cmd_query(a: &Args) -> i32 {
    let paths = query_paths(a, None);
    let many = paths.len() > 1;
    let path: Option<Vec<u8>> = if many { Some(common_dir(&paths)) } else { paths.first().cloned() };
    // One file needs no scan, if no cache has it.
    if let Some(p) = path.as_deref().filter(|p| a.cmd == "explain" && !many && !is_dir(p)) {
        if a.no_cache || (a.cache.is_none() && find_cache(Some(p), None).is_err()) {
            let l = query::live(p).unwrap_or_else(|e| fail(&e));
            emit(&query::explain_live(p, &l, -1, false).unwrap_or_else(|e| fail(&e)));
            return 0;
        }
    }
    let (loaded, note, source) = load(a, path.as_deref());
    let out = answer(a, &loaded.tree(), &paths, source);
    // The note goes after "schema", before the result.
    const HEAD: &str = "{\"schema\":1,";
    emit(&match out.strip_prefix(HEAD) { Some(rest) if !note.is_empty() => format!("{HEAD}{note}{rest}"), _ => out });
    0
}

/// The result of one top, tree or explain on a scan.
fn answer(a: &Args, t: &Tree, paths: &[Vec<u8>], source: &str) -> String {
    let path = paths.first().map(|p| &p[..]);
    if paths.len() > 1 {
        let found: Vec<Option<u32>> = paths.iter().map(|p| t.find(p)).collect();
        let parts: Vec<query::Part> = paths.iter().enumerate().map(|(k, p)| {
            // A path below another path of the set is counted in that path.
            let above = paths.iter().position(|q| q.len() < p.len() && p.starts_with(q) && p[q.len()] == b'/');
            match (above, found[k]) {
                (Some(q), _) => query::Part::Inside(q),
                (None, Some(i)) => query::Part::Node(i),
                (None, None) => loose(a, p, t.hdr.snapshots),
            }
        }).collect();
        query::explain_set(t, paths, &parts, source)
    } else {
        match (path.map_or(Some(0), |p| t.find(p)), path) {
            (Some(i), p) => run_query(a, t, i, p, source),
            // Not in the scan: a small directory (folded into its parent), a small file, or a new item.
            (None, Some(p)) => {
                let l = query::live(p).unwrap_or_else(|e| fail(&e));
                if l.is_dir {
                    // A directory this small is quick to read now. Sharing with files outside it is not known.
                    let s = run_scan(p.to_vec(), a, Some(t.hdr.snapshots), Limit::Query);
                    run_query(a, &s.tree(), 0, None, "live")
                } else if a.cmd == "explain" {
                    query::explain_live(p, &l, t.hdr.snapshots, true).unwrap_or_else(|e| fail(&e))
                } else {
                    fail(&format!("{} is a file. Use explain for one file.", show(p)))
                }
            }
            (None, None) => unreachable!(),
        }
    }
}

/// `batch DIR -- QUERY -- QUERY ...`: one scan of DIR answers all the queries. With no kept
/// scan, each single query makes its own scan; a batch makes one.
fn cmd_batch(argv: Vec<String>) -> i32 {
    let mut parts = argv.split(|x| x == "--");
    let a = parse_args(parts.next().unwrap_or_default().to_vec());
    let queries: Vec<Args> = parts.map(|q| parse_args(q.to_vec())).collect();
    const FORM: &str = "Form: chonkmap batch DIR -- top . -n 5 -- explain a b -- tree sub --depth 1";
    let [dir] = &a.pos[..] else { usage(&format!("batch needs one DIR. {FORM}")) };
    if queries.is_empty() { usage(&format!("batch needs one query or more after DIR, each after --. {FORM}")); }
    if let Some(q) = queries.iter().find(|q| !matches!(q.cmd.as_str(), "top" | "tree" | "explain")) { usage(&format!("batch takes top, tree and explain, not '{}'. {FORM}", q.cmd)); }
    let root = canon(dir);
    if !is_dir(&root) { fail(&format!("{} is not a directory", show(&root))); }
    let (loaded, note, source) = load(&a, Some(&root));
    let t = loaded.tree();
    let results: Vec<String> = queries.iter().map(|q| {
        // A relative path of a query is relative to DIR.
        let mut paths = query_paths(q, Some(&root));
        if paths.is_empty() { paths.push(root.clone()); }
        if let Some(p) = paths.iter().find(|p| !(p[..] == root[..] || (p.starts_with(&root) && p.get(root.len()) == Some(&b'/')))) { fail(&format!("{} is not below {}. All paths of a batch must be in its DIR", show(p), show(&root))); }
        answer(q, &t, &paths, source)
    }).collect();
    let scan_ms = if note.contains("scan_ms") { (t.hdr.elapsed_us / 1000).to_string() } else { "null".into() };
    emit(&format!("{{\"schema\":1,{note}\"command\":\"batch\",\"scan_root\":{},\"scan_age_s\":{},\"scan_ms\":{scan_ms},\"results\":[\n{}\n]}}", esc(&show(t.root)), query::age(&t), results.join(",\n")));
    0
}

/// Files with equal content. The only command that reads file contents.
fn cmd_dupes(a: &Args) -> i32 {
    let [dir] = &a.pos[..] else { usage("dupes needs one DIR. Example: chonkmap dupes ~/Downloads") };
    let path = canon(dir);
    if !is_dir(&path) { fail(&format!("{} is not a directory", show(&path))); }
    let min = if a.min_set { a.min } else { 10 << 20 };
    // Each file of the minimum size must have a record in the scan.
    let a = Args { min_file: a.min_file.min(min.max(1)), ..a.clone() };
    let (mut loaded, mut note, _) = load(&a, Some(&path));
    // The kept scan cannot answer: scan the directory now, in memory.
    let why = if loaded.tree().hdr.min_file > min.max(1) { "the kept scan has no records for files this small" } else if loaded.tree().find(&path).is_none() { "the kept scan does not have this directory" } else { "" };
    if !why.is_empty() {
        let s = run_scan(path.clone(), &a, None, Limit::Query);
        note = format!("\"scanned\":{{\"reason\":\"{why}\",\"scan_ms\":{}}},", s.elapsed.as_millis());
        loaded = Loaded::Mem(Box::new(s));
    }
    let t = loaded.tree();
    // A scan of `path` has it as its root.
    let out = dupes::dupes(&t, t.find(&path).unwrap_or(0), &dupes::Options { min, max_read: a.max_read, confirm: a.confirm, limit: a.n.unwrap_or(10).max(1) });
    const HEAD: &str = "{\"schema\":1,";
    emit(&match out.strip_prefix(HEAD) { Some(rest) if !note.is_empty() => format!("{HEAD}{note}{rest}"), _ => out });
    0
}

fn cmd_diff(a: &Args) -> i32 {
    let (old, new) = match a.pos.len() {
        2 => (PathBuf::from(&a.pos[0]), PathBuf::from(&a.pos[1])),
        0 | 1 => {
            let p = a.pos.first().map(|s| canon(s));
            let cur = match &a.cache { Some(c) => c.clone(), None => find_cache(p.as_deref(), None).unwrap_or_else(|e| fail(&e)) };
            let prev = cur.with_extension("prev");
            if !prev.exists() { fail("there is only one kept scan of this path. Run chonkmap scan PATH --keep again later, then diff."); }
            (prev, cur)
        }
        _ => usage("diff takes two cache files, or one PATH, or nothing"),
    };
    let (ma, mb) = (Mapped::open(&old, a.pos.len() != 2 && a.cache.is_none()).unwrap_or_else(|e| fail(&e)), Mapped::open(&new, a.pos.len() != 2 && a.cache.is_none()).unwrap_or_else(|e| fail(&e)));
    let (ta, tb) = (ma.tree().unwrap_or_else(|e| fail(&e)), mb.tree().unwrap_or_else(|e| fail(&e)));
    emit(&query::diff(&ta, &tb, 0, 0, a.n.unwrap_or(10).max(1), a.by));
    0
}

fn cmd_volume(a: &Args) -> i32 {
    let path = a.pos.first().map(|s| canon(s));
    let cache = match &a.cache { Some(c) => Some(c.clone()), None => find_cache(path.as_deref(), None).ok() };
    let m = cache.and_then(|c| Mapped::open(&c, a.cache.is_none()).ok());
    let t = m.as_ref().and_then(|m| m.tree().ok());
    let target = path.unwrap_or_else(|| t.as_ref().map(|t| t.root.to_vec()).unwrap_or_else(|| DATA.as_bytes().to_vec()));
    let vol = sys::volume_info(&target).unwrap_or_else(|| fail("cannot read volume data"));
    // No kept scan of the volume root: a small volume is quick to scan now, for the gap.
    let rooted = t.as_ref().is_some_and(|t| t.hdr.flags & tree::HEADER_VOLUME_ROOT != 0);
    if !rooted && a.cache.is_none() && !is_big_volume(vol.mount.as_bytes()) {
        let s = run_scan(vol.mount.clone().into_bytes(), a, None, Limit::Query);
        let body = query::volume_json(Some(&s.tree()), &s.vol, s.snapshots);
        emit(&format!("{{\"schema\":1,\"scanned\":{{\"reason\":\"no kept scan of the volume root. No file was written\",\"scan_ms\":{}}},\"command\":\"volume\",{}", s.elapsed.as_millis(), &body[1..]));
        return if s.out.unscanned.is_empty() { 0 } else { 3 };
    }
    let snaps = sys::snapshot_count(&vol.mount);
    let body = query::volume_json(t.as_ref(), &vol, snaps);
    emit(&format!("{{\"schema\":1,\"command\":\"volume\",{}", &body[1..]));
    0
}

fn main() {
    pick_format();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().is_some_and(|c| c == "batch") {
        delete_caches(cache_ttl());
        std::process::exit(cmd_batch(argv));
    }
    let a = parse_args(argv);
    // Kept scans that are too old are deleted by each run.
    delete_caches(cache_ttl());
    let code = match a.cmd.as_str() {
        "scan" => cmd_scan(&a),
        "top" | "tree" | "explain" => cmd_query(&a),
        "diff" => cmd_diff(&a),
        "dupes" => cmd_dupes(&a),
        "volume" => cmd_volume(&a),
        "clean" => { let (n, b) = delete_caches(0); emit(&format!("{{\"schema\":1,\"command\":\"clean\",\"deleted\":{n},\"bytes\":{b}}}")); 0 }
        "" => { print!("{HELP}"); 2 }
        c => usage(&format!("unknown command {c}")),
    };
    std::process::exit(code);
}
