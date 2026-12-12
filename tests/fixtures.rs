//! Fixture tests. They run the binary against the APFS disk image that
//! scripts/make-fixtures.sh builds. Expected numbers come from the fixture
//! definition and from `du`, not from the tool.
use serde_json::Value;
use std::process::Command;
use std::sync::OnceLock;

const MB: u64 = 1024 * 1024;
const BIN: &str = env!("CARGO_BIN_EXE_chonkmap");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/fx/root");
const CACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/fx-test.cache");

fn run(args: &[&str]) -> (i32, Value) {
    let out = Command::new(BIN).args(args).output().expect("run binary");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v = serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text} / {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap_or(-1), v)
}

fn run_env(args: &[&str], env: &[(&str, &str)]) -> (i32, Value) {
    let mut c = Command::new(BIN);
    c.args(args);
    // "CWD" is not a variable: it is the directory to run in. Kept scans go there.
    for &(k, v) in env { if k == "CWD" { c.current_dir(v); } else { c.env(k, v); } }
    let out = c.output().expect("run binary");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    (out.status.code().unwrap_or(-1), serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}")))
}

fn scan() -> &'static Value {
    static S: OnceLock<Value> = OnceLock::new();
    S.get_or_init(|| {
        let st = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/make-fixtures.sh")).status().unwrap();
        assert!(st.success(), "fixture build failed");
        let (code, v) = run(&["scan", ROOT, "--cache", CACHE]);
        assert_eq!(code, 0, "scan exit code");
        v
    })
}

fn explain(sub: &str) -> Value {
    scan();
    let p = if sub.is_empty() { ROOT.to_string() } else { format!("{ROOT}/{sub}") };
    let (code, v) = run(&["explain", &p, "--cache", CACHE]);
    assert_eq!(code, 0);
    v
}

fn n(v: &Value, k: &str) -> u64 { v[k].as_u64().unwrap_or_else(|| panic!("no number '{k}' in {v}")) }

fn du_bytes(sub: &str) -> u64 {
    let out = Command::new("du").args(["-sk", &format!("{ROOT}/{sub}")]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().parse::<u64>().unwrap() * 1024
}

#[test]
fn v1_clone_set_is_counted_one_time() {
    let v = explain("clones");
    assert_eq!(n(&v, "logical"), 704 * MB);
    assert_eq!(n(&v, "allocated"), 704 * MB);
    assert_eq!(n(&v, "reclaimable"), 64 * MB);
    assert_eq!(n(&v, "shared_outside"), 0);
    assert_eq!(v["exact"], true);
}

#[test]
fn v1_one_clone_frees_nothing() {
    let v = explain("clones/clone1.bin");
    assert_eq!(n(&v, "reclaimable"), 0);
    assert_eq!(n(&v, "shared_outside"), 64 * MB);
}

#[test]
fn clone_pair_in_two_directories() {
    let a = explain("xclone/dirA");
    assert_eq!(n(&a, "reclaimable"), 0);
    assert_eq!(n(&a, "shared_outside"), 8 * MB);
    let b = explain("xclone/dirB");
    assert_eq!(n(&b, "reclaimable"), 2 * MB);
    assert_eq!(n(&b, "shared_outside"), 8 * MB);
    let both = explain("xclone");
    assert_eq!(n(&both, "reclaimable"), 10 * MB);
    assert_eq!(n(&both, "shared_outside"), 0);
}

#[test]
fn changed_clone_gives_a_range() {
    // True value when both are deleted: 20 MB (12 shared + 4 + 4).
    let v = explain("clone-mod");
    assert_eq!(n(&v, "reclaimable"), 8 * MB);
    assert_eq!(v["exact"], false);
    let max = n(&v, "reclaimable_max");
    assert!(max >= 20 * MB && max <= 32 * MB, "max {max}");
}

#[test]
fn v3_hard_links() {
    let v = explain("hardlinks");
    assert_eq!(n(&v, "logical"), 8 * MB);
    assert_eq!(n(&v, "allocated"), 8 * MB);
    assert_eq!(n(&v, "reclaimable"), 8 * MB);
    let sub = explain("hardlinks/sub");
    assert_eq!(n(&sub, "allocated"), 8 * MB);
    assert_eq!(n(&sub, "reclaimable"), 0);
    assert_eq!(n(&sub, "shared_outside"), 8 * MB);
}

#[test]
fn v3_sparse() {
    let v = explain("sparse");
    assert_eq!(n(&v, "logical"), 1024 * MB);
    assert_eq!(n(&v, "allocated"), du_bytes("sparse"));
    assert_eq!(n(&v, "reclaimable"), du_bytes("sparse"));
    assert!(n(&v, "allocated") < 2 * MB);
}

#[test]
fn v3_compressed() {
    let v = explain("compressed");
    assert_eq!(n(&v, "logical"), 8388600);
    assert_eq!(n(&v, "allocated"), du_bytes("compressed"));
    assert_eq!(n(&v, "reclaimable"), du_bytes("compressed"));
    assert!(n(&v, "allocated") < MB);
}

#[test]
fn v4_allocated_agrees_with_du() {
    for d in ["clones", "clone-mod", "xclone", "hardlinks", "hardlinks/sub", "sparse", "compressed", "plain", "plain/a", "plain/small", ""] {
        assert_eq!(n(&explain(d), "allocated"), du_bytes(d), "dir '{d}'");
    }
}

#[test]
fn root_totals() {
    let v = explain("");
    let small = du_bytes("plain/small");
    let expect = (64 + 8 + 10 + 8 + 12 + 3 + 1) * MB + small + du_bytes("sparse") + du_bytes("compressed");
    assert_eq!(n(&v, "reclaimable"), expect);
    assert_eq!(n(&v, "shared_outside"), 0);
    assert_eq!(n(&v, "files"), 11 + 2 + 3 + 4 + 1 + 1 + 3 + 200 + 1);
}

#[test]
fn scan_summary_shape() {
    let v = scan();
    assert_eq!(v["schema"], 1);
    assert_eq!(v["partial"], false);
    assert_eq!(n(&v["unscanned"], "count"), 0);
    assert!(n(&v["root"], "reclaimable") > 100 * MB);
    assert!(v["scan"]["entries"].as_u64().unwrap() >= 226);
}

#[test]
fn top_is_sorted_and_does_not_overlap() {
    scan();
    let (code, v) = run(&["top", ROOT, "-n", "5", "--cache", CACHE]);
    assert_eq!(code, 0);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    let sizes: Vec<u64> = items.iter().map(|i| n(i, "reclaimable")).collect();
    assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
    let paths: Vec<&str> = items.iter().map(|i| i["path"].as_str().unwrap()).collect();
    for a in &paths { for b in &paths { assert!(a == b || !b.starts_with(&format!("{a}/")), "{a} contains {b}"); } }
    assert_eq!(paths[0], "clones");
}

#[test]
fn top_files_finds_the_largest_files() {
    scan();
    let (_, v) = run(&["top", ROOT, "-n", "3", "--files", "--by", "allocated", "--cache", CACHE]);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|i| n(i, "allocated") == 64 * MB && i["kind"] == "file"));
    assert!(items.iter().all(|i| i["kind"] != "rest"));
}

