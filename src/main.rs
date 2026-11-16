//! apfs-du: read-only APFS disk space analyzer for coding agents.
//! Copyright © 2026 Alex Sorokoletov. All rights reserved.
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

const HELP: &str = r#"apfs-du - what uses the real space on an APFS disk. Read-only.

SIZES (bytes), for each file or directory:
  reclaimable      Bytes that become free if you delete the item. Use this number.
  reclaimable_max  Upper limit. Shown when the value is a range (see NOTES).
  allocated        Blocks the item refers to. Same as `du`. Clones are counted each time.
  logical          Apparent size (what `ls -l` shows).
  shared_outside   Bytes also used by clones or hard links outside the item.
                   They stay in use after a delete.
  APFS rules applied: clones, hard links, sparse, compressed and dataless (cloud) files.

COMMANDS
  scan [PATH]      Walk PATH and save a cache (12 MB for a full disk). Default PATH is the whole
                   disk (/System/Volumes/Data; "/" means the same). Prints a summary.
  top [PATH]       The N largest items below PATH that do not overlap. Large directories
                   are split until no directory is larger than total/N.
                   kind "rest" (path "dir/*") = small files and shared blocks of dir.
  tree [PATH]      Nested view of PATH, largest first.
  explain PATH     All sizes for one path, with notes that tell why.
  diff [OLD NEW]   What changed between two cache files. With no arguments: the last
                   two scans of the same PATH.
  volume [PATH]    Container size, free space, snapshots, and the gap between the scan
                   and the bytes the volume uses (gap = snapshots, purgeable, metadata).

OUTPUT
  JSON when an agent or a pipe reads the output. Text when a person runs the tool in
  a terminal. To force one: --json, --text, --format json|text, or APFS_DU_FORMAT.
  JSON has exact bytes. Text has rounded sizes in decimal units (1 MB = 1,000,000).

OPTIONS
  -n N             Item limit (top: 10, tree: 10 for each directory, diff: 10).
  --by M           Sort by reclaimable (default), allocated, or logical.
  --files          top: list files only.
  --depth D        tree: levels below PATH (default 2).
  --min SIZE       tree: hide items smaller than SIZE (example: 100M).
  --cache FILE     Cache file to write or read. Default: ~/Library/Caches/apfs-du/.
                   APFS_DU_CACHE_DIR sets another directory.
  --no-cache       scan: write nothing to disk.
  --max-age AGE    top, tree, explain: scan again if the cache is older (default 60s).
  --min-file SIZE  scan: files smaller than this are summed, not listed (default 1M).
  --threads N      scan: worker threads (default 2; 4 is faster but loads the kernel).
  --background     scan: low priority, on the efficiency cores.
  --exact          scan: read the block addresses of all files that can share blocks
                   (default: only files of 128K and larger; smaller ones give a range).

NOTES
  top, tree and explain read the cache of the last scan. Each result has scan_age_s.
  If no scan covers PATH, they scan PATH first ("scanned" in the result). They do not
  start a scan of a full volume: run scan for that.
  If the cache is older than 60 seconds, they scan PATH again first ("rescanned" in
  the result). Change the limit with --max-age (30s, 5m, 0 = always, never).
  A scan of a full volume is not started again: the result has "stale" with the age.
  "partial": true means some paths were not read (see "unscanned"). Give the terminal
  Full Disk Access to read them.
  Exact values need a scan of the full volume (the default PATH). A scan of a
  directory cannot see partners of clones outside it, so it can give a range.
  Snapshots hold blocks of deleted files until the snapshot is deleted. `explain FILE`
  shows frees_now: the bytes that become free at once.
  This tool never deletes or changes files.

EXAMPLE
  apfs-du scan ~ && apfs-du top ~ -n 15 && apfs-du explain ~/Library/Caches

Exit codes: 0 success, 1 error, 2 usage error, 3 partial scan (results are valid, not complete).
"#;

#[derive(Clone)]
struct Args { cmd: String, pos: Vec<String>, n: Option<usize>, by: Metric, files: bool, depth: u32, min: u64, cache: Option<PathBuf>, no_cache: bool, min_file: u64, threads: Option<usize>, background: bool, exact: bool, map_min: u64, max_age: Option<u64>, max_age_set: bool }

