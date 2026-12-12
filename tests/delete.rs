//! V2: the outside judge. Predict the reclaim for a path, delete the path, and
//! compare with the change of the free space that the file system reports.
//! Runs on its own small APFS disk image (no sudo). The image is a closed volume.
use serde_json::Value;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_chonkmap");
const DIR: &str = env!("CARGO_MANIFEST_DIR");
const MB: u64 = 1024 * 1024;

fn sh(script: &str) {
    let st = Command::new("/bin/bash").args(["-euo", "pipefail", "-c", script]).current_dir(DIR).status().unwrap();
    assert!(st.success(), "script failed: {script}");
}

fn used(mnt: &str) -> u64 {
    let out = Command::new("df").args(["-k", mnt]).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout).to_string();
    t.lines().last().unwrap().split_whitespace().nth(2).unwrap().parse::<u64>().unwrap() * 1024
}

/// Waits until the used space is stable (APFS frees blocks a short time after the delete).
fn settled(mnt: &str) -> u64 {
    let _ = Command::new("sync").status();
    let mut last = used(mnt);
    let mut same = 0;
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let u = used(mnt);
        if u == last { same += 1; if same >= 4 { break; } } else { same = 0; last = u; }
    }
    last
}

fn predict(mnt: &str, sub: &str) -> (u64, u64) {
    let cache = format!("{DIR}/target/del.cache");
    let st = Command::new(BIN).args(["scan", mnt, "--cache", &cache]).output().unwrap();
    assert!(st.status.success());
    let paths: Vec<String> = sub.split(' ').map(|s| format!("{mnt}/{s}")).collect();
    let out = Command::new(BIN).arg("explain").args(&paths).args(["--cache", &cache]).output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let v = if paths.len() > 1 { &v["together"] } else { &v };
    (v["reclaimable"].as_u64().unwrap(), v["reclaimable_max"].as_u64().unwrap())
}

