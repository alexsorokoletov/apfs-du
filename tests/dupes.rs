//! Tests for `dupes`: files with equal content that do not share blocks.
//! The files are made here; the expected numbers come from how they are made.
use serde_json::Value;
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_apfs-du");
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
