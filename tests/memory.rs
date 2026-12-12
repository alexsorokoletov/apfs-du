//! V8 guard: scan memory must not grow with the number of small directories.
//! A small directory is folded into its parent, so the scan must release its record when the
//! walk completes it. Runs on its own small APFS disk image (no sudo).
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_chonkmap");
const DIR: &str = env!("CARGO_MANIFEST_DIR");

fn sh(script: &str) {
    let st = Command::new("/bin/bash").args(["-euo", "pipefail", "-c", script]).current_dir(DIR).status().unwrap();
    assert!(st.success(), "script failed: {script}");
}

/// Peak resident memory of one scan, in bytes, from `/usr/bin/time -l`.
fn peak(path: &str, threads: &str) -> u64 {
    let out = Command::new("/usr/bin/time").args(["-l", BIN, "scan", path, "--no-cache", "--threads", threads]).output().unwrap();
    assert!(out.status.success(), "scan failed: {}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.contains("maximum resident set size")).unwrap_or_else(|| panic!("no memory line in {err}"));
    line.split_whitespace().next().unwrap().parse().unwrap()
}

#[test]
fn v8_small_directories_do_not_hold_scan_memory() {
    let mnt = format!("{DIR}/target/memfx");
    sh("hdiutil detach target/memfx -quiet 2>/dev/null || true; rm -f target/mem.sparseimage; mkdir -p target/memfx
        hdiutil create -size 300m -fs APFS -type SPARSE -volname memfx target/mem -quiet
        hdiutil attach target/mem.sparseimage -mountpoint target/memfx -nobrowse -quiet
        perl -e 'my $r=shift; mkdir \"$r/one\"; for my $a (0..99){ mkdir \"$r/a$a\"; for my $b (0..99){ mkdir \"$r/a$a/dir_number_$b\"; for my $c (0..5){ mkdir \"$r/a$a/dir_number_$b/leaf_$c\" } open(my $f, q{>}, \"$r/a$a/dir_number_$b/file\"); print $f q{x}; close $f } }' target/memfx");
    const DIRS: u64 = 100 + 100 * 100 + 100 * 100 * 6;
    let mut worst = 0u64;
    for threads in ["1", "4"] {
        let base = peak(&format!("{mnt}/one"), threads);
        let full = peak(&mnt, threads);
        let per_dir = full.saturating_sub(base) / DIRS;
        println!("threads {threads}: base {base} B, {DIRS} directories {full} B, {per_dir} B for each directory");
        worst = worst.max(per_dir);
    }
    sh("hdiutil detach target/memfx -quiet; rm -f target/mem.sparseimage");
    assert!(worst <= 16, "scan memory grows by {worst} bytes for each small directory (limit 16)");
}
