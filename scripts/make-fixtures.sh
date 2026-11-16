#!/bin/bash
# Builds the APFS fixture image. No sudo. Usage: make-fixtures.sh [--force]
# Image: target/fixtures.sparseimage, mounted at target/fx
set -euo pipefail
cd "$(dirname "$0")/.."
IMG=target/fixtures.sparseimage
MNT=target/fx
mkdir -p target
if [ "${1:-}" = "--force" ]; then
  hdiutil detach "$MNT" -quiet 2>/dev/null || true
  rm -f "$IMG"
fi
if [ -f "$IMG" ]; then
  mount | grep -q "$PWD/$MNT" || hdiutil attach "$IMG" -mountpoint "$MNT" -nobrowse -quiet
  echo "fixtures ready (reused): $MNT"; exit 0
fi
hdiutil create -size 4g -type SPARSE -fs APFS -volname apfsdu-fx "$IMG" -quiet
mkdir -p "$MNT"
hdiutil attach "$IMG" -mountpoint "$MNT" -nobrowse -quiet
R="$MNT/root"; mkdir -p "$R"
rnd() { dd if=/dev/urandom of="$1" bs=1m count="$2" 2>/dev/null; }

# clones: 64 MB base + 10 clones
mkdir "$R/clones"; rnd "$R/clones/base.bin" 64
for i in 1 2 3 4 5 6 7 8 9 10; do cp -c "$R/clones/base.bin" "$R/clones/clone$i.bin"; done

# clone-mod: clone, then overwrite 4 MB of the clone
mkdir "$R/clone-mod"; rnd "$R/clone-mod/a.bin" 16; cp -c "$R/clone-mod/a.bin" "$R/clone-mod/b.bin"
dd if=/dev/urandom of="$R/clone-mod/b.bin" bs=1m count=4 conv=notrunc 2>/dev/null

# xclone: clone pair in two directories
mkdir -p "$R/xclone/dirA" "$R/xclone/dirB"; rnd "$R/xclone/dirA/x.bin" 8
cp -c "$R/xclone/dirA/x.bin" "$R/xclone/dirB/x.bin"; rnd "$R/xclone/dirB/own.bin" 2

# hardlinks: 8 MB file with 4 names, one name in a different directory
mkdir -p "$R/hardlinks/sub"; rnd "$R/hardlinks/h.bin" 8
ln "$R/hardlinks/h.bin" "$R/hardlinks/h2.bin"; ln "$R/hardlinks/h.bin" "$R/hardlinks/h3.bin"
ln "$R/hardlinks/h.bin" "$R/hardlinks/sub/h4.bin"

# sparse: 1 GB logical, 1 MB data
mkdir "$R/sparse"; mkfile -n 1g "$R/sparse/s.bin"
dd if=/dev/urandom of="$R/sparse/s.bin" bs=1m count=1 conv=notrunc 2>/dev/null

# compressed: 8 MB of text, stored with decmpfs compression
mkdir "$R/compressed" target/fx-src 2>/dev/null || true
perl -e 'print "the quick brown fox jumps over the lazy dog\n" x 190650' > target/fx-src/text.txt
ditto --hfsCompression target/fx-src/text.txt "$R/compressed/text.txt"; rm -rf target/fx-src

# plain: nested files and many small files
mkdir -p "$R/plain/a/b/c"; rnd "$R/plain/big.bin" 12; rnd "$R/plain/a/mid.bin" 3; rnd "$R/plain/a/b/c/deep.bin" 1
mkdir "$R/plain/small"; for i in $(seq 1 200); do echo "file $i" > "$R/plain/small/f$i.txt"; done
ln -s big.bin "$R/plain/link-to-big"

sync
echo "fixtures built: $MNT"
