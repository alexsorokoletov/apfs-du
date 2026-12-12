//! Tests for `dupes`: files with equal content that do not share blocks.
//! The files are made here; the expected numbers come from how they are made.
use serde_json::Value;
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_chonkmap");
const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/dupfx");
const SIZE: usize = 12 << 20;

/// Bytes that do not repeat, so two different seeds give two different files.
fn data(seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15) | 1;
    let mut v = Vec::with_capacity(SIZE);
    while v.len() < SIZE { x ^= x << 13; x ^= x >> 7; x ^= x << 17; v.extend_from_slice(&x.to_le_bytes()); }
    v
}

fn files() -> &'static str {
    static S: OnceLock<()> = OnceLock::new();
    S.get_or_init(|| {
        let _ = std::fs::remove_dir_all(DIR);
        for d in ["equal", "clone", "differ", "middle", "three"] { std::fs::create_dir_all(format!("{DIR}/{d}")).unwrap(); }
        let w = |p: &str, b: &[u8]| std::fs::write(format!("{DIR}/{p}"), b).unwrap();
        // Two files with equal content, written two times: no shared blocks.
        w("equal/a.bin", &data(1));
        w("equal/b.bin", &data(1));
        // A file and its clone: the blocks are shared already.
        w("clone/a.bin", &data(2));
        assert!(Command::new("cp").args(["-c", &format!("{DIR}/clone/a.bin"), &format!("{DIR}/clone/b.bin")]).status().unwrap().success());
        // The same size, different content.
        w("differ/a.bin", &data(3));
        w("differ/b.bin", &data(4));
        // Equal, but for one byte between the samples (not in the first or last 64 KiB).
        let mut m = data(5);
        w("middle/a.bin", &m);
        m[100_000] ^= 0xFF;
        w("middle/b.bin", &m);
        // Three copies, one of them a hard link of the first: two stored copies.
        w("three/a.bin", &data(6));
        w("three/b.bin", &data(6));
        std::fs::hard_link(format!("{DIR}/three/a.bin"), format!("{DIR}/three/a-link.bin")).unwrap();
        let _ = Command::new("sync").status();
    });
    DIR
}

fn dupes(sub: &str, more: &[&str]) -> Value {
    let p = format!("{}/{sub}", files());
    let out = Command::new(BIN).args(["dupes", &p, "--min", "1M", "--json"]).args(more).current_dir(DIR).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(&t).unwrap_or_else(|e| panic!("{e}: {t}"));
    assert_eq!(out.status.code(), Some(0), "{v}");
    v
}

fn n(v: &Value, k: &str) -> u64 { v[k].as_u64().unwrap_or_else(|| panic!("no number '{k}' in {v}")) }

#[test]
fn two_equal_files_are_one_group() {
    let v = dupes("equal", &[]);
    let g = v["groups"].as_array().unwrap();
    assert_eq!(g.len(), 1, "{v}");
    assert!(n(&g[0], "copies") == 2 && n(&g[0], "size") == SIZE as u64 && n(&g[0], "wasted") == SIZE as u64, "{v}");
    assert_eq!(n(&v, "wasted"), SIZE as u64);
    assert_eq!(g[0]["certainty"], "probable");
    assert_eq!(g[0]["paths"], serde_json::json!([format!("{DIR}/equal/a.bin"), format!("{DIR}/equal/b.bin")]));
    assert_eq!(v["complete"], true);
    // 128 KiB of edges and 1 MiB of samples for each file. Not the 12 MiB of each file.
    assert!(n(&v, "read_bytes") <= 2 * ((128 << 10) + (1 << 20)), "{v}");
    assert_eq!(dupes("equal", &["--confirm"])["groups"][0]["certainty"], "confirmed");
}

#[test]
fn a_clone_is_not_a_duplicate() {
    let v = dupes("clone", &[]);
    assert!(v["groups"].as_array().unwrap().is_empty() && n(&v, "read_bytes") == 0, "{v}");
}

#[test]
fn files_of_the_same_size_with_different_content_cost_only_the_edges() {
    let v = dupes("differ", &[]);
    assert!(v["groups"].as_array().unwrap().is_empty(), "{v}");
    assert!(n(&v, "read_bytes") <= 2 * (128 << 10), "{v}");
}

#[test]
fn a_difference_between_the_samples_is_found_only_with_confirm() {
    let v = dupes("middle", &[]);
    assert!(v["groups"].as_array().unwrap().len() == 1 && v["groups"][0]["certainty"] == "probable", "{v}");
    let v = dupes("middle", &["--confirm"]);
    assert!(v["groups"].as_array().unwrap().is_empty(), "{v}");
    assert!(n(&v, "read_bytes") >= 2 * SIZE as u64, "{v}");
}

#[test]
fn a_hard_link_is_not_one_more_copy() {
    let v = dupes("three", &[]);
    let g = &v["groups"][0];
    assert!(n(g, "copies") == 2 && n(g, "wasted") == SIZE as u64, "{v}");
}