#[test]
fn tree_obeys_depth_and_limits() {
    scan();
    let (_, v) = run(&["tree", ROOT, "--depth", "1", "-n", "3", "--cache", CACHE]);
    let ch = v["children"].as_array().unwrap();
    assert_eq!(ch.len(), 3);
    assert!(ch.iter().all(|c| c.get("children").is_none()));
    assert!(n(&v["rest"], "not_shown") >= 3 && n(&v["rest"], "not_shown_bytes") > 0 && v.get("omitted").is_none() && v.get("other").is_none(), "{v}");
    let (_, v2) = run(&["tree", ROOT, "--depth", "2", "--cache", CACHE]);
    let plain = v2["children"].as_array().unwrap().iter().find(|c| c["name"] == "plain").unwrap();
    assert!(plain["children"].as_array().unwrap().iter().any(|c| c["name"] == "big.bin"));
}

#[test]
fn output_is_deterministic() {
    scan();
    let c2 = format!("{CACHE}.2");
    let (_, _) = run(&["scan", ROOT, "--cache", &c2]);
    let (_, mut a) = run(&["tree", ROOT, "--depth", "4", "--cache", CACHE]);
    let (_, mut b) = run(&["tree", ROOT, "--depth", "4", "--cache", &c2]);
    a.as_object_mut().unwrap().remove("scan_age_s"); // the age is the only field that can differ
    b.as_object_mut().unwrap().remove("scan_age_s");
    assert_eq!(a, b);
}

#[test]
fn unreadable_directory_is_reported_not_hidden() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/target/unreadable-test");
    let _ = Command::new("chmod").args(["-R", "700", dir]).status();
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(format!("{dir}/ok")).unwrap();
    std::fs::create_dir_all(format!("{dir}/locked")).unwrap();
    std::fs::write(format!("{dir}/ok/f"), b"x").unwrap();
    std::fs::write(format!("{dir}/locked/secret"), b"x").unwrap(); // an empty directory hides nothing
    Command::new("chmod").args(["000", &format!("{dir}/locked")]).status().unwrap();
    let (code, v) = run(&["scan", dir, "--no-cache"]);
    Command::new("chmod").args(["700", &format!("{dir}/locked")]).status().unwrap();
    assert_eq!(code, 3, "exit code 3 = partial scan");
    assert_eq!(v["partial"], true);
    assert_eq!(n(&v["unscanned"], "count"), 1);
    assert!(v["unscanned"]["paths"][0]["path"].as_str().unwrap().ends_with("locked"));
}

#[test]
fn diff_shows_growth() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/target/diff-test");
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(format!("{dir}/grow")).unwrap();
    std::fs::create_dir_all(format!("{dir}/same")).unwrap();
    std::fs::write(format!("{dir}/same/f"), vec![1u8; 100_000]).unwrap();
    let (c1, c2) = (format!("{dir}/../diff1.cache"), format!("{dir}/../diff2.cache"));
    run(&["scan", dir, "--cache", &c1]);
    std::fs::write(format!("{dir}/grow/new.bin"), vec![7u8; 3 * MB as usize]).unwrap();
    run(&["scan", dir, "--cache", &c2]);
    let (code, v) = run(&["diff", &c1, &c2, "-n", "5"]);
    assert_eq!(code, 0);
    assert_eq!(v["delta"]["reclaimable"].as_i64().unwrap(), 3 * MB as i64);
    let first = &v["items"][0];
    assert!(first["path"].as_str().unwrap().starts_with("grow"));
    assert_eq!(first["delta"].as_i64().unwrap(), 3 * MB as i64);
}

#[test]
fn help_is_present_and_small() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    for w in ["scan", "top", "tree", "explain", "diff", "volume", "reclaimable", "Exit codes"] {
        assert!(text.contains(w), "help has no '{w}'");
    }
    assert!(text.len() < 8000, "help must stay small for agents: {}", text.len());
}

#[test]
fn cache_is_private_and_never_in_a_shared_directory() {
    use std::os::unix::fs::PermissionsExt;
    scan();
    assert_eq!(std::fs::metadata(CACHE).unwrap().permissions().mode() & 0o777, 0o600);
    // A kept scan: in the current directory, owner only.
    let cwd = concat!(env!("CARGO_MANIFEST_DIR"), "/target/keep-mode");
    let _ = std::fs::remove_dir_all(cwd);
    std::fs::create_dir_all(cwd).unwrap();
    let (code, v) = run_env(&["scan", concat!(env!("CARGO_MANIFEST_DIR"), "/src"), "--keep"], &[("CWD", cwd)]);
    assert_eq!(code, 0, "{v}");
    let f = std::fs::read_dir(cwd).unwrap().next().unwrap().unwrap().path();
    assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
    // No file goes to the home directory.
    assert!(!v["cache"]["path"].as_str().unwrap().contains("Library/Caches"), "{v}");
}

// ---- Scan of a full volume: all owners of each block are known, so all values are exact. ----

const VOL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/fx");
const VCACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/fx-vol.cache");

fn vol_scan() -> &'static Value {
    static S: OnceLock<Value> = OnceLock::new();
    S.get_or_init(|| { scan(); let (code, v) = run(&["scan", VOL, "--cache", VCACHE]); assert_eq!(code, 0); v })
}

fn vexplain(sub: &str) -> Value {
    vol_scan();
    run(&["explain", &format!("{VOL}/root/{sub}"), "--cache", VCACHE]).1
}

#[test]
fn full_volume_changed_clone_is_exact() {
    // a.bin and b.bin share 12 MB; each has 4 MB of its own. Both deleted: 20 MB.
    let v = vexplain("clone-mod");
    assert_eq!(n(&v, "reclaimable"), 20 * MB);
    assert_eq!(v["exact"], true);
    let a = vexplain("clone-mod/a.bin");
    assert_eq!(n(&a, "reclaimable"), 4 * MB);
    assert_eq!(n(&a, "shared_outside"), 12 * MB);
}

#[test]
fn full_volume_other_cases_do_not_change() {
    assert_eq!(n(&vexplain("clones"), "reclaimable"), 64 * MB);
    assert_eq!(n(&vexplain("clones/clone3.bin"), "reclaimable"), 0);
    assert_eq!(n(&vexplain("xclone/dirA"), "reclaimable"), 0);
    assert_eq!(n(&vexplain("xclone"), "reclaimable"), 10 * MB);
    assert_eq!(n(&vexplain("hardlinks"), "reclaimable"), 8 * MB);
    assert_eq!(n(&vexplain("hardlinks/sub"), "reclaimable"), 0);
    assert_eq!(n(&vexplain("sparse"), "reclaimable"), du_bytes("sparse"));
}

