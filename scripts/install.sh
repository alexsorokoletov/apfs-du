#!/bin/bash
# Builds the release binary and installs it in ~/.local/bin (or $APFS_DU_BIN_DIR).
# Each run adds 1 to the local build number. The git post-commit hook runs this script,
# so the installed binary agrees with the last commit.
set -euo pipefail
cd "$(dirname "$0")/.."
dest="${APFS_DU_BIN_DIR:-$HOME/.local/bin}"
n=$(( $(cat .build-number 2>/dev/null || echo 0) + 1 ))
echo "$n" > .build-number
cargo build --release --quiet
mkdir -p "$dest"
cp target/release/apfs-du "$dest/.apfs-du.new"
mv -f "$dest/.apfs-du.new" "$dest/apfs-du"
git config core.hooksPath .githooks
"$dest/apfs-du" --version