#[test]
fn the_read_budget_stops_the_run_and_the_result_says_so() {
    let v = dupes("", &["--max-read", "1M"]);
    assert_eq!(v["complete"], false, "{v}");
    assert!(n(&v["not_checked"], "groups") >= 1 && n(&v["not_checked"], "bytes") > 0, "{v}");
    assert!(n(&v, "read_bytes") <= 1 << 20, "{v}");
    // With the default budget the full directory gives the three groups.
    let v = dupes("", &[]);
    assert!(v["complete"] == true && v["groups"].as_array().unwrap().len() == 3, "{v}");
}

#[test]
fn dupes_writes_no_file_and_needs_a_path() {
    files();
    let before = std::fs::read_dir(DIR).unwrap().count();
    dupes("equal", &[]);
    assert_eq!(std::fs::read_dir(DIR).unwrap().count(), before);
    let out = Command::new(BIN).args(["dupes", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = Command::new(BIN).args(["dupes", DIR, "--min", "1M", "--text"]).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("12.6 MB") && t.contains("equal/a.bin"), "{t}");
    let help = String::from_utf8_lossy(&Command::new(BIN).arg("--help").output().unwrap().stdout).to_string();
    assert!(help.contains("dupes") && help.contains("--confirm") && help.contains("--max-read"), "{help}");
}

// ---- Cases from the code review of the first version. Each one has its own directory. ----

const DIR2: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/dupfx2");

fn case(name: &str) -> String {
    let d = format!("{DIR2}/{name}");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(args: &[&str]) -> Value {
    let out = Command::new(BIN).args(args).arg("--json").current_dir(env!("CARGO_MANIFEST_DIR")).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&t).unwrap_or_else(|e| panic!("{e}: {t}"))
}

/// Text that compresses well, so that `ditto --hfsCompression` stores it compressed.
fn text() -> Vec<u8> {
    let mut v = Vec::with_capacity(SIZE + 64);
    let mut i = 0u32;
    while v.len() < SIZE { v.extend_from_slice(format!("line {i} of a file that compresses well\n").as_bytes()); i += 1; }
    v.truncate(SIZE);
    v
}

#[test]
fn compressed_files_are_read_and_not_taken_for_holes() {
    let d = case("compressed");
    let mut v = text();
    for name in ["a", "b"] {
        if name == "b" { v[100_000] ^= 0xFF; }
        std::fs::write(format!("{d}/src-{name}"), &v).unwrap();
        // --noclone: on one volume, ditto makes a clone and does not compress.
        assert!(Command::new("ditto").args(["--noclone", "--hfsCompression", &format!("{d}/src-{name}"), &format!("{d}/{name}")]).status().unwrap().success());
        std::fs::remove_file(format!("{d}/src-{name}")).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert!(std::fs::metadata(format!("{d}/{name}")).unwrap().blocks() * 512 < (SIZE as u64) / 2, "the fixture file is not compressed");
    }
    // The files are small on the disk, but their logical size is over the limit: they are candidates.
    let r = run(&["dupes", &d, "--min", "1M"]);
    assert!(r["candidates"].as_u64().unwrap() == 2 && r["groups"].as_array().unwrap().len() == 1, "{r}");
    // One byte between the samples is different: with --confirm they are not equal.
    let r = run(&["dupes", &d, "--min", "1M", "--confirm"]);
    assert!(r["groups"].as_array().unwrap().is_empty() && r["complete"] == true, "{r}");
}

#[test]
fn copies_that_share_most_blocks_waste_only_the_blocks_they_do_not_share() {
    use std::os::unix::fs::FileExt;
    let d = case("partial");
    std::fs::write(format!("{d}/a"), data(11)).unwrap();
    assert!(Command::new("cp").args(["-c", &format!("{d}/a"), &format!("{d}/b")]).status().unwrap().success());
    // Write one byte again with the same value: the content is equal, one block is not shared.
    let f = std::fs::OpenOptions::new().read(true).write(true).open(format!("{d}/b")).unwrap();
    let mut one = [0u8; 1];
    f.read_at(&mut one, 5 << 20).unwrap();
    f.write_at(&one, 5 << 20).unwrap();
    f.sync_all().unwrap();
    let r = run(&["dupes", &d, "--min", "1M", "--confirm"]);
    let g = r["groups"].as_array().unwrap();
    assert!(g.len() == 1 && n(&g[0], "copies") == 2, "{r}");
    assert!(n(&g[0], "wasted") > 0 && n(&g[0], "wasted") <= 1 << 20, "wasted must be the blocks that are not shared: {r}");
}

#[test]
fn a_kept_scan_of_a_parent_gives_only_paths_below_the_directory() {
    let d = case("scope");
    std::fs::create_dir_all(format!("{d}/inner")).unwrap();
    std::fs::write(format!("{d}/a"), data(12)).unwrap();
    assert!(Command::new("cp").args(["-c", &format!("{d}/a"), &format!("{d}/inner/a")]).status().unwrap().success());
    std::fs::write(format!("{d}/inner/b"), data(12)).unwrap();
    let cache = format!("{DIR2}/scope.cache");
    run(&["scan", &d, "--cache", &cache]);
    let r = run(&["dupes", &format!("{d}/inner"), "--min", "1M", "--cache", &cache]);
    let g = r["groups"].as_array().unwrap();
    assert_eq!(g.len(), 1, "{r}");
    assert_eq!(g[0]["paths"], serde_json::json!([format!("{d}/inner/a"), format!("{d}/inner/b")]), "{r}");
}

#[test]
fn sparse_files_with_few_blocks_are_candidates_by_their_logical_size() {
    use std::os::unix::fs::FileExt;
    let d = case("sparse");
    for name in ["a", "b"] {
        let f = std::fs::File::create(format!("{d}/{name}")).unwrap();
        f.set_len(64 << 20).unwrap();
        f.write_at(&[7u8; 32 << 10], 0).unwrap();
        f.sync_all().unwrap();
    }
    let r = run(&["dupes", &d, "--confirm"]);
    let g = r["groups"].as_array().unwrap();
    assert!(g.len() == 1 && n(&g[0], "size") == 64 << 20 && g[0]["certainty"] == "confirmed", "{r}");
    // The holes are not read, and the waste is the blocks on the disk, not the logical size.
    assert!(n(&r, "read_bytes") <= 4 << 20 && n(&g[0], "wasted") <= 1 << 20, "{r}");
}

#[test]
fn a_file_that_cannot_be_read_makes_the_result_not_complete() {
    use std::os::unix::fs::PermissionsExt;
    let d = case("unreadable");
    std::fs::write(format!("{d}/a"), data(13)).unwrap();
    std::fs::write(format!("{d}/b"), data(13)).unwrap();
    std::fs::set_permissions(format!("{d}/b"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let r = run(&["dupes", &d, "--min", "1M"]);
    std::fs::set_permissions(format!("{d}/b"), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(r["complete"] == false && n(&r["not_checked"], "files_not_read") == 1 && r["groups"].as_array().unwrap().is_empty(), "{r}");
}

#[test]
fn copies_with_hard_links_outside_the_directory_waste_nothing_there() {
    let d = case("held");
    for s in ["in", "out"] { std::fs::create_dir_all(format!("{d}/{s}")).unwrap(); }
    for name in ["a", "b"] {
        std::fs::write(format!("{d}/in/{name}"), data(14)).unwrap();
        std::fs::hard_link(format!("{d}/in/{name}"), format!("{d}/out/{name}")).unwrap();
    }
    // To delete a name below `in` frees nothing: the name below `out` holds the blocks.
    let r = run(&["dupes", &format!("{d}/in"), "--min", "1M"]);
    let g = r["groups"].as_array().unwrap();
    assert!(g.len() == 1 && n(&g[0], "copies") == 2 && n(&g[0], "wasted") == 0 && n(&r, "wasted") == 0, "{r}");
    assert!(r["notes"].to_string().contains("outside"), "{r}");
    // With all names in the directory, one copy can go.
    let r = run(&["dupes", &d, "--min", "1M"]);
    assert!(n(&r, "wasted") >= SIZE as u64, "{r}");
}

#[test]
fn a_directory_that_cannot_be_read_makes_the_result_not_complete() {
    use std::os::unix::fs::PermissionsExt;
    let d = case("closed");
    std::fs::create_dir_all(format!("{d}/closed")).unwrap();
    std::fs::write(format!("{d}/a"), data(15)).unwrap();
    std::fs::write(format!("{d}/closed/b"), data(15)).unwrap();
    std::fs::set_permissions(format!("{d}/closed"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let r = run(&["dupes", &d, "--min", "1M"]);
    std::fs::set_permissions(format!("{d}/closed"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(r["complete"] == false && n(&r["not_checked"], "dirs_not_read") == 1, "{r}");
}

#[test]
fn files_with_a_resource_fork_are_compared_with_the_fork() {
    let d = case("fork");
    for (name, fork) in [("a", 1u8), ("b", 1), ("c", 2)] {
        std::fs::write(format!("{d}/{name}"), data(16)).unwrap();
        std::fs::write(format!("{d}/{name}/..namedfork/rsrc"), vec![fork; 4096]).unwrap();
    }
    let r = run(&["dupes", &d, "--min", "1M", "--confirm"]);
    let g = r["groups"].as_array().unwrap();
    assert!(g.len() == 1 && r["complete"] == true, "{r}");
    assert_eq!(g[0]["paths"], serde_json::json!([format!("{d}/a"), format!("{d}/b")]), "{r}");
}

#[test]
fn a_directory_that_is_not_in_the_kept_scan_is_scanned() {
    let d = case("newdir");
    std::fs::write(format!("{d}/x"), data(17)).unwrap();
    let cache = format!("{DIR2}/newdir.cache");
    run(&["scan", &d, "--cache", &cache]);
    std::fs::create_dir_all(format!("{d}/new")).unwrap();
    std::fs::write(format!("{d}/new/a"), data(18)).unwrap();
    std::fs::write(format!("{d}/new/b"), data(18)).unwrap();
    let r = run(&["dupes", &format!("{d}/new"), "--min", "1M", "--cache", &cache]);
    assert!(r["groups"].as_array().unwrap().len() == 1 && r["path"] == format!("{d}/new") && r["scanned"].is_object(), "{r}");
}
