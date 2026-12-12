# Development

## Setup

```
./scripts/dev-setup.sh         # optional: sets the git hooks path to .githooks, installs the binary
```

The script sets `core.hooksPath` of this clone to `.githooks`. After that, each commit builds and
installs the new binary (the `post-commit` hook runs `scripts/install.sh` in the background; log
in `target/install.log`). Undo: `git config --unset core.hooksPath`.

`./scripts/install.sh` alone builds the release binary and installs it in `~/.local/bin`
(`CHONKMAP_BIN_DIR` sets another directory). It does not change the git configuration.

## Version

`chonkmap --version` prints, for example, `chonkmap 0.1.14 (build 3, bd9be83)`:

- `14`: the number of commits. It goes up with each commit.
- `build 3`: a local build number. It goes up with each run of the install script.
- `bd9be83`: the commit. `-dirty` is added when the build had changes that were not committed.

`build.rs` makes this string from git. A build with no git data of this repository (a source
tarball, a Homebrew build) prints the Cargo version, for example `chonkmap 0.1.0 (build 0, nogit)`.

## Tests

Do not run a scan of the full volume, `/` or the home folder in a test. The tests use synthetic
APFS disk images (no sudo) and small directories in `target/`. For a manual run on a real
directory, use `--threads 1 --background`. See the incident note in
[docs/design/REPORT.md](docs/design/REPORT.md).

```
./scripts/make-fixtures.sh                          # APFS disk image with clone, hard-link, sparse, compressed cases
cargo test --bin chonkmap                            # unit tests
cargo test --test fixtures                          # expected numbers come from the fixture definition and from du
cargo test --test dupes                             # files with equal content
cargo test --test delete -- --nocapture             # predicts the reclaim, deletes, compares with the real free-space change
cargo test --release --test memory -- --nocapture   # small directories hold no scan memory
./scripts/bench.sh DIR                              # compare with du, GNU du, dust, dua
./scripts/make-devbox.sh                            # synthetic developer disk for agent tests
```

CI (`.github/workflows/test.yml`) runs the same suites on `macos-15` for each pull request and
each push to `main`.

## Release

1. Set `version` in `Cargo.toml` to the new version (for example `0.2.0`) and merge to `main`.
2. Tag that commit `v0.2.0` and push the tag. The workflow `.github/workflows/release.yml` checks
   that the tag is the Cargo version, builds the arm64 binary on `macos-15`, packs
   `chonkmap-v0.2.0-aarch64-apple-darwin.tar.gz` and its `.sha256`, and attaches them to a GitHub
   release.
3. Homebrew: the formula draft is `packaging/homebrew/chonkmap.rb`. It builds from the source
   tarball of the tag. Set its `url` to
   `https://github.com/alexsorokoletov/chonkmap/archive/refs/tags/v0.2.0.tar.gz` and its `sha256`
   to `curl -sL URL | shasum -a 256`, then copy it into the tap repository
   (`alexsorokoletov/homebrew-tap`, `Formula/chonkmap.rb`).

A build of a tagged commit prints the tag, for example `chonkmap 0.2.0 (bd9be83)`. A Homebrew
build has no git data and prints the Cargo version. Both are the same when step 1 is done.