/// True = text for a person. False = JSON.
static TEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Variables that coding agents set for the commands they run.
const AGENT_ENV: [&str; 8] = ["CLAUDECODE", "CODEX_SANDBOX", "CODEX_THREAD_ID", "OPENCODE", "AI_AGENT", "AGENT", "CURSOR_AGENT", "GEMINI_CLI"];

/// Order: an option, then APFS_DU_FORMAT, then JSON for an agent or a pipe, then text.
fn pick_format() {
    let args: Vec<String> = std::env::args().collect();
    let mut want: Option<String> = std::env::var("APFS_DU_FORMAT").ok();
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

fn usage(msg: &str) -> ! { emit(&format!("{{\"schema\":1,\"error\":{},\"hint\":\"run apfs-du --help\"}}", esc(msg))); std::process::exit(2) }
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

fn parse_args() -> Args {
    let mut a = Args { cmd: String::new(), pos: vec![], n: None, by: Metric::Reclaim, files: false, depth: 2, min: 0, cache: None, no_cache: false, min_file: 1 << 20, threads: None, background: false, exact: false, map_min: MAP_MIN, max_age: Some(MAX_AGE), max_age_set: false };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = |name: &str| it.next().unwrap_or_else(|| usage(&format!("{name} needs a value")));
        match x.as_str() {
            "-h" | "--help" | "help" => { print!("{HELP}"); std::process::exit(0) }
            "-V" | "--version" => { println!("apfs-du {}", env!("APFS_DU_VERSION")); std::process::exit(0) }
            "-n" => a.n = Some(val("-n").parse().unwrap_or_else(|_| usage("-n needs a number"))),
            "--by" => a.by = Metric::parse(&val("--by")).unwrap_or_else(|| usage("--by needs reclaimable, allocated or logical")),
            "--json" | "--text" => {}
            "--format" => { val("--format"); }
            "--files" => a.files = true,
            "--depth" => a.depth = val("--depth").parse().unwrap_or_else(|_| usage("--depth needs a number")),
            "--min" => a.min = parse_size(&val("--min")).unwrap_or_else(|| usage("--min needs a size, for example 100M")),
            "--cache" => a.cache = Some(PathBuf::from(val("--cache"))),
            "--no-cache" => a.no_cache = true,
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
    a
}

/// Absolute path with symlinks resolved. "/" becomes the Data volume.
fn canon(p: &str) -> Vec<u8> {
    let pb = std::fs::canonicalize(p).unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p)));
    let b = pb.as_os_str().as_bytes();
    if b == b"/" { DATA.as_bytes().to_vec() } else { b.to_vec() }
}

/// Home directory of the current user. There is no fallback to a shared directory.
fn home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) { return Some(PathBuf::from(h)); }
    let pw = unsafe { libc::getpwuid(libc::getuid()) };
    if pw.is_null() || unsafe { (*pw).pw_dir.is_null() } { return None; }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) }.to_bytes())))
}

fn cache_dir() -> PathBuf {
    // APFS_DU_CACHE_DIR: another directory for the caches. The same owner and mode checks apply.
    if let Some(d) = std::env::var_os("APFS_DU_CACHE_DIR").filter(|d| !d.is_empty()) { return PathBuf::from(d); }
    home().unwrap_or_else(|| fail("cannot find the home directory; give --cache FILE or --no-cache")).join("Library/Caches/apfs-du")
}

/// Makes the default cache directory (owner only) and checks that it is a real directory of this user.
/// The cache holds file paths, which are private data.
fn secure_cache_dir(d: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d);
    let md = std::fs::symlink_metadata(d).map_err(|e| format!("cannot make cache directory {}: {e}", d.display()))?;
    if !md.file_type().is_dir() || md.uid() != unsafe { libc::getuid() } {
        return Err(format!("cache directory {} is not a directory of this user; give --cache FILE or --no-cache", d.display()));
    }
    if md.mode() & 0o077 != 0 { let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)); }
    Ok(())
}