#[test]
fn v5_scan_explains_the_bytes_the_volume_uses() {
    let v = vol_scan();
    assert_eq!(v["full_volume"], true);
    assert_eq!(v["root"]["exact"], true);
    let rec = &v["volume"]["reconcile"];
    let pct = rec["gap_pct"].as_f64().unwrap();
    assert!(pct.abs() < 2.0, "gap {pct}% : {rec}");
    assert_eq!(n(rec, "scanned_min"), n(rec, "scanned_max"));
}

#[test]
fn small_directory_is_folded_into_its_parent_but_still_answerable() {
    scan();
    // "plain/small" has 200 files of some bytes each: below the 1M limit, so it has no node
    // in the cache.
    let (_, v) = run(&["tree", &format!("{ROOT}/plain"), "--depth", "1", "-n", "50", "--cache", CACHE]);
    let ch = v["children"].as_array().unwrap();
    assert!(ch.iter().all(|c| c["name"] != "small"));
    // Its bytes are not lost: they are in the total of the parent.
    let listed: u64 = ch.iter().map(|c| n(c, "reclaimable")).sum();
    assert_eq!(n(&v["rest"], "bytes"), n(&v, "reclaimable") - listed);
    assert!(n(&v["rest"], "small_files") >= du_bytes("plain/small"), "{v}");
    // A question about it gets a live answer.
    let e = explain("plain/small");
    assert_eq!(e["source"], "live");
    assert_eq!(n(&e, "allocated"), du_bytes("plain/small"));
    // A directory that is small on the disk, with a file that is large for a reader (8 MB of
    // text, compressed): the file has a record, so the directory is not folded.
    let (_, v) = run(&["tree", ROOT, "--depth", "2", "-n", "50", "--by", "logical", "--cache", CACHE]);
    let c = v["children"].as_array().unwrap().iter().find(|c| c["name"] == "compressed").unwrap_or_else(|| panic!("{v}"));
    assert!(c["children"][0]["name"] == "text.txt" && n(&c["children"][0], "logical") > 8_000_000, "{v}");
    let (code, t) = run(&["top", &format!("{ROOT}/plain/small"), "-n", "3", "--cache", CACHE]);
    assert_eq!(code, 0);
    assert_eq!(n(&t, "total"), du_bytes("plain/small"));
}

#[test]
fn version_has_commit_count_build_number_and_commit_hash() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_chonkmap")).arg("--version").output().unwrap();
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // Example: "chonkmap 0.2.14 (build 3, bd9be83)" or "... bd9be83-dirty)".
    let rest = v.strip_prefix("chonkmap 0.2.").unwrap_or_else(|| panic!("bad version: {v}"));
    let (count, info) = rest.split_once(" (build ").unwrap_or_else(|| panic!("bad version: {v}"));
    let (build, hash) = info.strip_suffix(')').and_then(|i| i.split_once(", ")).unwrap_or_else(|| panic!("bad version: {v}"));
    assert!(count.parse::<u64>().is_ok() && build.parse::<u64>().is_ok(), "bad numbers: {v}");
    assert!(hash.len() >= 5, "no commit hash: {v}");
}

const AGENT_ENV: [&str; 8] = ["CLAUDECODE", "CODEX_SANDBOX", "CODEX_THREAD_ID", "OPENCODE", "AI_AGENT", "AGENT", "CURSOR_AGENT", "GEMINI_CLI"];

/// Runs the tool with a terminal as its output (`script` gives a pseudo-terminal), as a person does.
fn in_terminal(args: &[&str], agent: Option<&str>) -> String {
    scan();
    let mut c = std::process::Command::new("/usr/bin/script");
    c.args(["-q", "/dev/null", env!("CARGO_BIN_EXE_chonkmap")]).args(args).args(["--cache", CACHE]);
    for v in AGENT_ENV { c.env_remove(v); }
    c.env_remove("CHONKMAP_FORMAT");
    if let Some(a) = agent { c.env(a, "1"); }
    c.stdin(std::process::Stdio::null());
    String::from_utf8_lossy(&c.output().unwrap().stdout).to_string()
}

#[test]
fn a_person_in_a_terminal_gets_text() {
    let t = in_terminal(&["top", ROOT, "-n", "6"], None);
    assert!(t.contains("RECLAIMABLE") && t.contains("67.1 MB") && t.contains("clones/"), "not text: {t}");
    assert!(!t.contains("\"schema\""), "JSON in text output: {t}");
}

#[test]
fn an_agent_in_a_terminal_gets_json() {
    for var in ["CLAUDECODE", "CODEX_SANDBOX", "OPENCODE", "AI_AGENT"] {
        let t = in_terminal(&["top", ROOT, "-n", "6"], Some(var));
        // `script` writes control characters before the output.
        let t = &t[t.find('{').unwrap_or(0)..];
        let v: Value = serde_json::from_str(t.trim()).unwrap_or_else(|e| panic!("{var}: not JSON ({e}): {t}"));
        assert_eq!(v["command"], "top");
    }
}

