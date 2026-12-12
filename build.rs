//! Version data for `--version`: commit count, local build number, commit hash.
//! A commit with a tag vX.Y.Z gives X.Y.Z. With no git data (a source tarball, a Homebrew
//! build), the Cargo version is used.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() { return None; }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    // Only the git data of this repository counts: a source tarball can be unpacked inside
    // some other git work tree.
    let own_git = git(&["rev-parse", "--show-toplevel"])
        .and_then(|t| std::fs::canonicalize(t).ok())
        .is_some_and(|t| std::fs::canonicalize(&dir).is_ok_and(|d| d == t));
    // The build number is local to this machine. `scripts/install.sh` adds 1 for each build.
    let build = std::fs::read_to_string(".build-number").ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    let version = match own_git.then(|| git(&["rev-list", "--count", "HEAD"])).flatten() {
        Some(commits) => {
            // The patch number is the number of commits: it goes up with each commit.
            let mut hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "nogit".into());
            let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
            if dirty { hash.push_str("-dirty"); }
            // A release (a commit with a tag vX.Y.Z) prints the version of the tag.
            match git(&["describe", "--tags", "--exact-match", "HEAD"]).and_then(|t| t.strip_prefix('v').map(str::to_string)) {
                Some(tag) if !dirty => format!("{tag} ({hash})"),
                _ => format!("0.2.{commits} (build {build}, {hash})"),
            }
        }
        None => format!("{} (build {build}, nogit)", env!("CARGO_PKG_VERSION")),
    };
    println!("cargo:rustc-env=CHONKMAP_VERSION={version}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=src");
    // A path that does not exist makes Cargo run this script for each build: name only paths that exist.
    for p in [".build-number", ".git/HEAD", ".git/refs/heads", ".git/refs/tags", ".git/packed-refs", ".git/index"] {
        if std::path::Path::new(p).exists() { println!("cargo:rerun-if-changed={p}"); }
    }
}