fn default_cache(root: &[u8]) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in root { h ^= b as u64; h = h.wrapping_mul(0x100000001b3); }
    cache_dir().join(format!("{h:016x}.cache"))
}

/// Finds the cache that covers `path` (the most specific root; then the newest).
fn find_cache(path: Option<&[u8]>) -> Result<PathBuf, String> {
    let mut best: Option<((usize, u64), PathBuf)> = None;
    // A scan stops at mount points. A cache of another volume does not hold this path.
    let mount = path.and_then(sys::volume_info).map(|v| v.mount);
    if let Ok(rd) = std::fs::read_dir(cache_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("cache") { continue; }
            let Ok(m) = Mapped::open(&p) else { continue };
            let Ok(t) = m.tree() else { continue };
            let rank = match path {
                Some(q) if !t.covers(q) || mount.as_ref().is_some_and(|m| m.as_bytes() != t.mount) => continue,
                Some(_) => (if t.root == DATA.as_bytes() { 0 } else { t.root.len() }, t.hdr.scanned_at),
                None => (0, t.hdr.scanned_at),
            };
            if best.as_ref().map_or(true, |b| rank > b.0) { best = Some((rank, p)); }
        }
    }
    best.map(|b| b.1).ok_or_else(|| match path {
        Some(q) => format!("no scan covers {}. Run: apfs-du scan {}", String::from_utf8_lossy(q), String::from_utf8_lossy(q)),
        None => "no scan found. Run: apfs-du scan PATH".to_string(),
    })
}

/// One finished scan with all the data for a `Tree` view.
struct Scanned { out: scan::ScanOut, hdr: tree::Header, root: Vec<u8>, vol: sys::VolInfo, snapshots: Option<i32>, threads: usize, elapsed: std::time::Duration }

impl Scanned {
    fn tree(&self) -> Tree<'_> {
        Tree { hdr: self.hdr, nodes: &self.out.nodes, unscanned: &self.out.unscanned, names: &self.out.names, root: &self.root, mount: self.vol.mount.as_bytes() }
    }
}