#[test]
fn format_options_win_over_detection() {
    let (_, v) = run(&["top", ROOT, "--cache", CACHE, "--json"]);
    assert_eq!(v["command"], "top");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_chonkmap")).args(["explain", &format!("{ROOT}/clones"), "--cache", CACHE, "--format", "text"]).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("Reclaimable     67.1 MB"), "not text: {t}");
    assert!(in_terminal(&["top", ROOT, "--json"], None).contains("\"schema\""));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_chonkmap")).args(["top", ROOT, "--format", "xml"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn an_old_cache_is_scanned_again() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/target/agefx");
    let cache = concat!(env!("CARGO_MANIFEST_DIR"), "/target/agefx.cache");
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(format!("{dir}/first.bin"), vec![7u8; 2 << 20]).unwrap();
    let (_, v) = run(&["scan", dir, "--cache", cache]);
    assert_eq!(v["cache"]["fresh_for_s"], 60);
    std::fs::write(format!("{dir}/second.bin"), vec![7u8; 3 << 20]).unwrap();
    std::fs::remove_file(format!("{dir}/first.bin")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let names = |v: &Value| v["items"].as_array().unwrap().iter().map(|i| i["path"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    // A cache file that the caller names, no limit given: used as it is.
    let (_, v) = run(&["top", dir, "--cache", cache]);
    assert!(v["rescanned"].is_null() && names(&v) == ["first.bin"], "{v}");
    // The limit is not reached.
    let (_, v) = run(&["top", dir, "--cache", cache, "--max-age", "5m"]);
    assert!(v["rescanned"].is_null() && names(&v) == ["first.bin"], "{v}");
    let (_, v) = run(&["top", dir, "--cache", cache, "--max-age", "never"]);
    assert!(v["rescanned"].is_null(), "{v}");
    // The cache is older than the limit: the deleted file is gone, the new file is there.
    let (_, v) = run(&["top", dir, "--cache", cache, "--max-age", "0"]);
    assert!(v["rescanned"]["old_age_s"].as_u64().unwrap() >= 1 && names(&v) == ["second.bin"], "{v}");
    // No --keep: the file was not written. With --keep the new scan is saved.
    let (_, v) = run(&["top", dir, "--cache", cache]);
    assert_eq!(names(&v), ["first.bin"]);
    run(&["top", dir, "--cache", cache, "--max-age", "0", "--keep"]);
    // The new scan is in the cache now.
    let (_, v) = run(&["top", dir, "--cache", cache]);
    assert_eq!(names(&v), ["second.bin"]);
    let (code, _) = run(&["top", dir, "--cache", cache, "--max-age", "soon"]);
    assert_eq!(code, 2);
}

#[test]
fn an_old_scan_of_a_full_volume_gives_a_warning_and_no_new_scan() {
    vol_scan();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let run = |args: &[&str]| run_env(args, &[("CHONKMAP_BIG_VOLUME", "0")]);
    let (_, v) = run(&["top", VOL, "--cache", VCACHE, "--max-age", "0"]);
    assert!(v["rescanned"].is_null() && v["stale"]["age_s"].as_u64().unwrap() >= 1, "{v}");
    assert_eq!(v["command"], "top");
    // The hint names the path of each scan. A bare "chonkmap scan" reads as "scan the full disk".
    let hint = v["stale"]["hint"].as_str().unwrap();
    assert!(hint.contains(&format!("chonkmap scan {VOL}")) && !hint.trim_end().ends_with("scan"), "{hint}");
    let (_, v) = run(&["top", ROOT, "--cache", VCACHE, "--max-age", "0"]);
    assert!(v["stale"]["hint"].as_str().unwrap().contains(&format!("chonkmap scan {ROOT} ")), "{v}");
}

#[test]
fn a_query_with_no_scan_scans_the_path_first() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/target/noscanfx");
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/noscan-caches");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    std::fs::create_dir_all(format!("{dir}/sub")).unwrap();
    std::fs::write(format!("{dir}/sub/big.bin"), vec![7u8; 2 << 20]).unwrap();
    let q = |args: &[&str]| -> (i32, Value) {
        let out = Command::new(BIN).args(args).current_dir(caches).output().unwrap();
        (out.status.code().unwrap(), serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout))))
    };
    // No scan before this: the query makes one, says so, and gives the answer.
    let (code, v) = q(&["tree", dir]);
    assert_eq!(code, 0);
    assert!(v["scanned"]["scan_ms"].is_u64() && v["command"] == "tree" && n(&v, "allocated") >= 2 << 20, "{v}");
    // Nothing was written, so the next query scans again. With --keep it saves the scan,
    // and the query after that uses the cache.
    assert_eq!(std::fs::read_dir(caches).unwrap().count(), 0, "a file was written with no --keep");
    let (_, v) = q(&["top", dir, "--keep"]);
    assert!(v["scanned"].is_object(), "{v}");
    let (_, v) = q(&["top", dir]);
    assert!(v["scanned"].is_null() && v["rescanned"].is_null() && v["command"] == "top", "{v}");
    // One file needs no scan.
    run_env(&["clean"], &[("CWD", caches)]);
    let (code, v) = q(&["explain", &format!("{dir}/sub/big.bin")]);
    assert!(code == 0 && n(&v, "allocated") >= 2 << 20, "{v}");
    // A large full volume is never scanned by a query. (The limit 0 makes each volume large.)
    let (code, v) = run_env(&["top", VOL], &[("CWD", caches), ("CHONKMAP_BIG_VOLUME", "0")]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("chonkmap scan"), "{v}");
    assert_eq!(std::fs::read_dir(caches).unwrap().count(), 0);
    // A small full volume (a disk image, a USB stick) is quick: the query scans it.
    let (code, v) = q(&["top", VOL]);
    assert!(code == 0 && v["scanned"].is_object() && v["scan_root"] == VOL, "{v}");
}

#[test]
fn a_cache_of_another_volume_does_not_answer_for_a_volume_mounted_below_it() {
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/xvol-caches");
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    let q = |args: &[&str]| -> Value {
        let out = Command::new(BIN).args(args).current_dir(caches).output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
    };
    // The parent directory of the mount point is on the main disk. Its scan stops at the mount.
    let parent = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/..");
    q(&["scan", &format!("{}/target", std::fs::canonicalize(parent).unwrap().display()), "--threads", "1", "--keep"]);
    let v = q(&["top", ROOT]);
    assert!(v["scanned"].is_object(), "answered from the cache of the other volume: {v}");
    assert!(n(&v, "total") > 100 << 20, "{v}");
}

fn strs(v: &Value) -> String { v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" | ")).unwrap_or_default() }

#[test]
fn scan_needs_a_directory_and_never_defaults_to_the_full_disk() {
    let (code, v) = run(&["scan"]);
    assert!(code == 2 && v["error"].as_str().unwrap().contains("DIR"), "{v}");
    scan();
    let (code, v) = run(&["scan", &format!("{ROOT}/plain/big.bin"), "--no-cache"]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("chonkmap explain"), "{v}");
}

#[test]
fn an_option_that_the_command_does_not_use_is_an_error() {
    scan();
    for args in [vec!["explain", ROOT, "--files"], vec!["top", ROOT, "--depth", "2"], vec!["tree", ROOT, "--files"], vec!["volume", "--no-cache"], vec!["scan", ROOT, "-n", "3"]] {
        let (code, v) = run(&[&args[..], &["--cache", CACHE]].concat());
        assert!(code == 2 && v["error"].as_str().unwrap().contains("does not apply"), "{args:?}: {v}");
    }
}

#[test]
fn explain_gives_notes_where_the_numbers_surprise() {
    let v = explain("sparse/s.bin");
    assert!(strs(&v["notes"]).contains("Sparse file"), "{v}");
    assert!(v["live"].get("ext_flags").is_none(), "{v}");
    // Two directories, each 0 or small alone; the parent holds the shared 8 MB.
    let v = explain("xclone");
    assert!(strs(&v["notes"]).contains("share with each other"), "{v}");
    let v = explain("hardlinks/sub/h4.bin");
    assert!(strs(&v["notes"]).contains("4 hard links"), "{v}");
    assert_eq!(v["scan_root"], ROOT);
}