#[test]
fn v2_predicted_reclaim_equals_real_free_space_change() {
    let mnt = format!("{DIR}/target/del");
    sh(r#"
hdiutil detach target/del -quiet 2>/dev/null || true
rm -f target/del.sparseimage; mkdir -p target/del
hdiutil create -size 600m -type SPARSE -fs APFS -volname apfsdu-del target/del.sparseimage -quiet
hdiutil attach target/del.sparseimage -mountpoint target/del -nobrowse -quiet
R=target/del
rnd() { dd if=/dev/urandom of="$1" bs=1m count="$2" 2>/dev/null; }
mkdir -p $R/plain/sub; rnd $R/plain/a.bin 4; rnd $R/plain/sub/b.bin 2
for i in $(seq 1 100); do echo "f $i" > $R/plain/sub/s$i.txt; done
mkdir $R/clones; rnd $R/clones/base.bin 4; for i in 1 2 3 4; do cp -c $R/clones/base.bin $R/clones/c$i.bin; done
mkdir -p $R/hl/sub; rnd $R/hl/h.bin 4; ln $R/hl/h.bin $R/hl/sub/h2.bin
mkdir $R/mod; rnd $R/mod/a.bin 8; cp -c $R/mod/a.bin $R/mod/b.bin
dd if=/dev/urandom of=$R/mod/b.bin bs=1m count=2 conv=notrunc 2>/dev/null
mkdir -p $R/x/dirA $R/x/dirB; rnd $R/x/dirA/x.bin 4; cp -c $R/x/dirA/x.bin $R/x/dirB/x.bin; rnd $R/x/dirB/own.bin 2
mkdir -p $R/hc/sub; rnd $R/hc/v.bin 4; ln $R/hc/v.bin $R/hc/sub/v2.bin; cp -c $R/hc/v.bin $R/hc/copy.bin
mkdir -p $R/hc2/sub; rnd $R/hc2/v.bin 4; ln $R/hc2/v.bin $R/hc2/sub/v2.bin; cp -c $R/hc2/v.bin $R/hc2/copy.bin
mkdir -p $R/set/a $R/set/b $R/set/c $R/set/d; rnd $R/set/a/x.bin 4; cp -c $R/set/a/x.bin $R/set/b/x.bin; rnd $R/set/b/own.bin 2
rnd $R/set/c/h.bin 4; ln $R/set/c/h.bin $R/set/d/h2.bin; cp -c $R/set/a/x.bin $R/set/d/x3.bin
mkdir $R/sparse; mkfile -n 200m $R/sparse/s.bin; dd if=/dev/urandom of=$R/sparse/s.bin bs=1m count=1 conv=notrunc 2>/dev/null
mkdir $R/comp target/del-src; perl -e 'print "the quick brown fox jumps over the lazy dog\n" x 190650' > target/del-src/t.txt
ditto --hfsCompression target/del-src/t.txt $R/comp/t.txt; rm -rf target/del-src
"#);
    // (path, expected bytes from the fixture definition; None = a range is expected)
    let cases: [(&str, Option<u64>); 14] = [
        ("hc", Some(4 * MB)),                // a hard-linked file (2 names) and its clone, all together
        ("hc2/copy.bin", Some(0)),           // the clone alone: the hard-linked file holds the blocks
        ("hc2", Some(4 * MB)),               // the two names of the last owner
        ("clones/c1.bin", Some(0)),          // one clone of five: nothing
        ("plain", None),                     // plain files: all allocated blocks
        ("hl/sub", Some(0)),                 // one of two hard-link names: nothing
        ("hl", Some(4 * MB)),                // the last name
        ("clones", Some(4 * MB)),            // all clones together: one copy
        ("x/dirA", Some(0)),                 // clone with a partner in dirB
        ("x/dirB", Some(6 * MB)),            // now the last owner: 4 + 2
        ("sparse", None),
        ("comp", None),
        ("mod/b.bin", Some(2 * MB)),         // changed clone: only its private blocks
        ("mod", Some(8 * MB)),               // the last owner of all blocks
    ];
    // Sets: the paths are deleted together. `explain PATH1 PATH2 ...` must predict the sum.
    //   set/a + set/b: the clone x.bin has a third owner in set/d, so only own.bin (2 MB).
    //   then set/c + set/d: the two names of h.bin (4 MB) and the last clone of x.bin (4 MB).
    let sets: [(&str, Option<u64>); 2] = [("set/a set/b", Some(2 * MB)), ("set/c set/d", Some(8 * MB))];
    let mut report = String::new();
    let mut worst = 0f64;
    for (sub, expect) in sets.into_iter().chain(cases) {
        let (lo, hi) = predict(&mnt, sub);
        let before = settled(&mnt);
        for one in sub.split(' ') { sh(&format!("rm -rf 'target/del/{one}'")); }
        let after = settled(&mnt);
        let actual = before.saturating_sub(after);
        let nearest = actual.clamp(lo, hi);
        let err = actual.abs_diff(nearest);
        // Tolerance: 1% of the real change, and not less than 64 KiB (file system metadata).
        let tol = (actual / 100).max(64 * 1024);
        let pct = if actual > 0 { err as f64 * 100.0 / actual as f64 } else { 0.0 };
        if actual > MB { worst = worst.max(pct); }
        report += &format!("{sub:14} predicted {lo:>9}..{hi:<9} real {actual:>9} error {err:>7} ({pct:.2}%)\n");
        assert!(err <= tol, "{sub}: predicted {lo}..{hi}, real {actual}\n{report}");
        if let Some(e) = expect { assert!(lo.abs_diff(e) <= 64 * 1024 || (lo <= e && e <= hi), "{sub}: predicted {lo}, fixture says {e}"); }
    }
    println!("{report}worst error on cases above 1 MB: {worst:.2}%");
    sh("hdiutil detach target/del -quiet; rm -f target/del.sparseimage");
    std::fs::write(format!("{DIR}/target/delete-report.txt"), report).unwrap();
}
