//! Version data for `--version`: commit count, local build number, commit hash.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() { return None; }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // The patch number is the number of commits: it goes up with each commit.
    let commits = git(&["rev-list", "--count", "HEAD"]).unwrap_or_else(|| "0".into());
    let mut hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "nogit".into());
    if git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty()) { hash.push_str("-dirty"); }
    // The build number is local to this machine. `scripts/install.sh` adds 1 for each build.
    let build = std::fs::read_to_string(".build-number").ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    println!("cargo:rustc-env=APFS_DU_VERSION=0.1.{commits} (build {build}, {hash})");
    for p in ["build.rs", "src", "Cargo.toml", ".build-number", ".git/HEAD", ".git/refs/heads", ".git/index"] {
        println!("cargo:rerun-if-changed={p}");
    }
}