#[test]
fn explain_lists_the_partners_that_share_the_blocks() {
    let v = explain("xclone/dirA");
    let p = v["shared_with"].as_array().unwrap_or_else(|| panic!("no shared_with: {v}"));
    assert_eq!(p.len(), 1, "{v}");
    assert_eq!(p[0]["path"], format!("{ROOT}/xclone/dirB/x.bin"));
    assert_eq!(n(&p[0], "bytes"), 8 * MB);
    // One clone of eleven: ten partners, each with the 64 MB.
    let v = explain("clones/clone1.bin");
    let p = v["shared_with"].as_array().unwrap();
    assert_eq!(p.len(), 10, "{v}");
    assert!(p.iter().all(|x| n(x, "bytes") == 64 * MB) && p.iter().any(|x| x["path"] == format!("{ROOT}/clones/base.bin")), "{v}");
    // A hard link in another directory.
    let v = explain("hardlinks/sub");
    let p: Vec<&str> = v["shared_with"].as_array().unwrap().iter().map(|x| x["path"].as_str().unwrap()).collect();
    assert_eq!(p.len(), 3, "{v}");
    assert!(p.iter().all(|x| x.starts_with(&format!("{ROOT}/hardlinks/h"))), "{v}");
    // Nothing shared: no list.
    assert!(explain("plain").get("shared_with").is_none());
    assert!(explain("clones").get("shared_with").is_none());
    // Changed clones share a part of their blocks.
    let v = vexplain("clone-mod/a.bin");
    let p = v["shared_with"].as_array().unwrap();
    assert!(p.len() == 1 && p[0]["path"] == format!("{VOL}/root/clone-mod/b.bin") && n(&p[0], "bytes") == 12 * MB, "{v}");
}

fn together(subs: &[&str], cache: &str, root: &str) -> Value {
    let paths: Vec<String> = subs.iter().map(|s| format!("{root}/{s}")).collect();
    let mut args: Vec<&str> = vec!["explain"];
    args.extend(paths.iter().map(|s| s.as_str()));
    args.extend(["--cache", cache]);
    let (code, v) = run(&args);
    assert_eq!(code, 0, "{v}");
    v
}

#[test]
fn explain_of_a_set_gives_the_bytes_that_the_set_frees_together() {
    scan();
    // Each one alone: 0 and 2 MB. Together: the shared 8 MB also.
    let v = together(&["xclone/dirA", "xclone/dirB"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 10 * MB, "{v}");
    assert_eq!(n(&v, "sum_of_items_alone"), 2 * MB);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    assert!(v.get("shared_with").is_none(), "{v}");
    // Two clones of eleven: nothing, and the other nine are listed.
    let v = together(&["clones/base.bin", "clones/clone1.bin"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 0, "{v}");
    assert_eq!(v["shared_with"].as_array().unwrap().len(), 9, "{v}");
    // All eleven.
    let all: Vec<String> = std::iter::once("clones/base.bin".to_string()).chain((1..=10).map(|i| format!("clones/clone{i}.bin"))).collect();
    let v = together(&all.iter().map(|s| s.as_str()).collect::<Vec<_>>(), CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 64 * MB, "{v}");
    // Hard links: three names of four free nothing; all four free the file.
    let v = together(&["hardlinks/h.bin", "hardlinks/h2.bin", "hardlinks/h3.bin"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 0, "{v}");
    let v = together(&["hardlinks/h.bin", "hardlinks/h2.bin", "hardlinks/h3.bin", "hardlinks/sub"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 8 * MB, "{v}");
    // A path below another path of the set is not counted two times.
    let v = together(&["xclone", "xclone/dirA", "plain/big.bin"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 22 * MB, "{v}");
    assert_eq!(v["items"][1]["counted_in"], format!("{ROOT}/xclone"));
    // A small item with no record in the scan is counted with its own value.
    let v = together(&["plain/big.bin", "plain/small/f1.txt", "compressed"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "reclaimable"), 12 * MB + 4096 + du_bytes("compressed"), "{v}");
    assert_eq!(v["items"][1]["in_scan"], false);
    // Full volume: changed clones. 4 + 4 alone, 12 more together.
    vol_scan();
    let v = together(&["root/clone-mod/a.bin", "root/clone-mod/b.bin"], VCACHE, VOL);
    assert_eq!(n(&v["together"], "reclaimable"), 20 * MB, "{v}");
    assert_eq!(v["together"]["exact"], true);
    // Text output.
    let out = Command::new(BIN).args(["explain", &format!("{ROOT}/xclone/dirA"), &format!("{ROOT}/xclone/dirB"), "--cache", CACHE, "--text"]).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("Deleted together, these items free 10.5 MB"), "{t}");
}

#[test]
fn top_tells_why_the_rows_do_not_add_up() {
    scan();
    let (_, v) = run(&["top", &format!("{ROOT}/clones"), "--files", "--cache", CACHE]);
    // No file frees bytes alone. One row of kind rest holds the 64 MB, so the rows add up.
    let it = v["items"].as_array().unwrap();
    assert!(it.len() == 1 && it[0]["kind"] == "rest" && it[0]["path"] == "*" && n(&it[0], "reclaimable") == 64 * MB && n(&it[0], "shared_between_children") == 64 * MB, "{v}");
    assert!(strs(&v["notes"]).contains("--by allocated"), "{v}");
    let (_, v) = run(&["top", &format!("{ROOT}/hardlinks"), "--by", "allocated", "--cache", CACHE]);
    assert!(n(&v, "shown") > n(&v, "total") && strs(&v["notes"]).contains("hard-linked"), "{v}");
    let (_, v) = run(&["top", &format!("{ROOT}/xclone"), "--cache", CACHE]);
    assert!(strs(&v["notes"]).contains("kind rest"), "{v}");
    let (_, v) = run(&["top", &format!("{ROOT}/plain"), "--cache", CACHE]);
    assert!(v.get("notes").is_none(), "{v}");
}

#[test]
fn no_cache_on_a_query_scans_now_and_writes_nothing() {
    scan();
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/nocache-caches");
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    let q = |args: &[&str]| -> (i32, Value) {
        let out = Command::new(BIN).args(args).current_dir(caches).output().unwrap();
        (out.status.code().unwrap(), serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout))))
    };
    let (code, v) = q(&["top", ROOT, "--no-cache", "-n", "3"]);
    assert!(code == 0 && v["scanned"]["reason"].as_str().unwrap().contains("--no-cache") && v["items"][0]["path"] == "clones", "{v}");
    let (code, v) = q(&["explain", &format!("{ROOT}/xclone/dirA"), &format!("{ROOT}/xclone/dirB"), "--no-cache"]);
    assert!(code == 0 && n(&v["together"], "reclaimable") == 10 * MB && v["source"] == "live", "{v}");
    let (code, v) = q(&["explain", &format!("{ROOT}/plain/big.bin"), "--no-cache"]);
    assert!(code == 0 && n(&v, "reclaimable") == 12 * MB, "{v}");
    let (code, _) = run_env(&["tree", VOL, "--no-cache"], &[("CWD", caches), ("CHONKMAP_BIG_VOLUME", "0")]);
    assert_eq!(code, 1);
    let (code, v) = q(&["tree", VOL, "--no-cache"]);
    assert!(code == 0 && v["scan_root"] == VOL, "{v}");
    assert_eq!(std::fs::read_dir(caches).unwrap().count(), 0, "a file was written");
}

#[test]
fn a_cache_of_an_older_version_is_not_used() {
    // A version 1 cache has no share groups: a set query on it gave 0 and called it exact.
    scan();
    let old = concat!(env!("CARGO_MANIFEST_DIR"), "/target/old-version.cache");
    let mut b = std::fs::read(CACHE).unwrap();
    b[8] = 1; // the version field follows the 8 bytes of the magic
    std::fs::write(old, b).unwrap();
    let (code, v) = run(&["explain", &format!("{ROOT}/xclone/dirA"), &format!("{ROOT}/xclone/dirB"), "--cache", old]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("run scan again"), "{v}");
}

#[test]
fn a_fresh_scan_of_more_of_the_disk_wins_over_a_scan_of_a_part() {
    // Agents scanned a subdirectory after the volume. The small scan then hid the partners
    // outside it, and the values became ranges.
    vol_scan();
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/wide-caches");
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    let q = |args: &[&str]| run_env(args, &[("CWD", caches)]).1;
    let sub = format!("{VOL}/root/hardlinks/sub");
    q(&["scan", VOL, "--keep"]);
    q(&["scan", &sub, "--keep"]);
    let v = q(&["explain", &sub]);
    assert!(v["scan_root"] == VOL && v["shared_with"].as_array().is_some_and(|p| p.len() == 3), "{v}");
    // No scan is fresh: the scan of the part is the one to make again.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let v = run_env(&["explain", &sub, "--max-age", "0"], &[("CWD", caches), ("CHONKMAP_BIG_VOLUME", "0")]).1;
    assert!(v["scan_root"] == sub.as_str() && v["rescanned"].is_object(), "{v}");
}

#[test]
fn explain_of_a_directory_names_the_groups_inside_it() {
    let v = explain("xclone");
    let g = v["shared_inside"].as_array().unwrap_or_else(|| panic!("no shared_inside: {v}"));
    assert_eq!(g.len(), 1, "{v}");
    assert_eq!(n(&g[0], "bytes"), 8 * MB);
    // The order is the order of the scan result (largest directory first).
    assert_eq!(g[0]["paths"], serde_json::json!([format!("{ROOT}/xclone/dirB/x.bin"), format!("{ROOT}/xclone/dirA/x.bin")]));
    // Eleven clones: the count, and the first paths only.
    let v = explain("clones");
    let g = &v["shared_inside"][0];
    assert!(n(g, "bytes") == 64 * MB && n(g, "items") == 11 && g["paths"].as_array().unwrap().len() == 4, "{v}");
    let v = explain("hardlinks");
    assert!(n(&v["shared_inside"][0], "items") == 4 && n(&v["shared_inside"][0], "bytes") == 8 * MB, "{v}");
    assert!(strs(&v["notes"]).contains("shared_inside"), "{v}");
    // Nothing shared inside; a group with an owner outside the directory is not "inside".
    assert!(explain("plain").get("shared_inside").is_none());
    assert!(explain("hardlinks/sub").get("shared_inside").is_none());
    assert!(explain("clones/base.bin").get("shared_inside").is_none());
}

#[test]
fn a_set_counts_a_hard_linked_file_one_time_and_flags_agree() {
    scan();
    let v = together(&["hardlinks/h.bin", "hardlinks/h2.bin"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "allocated"), 8 * MB, "{v}");
    let v = together(&["hardlinks/h.bin", "hardlinks/sub", "plain/big.bin"], CACHE, ROOT);
    assert_eq!(n(&v["together"], "allocated"), 20 * MB, "{v}");
    // The same flags from the scan, from a set, and from a live read.
    let one = explain("hardlinks/h.bin");
    let (_, live) = run(&["explain", &format!("{ROOT}/hardlinks/h.bin"), "--no-cache"]);
    assert!(one["flags"] == serde_json::json!(["hard_link"]) && live["flags"] == one["flags"] && v["items"][0]["flags"] == one["flags"], "{one} {live} {v}");
}

#[test]
fn notes_in_text_give_sizes_in_the_units_of_the_text() {
    scan();
    let out = Command::new(BIN).args(["explain", &format!("{ROOT}/xclone/dirA"), "--cache", CACHE, "--text"]).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("Note: 8.4 MB are also used") && !t.contains("8388608"), "{t}");
}

