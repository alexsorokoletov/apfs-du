#!/bin/bash
# Builds a synthetic "developer disk" on an APFS disk image, for agent tests of chonkmap.
# No private data: all files are generated. No sudo.
set -euo pipefail
cd "$(dirname "$0")/.."
img=target/devbox.sparseimage; mnt=target/devbox
hdiutil detach "$mnt" -quiet 2>/dev/null || true
[ -f "$img" ] && mv "$img" "$img.old.$$"
mkdir -p "$mnt"
hdiutil create -size 2g -fs APFS -type SPARSE -volname devbox target/devbox -quiet
hdiutil attach "$img" -mountpoint "$mnt" -nobrowse -quiet
gen() { perl -e 'my ($f,$mb)=@ARGV; open(my $o,">",$f) or die; my $s=int(rand(1e9)); for my $i (1..$mb){ my $b=""; $b.=pack("L",($s=($s*1103515245+12345)&0xffffffff)) for 1..262144; print $o $b } close $o' "$1" "$2"; }
cd "$mnt"
mkdir -p projects/app-a/node_modules projects/app-a/build projects/app-a/src caches/DerivedData media/backup vm logs downloads
# A project: many small files, a build folder.
perl -e 'for my $p (0..149){ mkdir "projects/app-a/node_modules/pkg$p"; for my $f (0..19){ open(my $o,">","projects/app-a/node_modules/pkg$p/f$f.js"); print $o "x" x 9000; close $o } }'
gen projects/app-a/build/bundle.bin 40
gen projects/app-a/src/assets.bin 5
# A copy of the project made with clones: large in du, almost free on disk.
cp -Rc projects/app-a projects/app-b
# A build cache.
gen caches/DerivedData/index.db 80
gen caches/DerivedData/objects.pack 45
# Media: a file, a clone of it, a hard link to it.
gen media/video.mov 100
cp -c media/video.mov media/backup/video-copy.mov
ln media/video.mov media/video-hardlink.mov
# A virtual machine disk: 5 GB apparent size, 20 MB on disk.
gen vm/disk.img 20
perl -e 'open(my $o,"+<","vm/disk.img"); truncate($o, 5*1024*1024*1024); close $o'
# Logs.
for i in 1 2 3 4 5 6 7 8; do gen "logs/server-$i.log" 3; done
# Downloads: one file, and a real second copy (not a clone).
gen downloads/installer.dmg 60
cat downloads/installer.dmg > "downloads/installer (1).dmg"
sync
df -k . | tail -1
