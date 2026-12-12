#!/bin/bash
# Builds the release binary and installs it in ~/.local/bin (or $CHONKMAP_BIN_DIR).
# Each run adds 1 to the local build number. For the git hook that runs this script after each
# commit (development only), see scripts/dev-setup.sh and DEVELOPMENT.md.
set -euo pipefail
cd "$(dirname "$0")/.."
dest="${CHONKMAP_BIN_DIR:-$HOME/.local/bin}"
n=$(( $(cat .build-number 2>/dev/null || echo 0) + 1 ))
echo "$n" > .build-number
cargo build --release --quiet
mkdir -p "$dest"
cp target/release/chonkmap "$dest/.chonkmap.new"
mv -f "$dest/.chonkmap.new" "$dest/chonkmap"
"$dest/chonkmap" --version
ln -sf chonkmap "$dest/apfs-du"   # the old name still works