#[test]
fn a_negative_gap_does_not_suggest_exact_when_the_scan_was_exact() {
    scan();
    let (plain, exact) = (concat!(env!("CARGO_MANIFEST_DIR"), "/target/gap-plain.cache"), concat!(env!("CARGO_MANIFEST_DIR"), "/target/gap-exact.cache"));
    for (cache, opt) in [(plain, None), (exact, Some("--exact"))] {
        let mut args = vec!["scan", VOL, "--cache", cache];
        args.extend(opt);
        run(&args);
        // Make the volume look smaller than the scan: the field vol_used is at byte 88.
        let mut b = std::fs::read(cache).unwrap();
        b[88..96].copy_from_slice(&MB.to_le_bytes());
        std::fs::write(cache, b).unwrap();
    }
    let causes = |cache: &str| run(&["volume", VOL, "--cache", cache]).1["reconcile"]["gap_causes"].as_str().unwrap().to_string();
    assert!(causes(plain).contains("--exact"), "{}", causes(plain));
    assert!(!causes(exact).contains("--exact") && causes(exact).contains("changed during the scan"), "{}", causes(exact));
}

#[test]
fn help_explains_the_scan_counters() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    for w in ["full_clones", "part_clones", "not_mapped", "shared_inside", "500,000"] { assert!(text.contains(w), "help has no '{w}'"); }
    let v = scan();
    for k in ["full_clones", "part_clones", "hard_link_names", "part_clones_not_mapped"] { assert!(v["sharing"][k].is_u64(), "no sharing.{k}: {v}"); }
}

#[test]
fn rest_is_one_name_in_tree_and_top_and_tells_what_the_bytes_are() {
    scan();
    // xclone: dirA and dirB share 8 MB. The 8 MB are in no child.
    let (_, v) = run(&["tree", &format!("{ROOT}/xclone"), "--depth", "1", "--cache", CACHE]);
    let r = &v["rest"];
    assert!(n(r, "bytes") == 8 * MB && n(r, "shared_between_children") == 8 * MB && n(r, "not_shown") == 0 && r.get("small_files").is_none(), "{v}");
    let (_, v) = run(&["top", &format!("{ROOT}/xclone"), "--cache", CACHE]);
    let row = v["items"].as_array().unwrap().iter().find(|i| i["kind"] == "rest").unwrap_or_else(|| panic!("{v}"));
    assert_eq!(n(row, "shared_between_children"), 8 * MB, "{v}");
    // plain/small: 200 small files, nothing shared.
    let (_, v) = run(&["tree", &format!("{ROOT}/plain"), "--depth", "1", "--cache", CACHE]);
    let r = &v["rest"];
    assert!(n(r, "small_files") > 0 && r.get("shared_between_children").is_none() && n(r, "bytes") == n(r, "small_files"), "{v}");
    // A directory with nothing left over has no rest.
    let (_, v) = run(&["tree", &format!("{ROOT}/plain/a/b/c"), "--depth", "1", "--cache", CACHE]);
    assert!(v.get("rest").is_none(), "{v}");
    let out = Command::new(BIN).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("other, omitted") && text.contains("shared_between_children"), "{text}");
}