fn run_scan(root: Vec<u8>, a: &Args, snapshots_known: Option<i32>) -> Scanned {
    let vol = sys::volume_info(&root).unwrap_or_default();
    let mount = vol.mount.clone();
    let snap = if snapshots_known.is_none() { Some(std::thread::spawn(move || sys::snapshot_count(&mount))) } else { None };
    // Measured on an M1 Max, 1.3M entries: 1 thread 9.4 s, 2 threads 5.2 s, 4 threads 3.5 s,
    // 8 threads 4.0 s. Above 2 threads the kernel file-system locks start to contend, and
    // that load is also on all other programs. The default stays at 2.
    let threads = a.threads.unwrap_or_else(|| sys::perf_cores().min(2)).clamp(1, 32);
    let whole_volume = root == vol.mount.as_bytes();
    let t0 = std::time::Instant::now();
    let out = scan::scan(&root, &scan::Options { threads, background: a.background, min_file: a.min_file, whole_volume, map_min: if a.exact { 0 } else { a.map_min } });
    let elapsed = t0.elapsed();
    let snapshots = match snap { Some(h) => h.join().ok().flatten(), None => snapshots_known.filter(|&s| s >= 0) };
    let st = &out.stats;
    let mut hdr = tree::new_header();
    hdr.node_count = out.nodes.len() as u32;
    hdr.names_len = out.names.len() as u64;
    hdr.unscanned_count = out.unscanned.len() as u32;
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
    let root = canon(a.pos.first().map(|s| s.as_str()).unwrap_or(DATA));
    if !Path::new(std::ffi::OsStr::from_bytes(&root)).is_dir() { fail(&format!("{} is not a directory", String::from_utf8_lossy(&root))); }
    let s = run_scan(root, a, None);
    let (t, st) = (s.tree(), &s.out.stats);
    let mut cache_json = "null".to_string();
    if !a.no_cache {
        let path = a.cache.clone().unwrap_or_else(|| default_cache(&s.root));
        if a.cache.is_none() { secure_cache_dir(&cache_dir()).unwrap_or_else(|e| fail(&e)); }
        let len = save(&t, &path);
        // A query does not scan a full volume again: that scan is long and loads the machine.
        let fresh = match a.max_age { Some(max) if s.hdr.flags & tree::HEADER_VOLUME_ROOT == 0 => max.to_string(), _ => "null".into() };
        cache_json = format!("{{\"path\":{},\"bytes\":{len},\"fresh_for_s\":{fresh}}}", esc(&path.to_string_lossy()));
    }
    let secs = s.elapsed.as_secs_f64().max(1e-9);
    let top: Vec<String> = t.children(0).take(10).map(|c| {
        let n = &t.nodes[c as usize];
        format!("{{\"name\":{},\"kind\":\"{}\",\"reclaimable\":{}}}", esc(&String::from_utf8_lossy(t.name(c))), query::kind(n), n.reclaim)
    }).collect();
    let partial = !s.out.unscanned.is_empty();
    emit(&format!("{{\"schema\":1,\"command\":\"scan\",\"root\":{{\"path\":{},{}}},\n\"full_volume\":{},\"partial\":{partial},\"unscanned\":{},\n\"skipped\":{{\"other_volumes\":{},\"dataless_dirs\":{}}},\n\"sharing\":{{\"clone_files\":{},\"changed_clone_files\":{},\"hard_link_names\":{},\"extents_read\":{},\"small_files_not_mapped\":{},\"files_not_readable\":{}}},\n\"scan\":{{\"entries\":{},\"dirs\":{},\"elapsed_ms\":{},\"threads\":{},\"entries_per_sec\":{},\"backoffs\":{}}},\n\"cache\":{cache_json},\n\"volume\":{},\n\"top\":[{}]}}",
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

fn cmd_query(a: &Args) -> i32 {
    let path = a.pos.first().map(|s| canon(s));
    if a.cmd == "explain" && path.is_none() { usage("explain needs a PATH"); }
    let mut note = String::new();
    let cpath = match &a.cache {
        Some(c) => c.clone(),
        None => find_cache(path.as_deref()).unwrap_or_else(|e| match &path {
            // No scan covers the path: scan it now. Not a full volume: that scan is long and
            // loads the machine, so the caller must ask for it.
            Some(p) if Path::new(std::ffi::OsStr::from_bytes(p)).is_dir() && sys::volume_info(p).is_some_and(|v| v.mount.as_bytes() != &p[..]) => {
                let s = run_scan(p.clone(), a, None);
                let c = default_cache(&s.root);
                secure_cache_dir(&cache_dir()).unwrap_or_else(|e| fail(&e));
                save(&s.tree(), &c);
                note = format!("\"scanned\":{{\"reason\":\"no scan of this path was in the cache\",\"scan_ms\":{}}},", s.elapsed.as_millis());
                c
            }
            Some(p) if a.cmd == "explain" && !Path::new(std::ffi::OsStr::from_bytes(p)).is_dir() => {
                // One file needs no scan.
                let l = query::live(p).unwrap_or_else(|e| fail(&e));
                emit(&query::explain_live(p, &l, -1).unwrap_or_else(|e| fail(&e)));
                std::process::exit(0)
            }
            _ => fail(&e),
        }),
    };
    let mut m = Mapped::open(&cpath).unwrap_or_else(|e| fail(&e));
    // The cache is too old: scan again, or tell the reader. A cache file that the caller
    // names is used as it is, unless the caller also gives --max-age.
    let old = { let t = m.tree().unwrap_or_else(|e| fail(&e)); (query::age(&t), t.root.to_vec(), t.hdr) };
    if let Some(max) = a.max_age.filter(|&max| old.0 > max && (a.cache.is_none() || a.max_age_set)) {
        if old.2.flags & tree::HEADER_VOLUME_ROOT != 0 {
            note = format!("\"stale\":{{\"age_s\":{},\"max_age_s\":{max},\"hint\":\"This is a scan of a full volume. It is not started again automatically. Run: apfs-du scan\"}},", old.0);
        } else if Path::new(std::ffi::OsStr::from_bytes(&old.1)).is_dir() {
            let again = Args { min_file: old.2.min_file, exact: old.2.flags & tree::HEADER_EXACT != 0, ..a.clone() };
            let s = run_scan(old.1, &again, None);
            drop(m);
            save(&s.tree(), &cpath);
            m = Mapped::open(&cpath).unwrap_or_else(|e| fail(&e));
            note = format!("\"rescanned\":{{\"old_age_s\":{},\"max_age_s\":{max},\"scan_ms\":{}}},", old.0, s.elapsed.as_millis());
        }
    }
    let t = m.tree().unwrap_or_else(|e| fail(&e));
    let node = match &path { None => Some(0), Some(p) => t.find(p) };
    let out = match (node, path.as_deref()) {
        (Some(i), p) => run_query(a, &t, i, p, "cache"),
        // Not in the cache: a small directory (folded into its parent), a small file, or a new item.
        (None, Some(p)) => {
            let l = query::live(p).unwrap_or_else(|e| fail(&e));
            if l.is_dir {
                // A directory this small is quick to read now. Sharing with files outside it is not known.
                let s = run_scan(p.to_vec(), a, Some(t.hdr.snapshots));
                run_query(a, &s.tree(), 0, None, "live")
            } else if a.cmd == "explain" {
                query::explain_live(p, &l, t.hdr.snapshots).unwrap_or_else(|e| fail(&e))
            } else {
                fail(&format!("{} is a file. Use explain for one file.", String::from_utf8_lossy(p)))
            }
        }
        (None, None) => unreachable!(),
    };
    // The note goes after "schema", before the result.
    const HEAD: &str = "{\"schema\":1,";
    emit(&match out.strip_prefix(HEAD) { Some(rest) if !note.is_empty() => format!("{HEAD}{note}{rest}"), _ => out });
    0
}

fn cmd_diff(a: &Args) -> i32 {
    let (old, new) = match a.pos.len() {
        2 => (PathBuf::from(&a.pos[0]), PathBuf::from(&a.pos[1])),
        0 | 1 => {
            let p = a.pos.first().map(|s| canon(s));
            let cur = match &a.cache { Some(c) => c.clone(), None => find_cache(p.as_deref()).unwrap_or_else(|e| fail(&e)) };
            let prev = cur.with_extension("prev");
            if !prev.exists() { fail("there is only one scan of this path. Run scan again later, then diff."); }
            (prev, cur)
        }
        _ => usage("diff takes two cache files, or one PATH, or nothing"),
    };
    let (ma, mb) = (Mapped::open(&old).unwrap_or_else(|e| fail(&e)), Mapped::open(&new).unwrap_or_else(|e| fail(&e)));
    let (ta, tb) = (ma.tree().unwrap_or_else(|e| fail(&e)), mb.tree().unwrap_or_else(|e| fail(&e)));
    emit(&query::diff(&ta, &tb, 0, 0, a.n.unwrap_or(10).max(1), a.by));
    0
}

fn cmd_volume(a: &Args) -> i32 {
    let path = a.pos.first().map(|s| canon(s));
    let cache = match &a.cache { Some(c) => Some(c.clone()), None => find_cache(path.as_deref()).ok() };
    let m = cache.and_then(|c| Mapped::open(&c).ok());
    let t = m.as_ref().and_then(|m| m.tree().ok());
    let target = path.unwrap_or_else(|| t.as_ref().map(|t| t.root.to_vec()).unwrap_or_else(|| DATA.as_bytes().to_vec()));
    let vol = sys::volume_info(&target).unwrap_or_else(|| fail("cannot read volume data"));
    let snaps = sys::snapshot_count(&vol.mount);
    let body = query::volume_json(t.as_ref(), &vol, snaps);
    emit(&format!("{{\"schema\":1,\"command\":\"volume\",{}", &body[1..]));
    0
}

fn main() {
    pick_format();
    let a = parse_args();
    let code = match a.cmd.as_str() {
        "scan" => cmd_scan(&a),
        "top" | "tree" | "explain" => cmd_query(&a),
        "diff" => cmd_diff(&a),
        "volume" => cmd_volume(&a),
        "" => { print!("{HELP}"); 2 }
        c => usage(&format!("unknown command {c}")),
    };
    std::process::exit(code);
}
