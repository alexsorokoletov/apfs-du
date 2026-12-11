# Development

## Setup

```
./scripts/dev-setup.sh         # optional: sets the git hooks path to .githooks, installs the binary
```

The script sets `core.hooksPath` of this clone to `.githooks`. After that, each commit builds and
installs the new binary (the `post-commit` hook runs `scripts/install.sh` in the background; log
in `target/install.log`). Undo: `git config --unset core.hooksPath`.

`./scripts/install.sh` alone builds the release binary and installs it in `~/.local/bin`
(`APFS_DU_BIN_DIR` sets another directory). It does not change the git configuration.

## Version

`apfs-du --version` prints, for example, `apfs-du 0.1.14 (build 3, bd9be83)`:

- `14`: the number of commits. It goes up with each commit.
- `build 3`: a local build number. It goes up with each run of the install script.
- `bd9be83`: the commit. `-dirty` is added when the build had changes that were not committed.

`build.rs` makes this string from git. A build with no git data of this repository (a source
tarball, a Homebrew build) prints the Cargo version, for example `apfs-du 0.1.0 (build 0, nogit)`.

## Tests

Do not run a scan of the full volume, `/` or the home folder in a test. The tests use synthetic
APFS disk images (no sudo) and small directories in `target/`. For a manual run on a real
directory, use `--threads 1 --background`. See the incident note in
[docs/design/REPORT.md](docs/design/REPORT.md).

```
./scripts/make-fixtures.sh                          # APFS disk image with clone, hard-link, sparse, compressed cases
cargo test --bin apfs-du                            # unit tests
cargo test --test fixtures                          # expected numbers come from the fixture definition and from du
cargo test --test dupes                             # files with equal content
cargo test --test delete -- --nocapture             # predicts the reclaim, deletes, compares with the real free-space change
cargo test --release --test memory -- --nocapture   # small directories hold no scan memory
./scripts/bench.sh DIR                              # compare with du, GNU du, dust, dua
./scripts/make-devbox.sh                            # synthetic developer disk for agent tests
```

CI (`.github/workflows/test.yml`) runs the same suites on `macos-15` for each pull request and
each push to `main`.