#[test]
fn no_file_is_written_unless_the_caller_gives_keep() {
    // The cache holds names of files and directories: private data. Default: no file.
    scan();
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/keep-caches");
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    let dir = format!("{ROOT}/xclone");
    let q = |args: &[&str]| run_env(args, &[("CWD", caches)]);
    // A file of the user in the same directory: clean and the expiry must not touch it.
    std::fs::write(format!("{caches}/notes.cache"), "mine").unwrap();
    let files = || std::fs::read_dir(caches).unwrap().count() - 1;
    let (code, v) = q(&["scan", &dir]);
    assert!(code == 0 && v["cache"].is_null() && v["cache_hint"].as_str().unwrap().contains("--keep"), "{v}");
    for cmd in ["top", "tree", "explain"] {
        let (code, v) = q(&[cmd, &dir]);
        assert!(code == 0 && v["scanned"].is_object() && v["source"].as_str().is_none_or(|s| s == "live"), "{cmd}: {v}");
    }
    // A set of paths needs no scan before it.
    let (code, v) = q(&["explain", &format!("{dir}/dirA"), &format!("{dir}/dirB")]);
    assert!(code == 0 && n(&v["together"], "reclaimable") == 10 * MB, "{v}");
    assert_eq!(files(), 0, "a file was written with no --keep");
    // --keep saves the scan, and tells when it expires.
    let (_, v) = q(&["scan", &dir, "--keep"]);
    assert!(n(&v["cache"], "expires_in_s") == 24 * 3600 && n(&v["cache"], "bytes") > 0, "{v}");
    assert_eq!(files(), 1);
    // The file is in the current directory, with a name that shows what it is, and the
    // result tells how to delete it.
    let name = std::path::Path::new(v["cache"]["path"].as_str().unwrap()).file_name().unwrap().to_str().unwrap().to_string();
    assert!(name.starts_with("chonkmap-scan-") && std::path::Path::new(&format!("{caches}/{name}")).exists(), "{v}");
    assert!(v["cache"]["note"].as_str().unwrap().contains("chonkmap clean"), "{v}");
    let (_, v) = q(&["top", &dir]);
    assert!(v["scanned"].is_null() && v["kept_scan"].as_str() == Some(name.as_str()), "{v}");
    // An old kept scan: a query with no --keep scans again in memory and does not write.
    let before = std::fs::metadata(format!("{caches}/{name}")).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let (_, v) = q(&["top", &dir, "--max-age", "0"]);
    assert!(v["rescanned"].is_object(), "{v}");
    assert_eq!(std::fs::metadata(format!("{caches}/{name}")).unwrap().modified().unwrap(), before, "the query wrote the file");
    assert_eq!(files(), 1);
    let (code, v) = q(&["scan", &dir, "--keep", "--no-cache"]);
    assert!(code == 2, "{v}");
    // clean deletes all kept scans.
    let (code, v) = q(&["clean"]);
    assert!(code == 0 && n(&v, "deleted") == 1 && n(&v, "bytes") > 0, "{v}");
    assert_eq!(files(), 0);
    let (code, v) = q(&["clean"]);
    assert!(code == 0 && n(&v, "deleted") == 0, "{v}");
    assert_eq!(std::fs::read_to_string(format!("{caches}/notes.cache")).unwrap(), "mine");
}

#[test]
fn a_kept_scan_is_deleted_when_it_expires() {
    scan();
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/expire-caches");
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    let dir = format!("{ROOT}/plain");
    run_env(&["scan", &dir, "--keep"], &[("CWD", caches)]);
    run_env(&["scan", &dir, "--keep"], &[("CWD", caches)]); // makes the .prev copy
    assert_eq!(std::fs::read_dir(caches).unwrap().count(), 2);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    // Each run deletes the scans that are older than the limit (here: 1 second).
    let (code, v) = run_env(&["top", &dir, "--max-age", "never"], &[("CWD", caches), ("CHONKMAP_CACHE_TTL", "1")]);
    assert!(code == 0 && v["scanned"].is_object(), "{v}");
    assert_eq!(std::fs::read_dir(caches).unwrap().count(), 0);
}

#[test]
fn a_kept_scan_is_not_read_from_or_written_to_a_shared_directory() {
    use std::os::unix::fs::PermissionsExt;
    scan();
    let caches = concat!(env!("CARGO_MANIFEST_DIR"), "/target/shared-caches");
    let _ = std::fs::remove_dir_all(caches);
    std::fs::create_dir_all(caches).unwrap();
    let dir = format!("{ROOT}/plain");
    let (_, v) = run_env(&["scan", &dir, "--keep"], &[("CWD", caches)]);
    let file = v["cache"]["path"].as_str().unwrap().to_string();
    // A file that other users can write is not trusted: the query scans.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    let (_, v) = run_env(&["top", &dir], &[("CWD", caches)]);
    assert!(v["scanned"].is_object(), "{v}");
    // A symlink with the name of a kept scan is not read and not deleted.
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(CACHE, &file).unwrap();
    let (_, v) = run_env(&["top", &dir], &[("CWD", caches)]);
    assert!(v["scanned"].is_object(), "{v}");
    run_env(&["clean"], &[("CWD", caches)]);
    assert!(std::path::Path::new(CACHE).exists() && std::fs::symlink_metadata(&file).is_ok());
    // A directory that other users can write to: --keep is refused.
    std::fs::remove_file(&file).unwrap();
    std::fs::set_permissions(caches, std::fs::Permissions::from_mode(0o777)).unwrap();
    let (code, v) = run_env(&["scan", &dir, "--keep"], &[("CWD", caches)]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("--cache FILE"), "{v}");
    assert_eq!(std::fs::read_dir(caches).unwrap().count(), 0);
}

/// An empty directory to run in: no kept scan is there.
fn empty_cwd(name: &str) -> String {
    let d = format!("{}/target/{name}", env!("CARGO_MANIFEST_DIR"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn explain_of_one_large_file_with_no_scan_does_not_blame_a_small_file() {
    scan();
    let cwd = empty_cwd("r3-live");
    let (code, v) = run_env(&["explain", &format!("{ROOT}/xclone/dirA/x.bin")], &[("CWD", &cwd)]);
    let notes = strs(&v["notes"]);
    assert!(code == 0 && v["source"] == "live", "{v}");
    assert!(!notes.contains("small file") && notes.contains(&format!("chonkmap explain {ROOT}/xclone/dirA")), "{notes}");
    // The partners are not known, so the shared bytes are not known: not 0.
    assert!(v["shared_outside"].is_null() && n(&v, "reclaimable_max") == 8 * MB, "{v}");
    // The example in the note for shared bytes was wrong for a partner in a different directory.
    let v = explain("xclone/dirA");
    assert!(!strs(&v["notes"]).contains("same directory"), "{v}");
}

#[test]
fn a_set_counts_a_file_that_is_a_hard_link_and_a_clone_one_time() {
    let dir = format!("{}/target/hcfx", env!("CARGO_MANIFEST_DIR"));
    let cache = format!("{}/target/hcfx.cache", env!("CARGO_MANIFEST_DIR"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p = |n: &str| format!("{dir}/{n}");
    std::fs::write(p("a.bin"), vec![5u8; 2 << 20]).unwrap();
    std::fs::hard_link(p("a.bin"), p("a-link.bin")).unwrap();
    assert!(Command::new("cp").args(["-c", &p("a.bin"), &p("copy.bin")]).status().unwrap().success());
    run(&["scan", &dir, "--cache", &cache]);
    let (_, d) = run(&["explain", &dir, "--cache", &cache]);
    let (_, v) = run(&["explain", &p("a.bin"), &p("a-link.bin"), &p("copy.bin"), "--cache", &cache]);
    // du counts the hard-linked file one time and the clone one time: 4 MB.
    assert_eq!(n(&d, "allocated"), 4 << 20, "{d}");
    assert_eq!(n(&v["together"], "allocated"), 4 << 20, "{v}");
    assert_eq!(n(&v["together"], "reclaimable"), 2 << 20, "{v}");
}

#[test]
fn volume_gives_the_gap_with_no_kept_scan_or_tells_how_to_get_it() {
    vol_scan();
    let cwd = empty_cwd("r3-volume");
    // A small volume is quick to scan: the gap is there.
    let (code, v) = run_env(&["volume", VOL], &[("CWD", &cwd)]);
    assert!(code == 0 && v["reconcile"]["gap_pct"].is_number() && v["scanned"].is_object(), "{v}");
    assert!(v["reconcile"]["gap_causes"].as_str().unwrap().starts_with("possible causes"), "{v}");
    // A large volume is not scanned: the result tells what to run.
    let (code, v) = run_env(&["volume", VOL], &[("CWD", &cwd), ("CHONKMAP_BIG_VOLUME", "0")]);
    assert!(code == 0 && v["reconcile"].is_null() && v["reconcile_hint"].as_str().unwrap().contains(&format!("chonkmap scan {VOL} --keep")), "{v}");
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
}

#[test]
fn batch_answers_many_questions_with_one_scan_and_no_file() {
    scan();
    let cwd = empty_cwd("r3-batch");
    let (code, v) = run_env(&["batch", ROOT, "--", "top", ".", "-n", "3", "--", "explain", "xclone/dirA", "xclone/dirB", "--", "tree", &format!("{ROOT}/plain"), "--depth", "1"], &[("CWD", &cwd)]);
    assert_eq!(code, 0, "{v}");
    let r = v["results"].as_array().unwrap_or_else(|| panic!("{v}"));
    assert!(v["command"] == "batch" && v["scan_root"] == ROOT && v["scan_ms"].is_u64() && r.len() == 3, "{v}");
    assert!(r[0]["command"] == "top" && r[0]["items"].as_array().unwrap().len() == 3 && r[0]["base"] == ROOT, "{v}");
    assert_eq!(n(&r[1]["together"], "reclaimable"), 10 * MB, "{v}");
    assert!(r[2]["command"] == "tree" && r[2]["path"] == format!("{ROOT}/plain"), "{v}");
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0, "a file was written");
    // A path outside the scanned directory is an error, not a second scan.
    let (code, v) = run_env(&["batch", &format!("{ROOT}/plain"), "--", "top", &format!("{ROOT}/clones")], &[("CWD", &cwd)]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("not below"), "{v}");
    let (code, _) = run_env(&["batch", ROOT], &[("CWD", &cwd)]);
    assert_eq!(code, 2);
    let (code, _) = run_env(&["batch", ROOT, "--", "scan", ROOT], &[("CWD", &cwd)]);
    assert_eq!(code, 2);
    // Text: each answer, one after the other.
    let out = Command::new(BIN).args(["batch", ROOT, "--text", "--", "top", ".", "-n", "2", "--", "explain", "xclone/dirA", "xclone/dirB"]).current_dir(&cwd).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("RECLAIMABLE") && t.contains("Deleted together"), "{t}");
    let help = String::from_utf8_lossy(&Command::new(BIN).arg("--help").output().unwrap().stdout).to_string();
    assert!(help.contains("batch DIR --"), "{help}");
}

#[test]
fn a_query_stops_its_own_scan_of_a_large_directory() {
    // `top ~` scanned the full home folder in memory. A query now stops its scan at the
    // CHONKMAP_BIG_VOLUME entry limit and tells the caller to run the scan with --keep.
    let dir = empty_cwd("limitfx");
    for d in 0..3 {
        std::fs::create_dir_all(format!("{dir}/d{d}")).unwrap();
        for f in 0..20 { std::fs::write(format!("{dir}/d{d}/f{f}"), b"x").unwrap(); }
    }
    let cwd = empty_cwd("limit-caches");
    let low = [("CWD", cwd.as_str()), ("CHONKMAP_BIG_VOLUME", "30")];
    let hint = format!("chonkmap scan {dir} --keep");
    for args in [vec!["top", &dir], vec!["tree", &dir], vec!["explain", &dir], vec!["top", &dir, "--no-cache"], vec!["top", &dir, "--keep"], vec!["batch", &dir, "--", "top", "."]] {
        let (code, v) = run_env(&args, &low);
        let err = v["error"].as_str().unwrap_or_else(|| panic!("{args:?}: no error: {v}"));
        assert!(code == 1 && err.contains(&hint) && err.contains("CHONKMAP_BIG_VOLUME"), "{args:?}: {v}");
    }
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0, "a stopped scan wrote a file");
    // A higher limit lets the query scan.
    let (code, v) = run_env(&["top", &dir], &[("CWD", &cwd), ("CHONKMAP_BIG_VOLUME", "1000")]);
    assert!(code == 0 && v["scanned"].is_object(), "{v}");
    // An explicit scan has no limit, and the queries then read the kept scan.
    let (code, v) = run_env(&["scan", &dir, "--keep"], &low);
    assert_eq!(code, 0, "{v}");
    let (code, v) = run_env(&["top", &dir], &low);
    assert!(code == 0 && v["scanned"].is_null() && v["kept_scan"].is_string(), "{v}");
    run_env(&["clean"], &[("CWD", &cwd)]);
}
