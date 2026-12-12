<p align="center"><img src="docs/media/icon-128.png" width="96" alt="chonkmap: a hamster with a loupe"></p>

<h1 align="center">chonkmap</h1>

<p align="center"><b>The disk map for coding agents.</b><br>
What uses the real space on a Mac, and how many bytes really come back when you delete it.</p>

<p align="center">
  <a href="https://github.com/alexsorokoletov/chonkmap/raw/main/docs/media/chonkmap-launch.mp4"><img src="docs/media/chonkmap-demo.gif" width="880" alt="chonkmap launch film: the hamster audits a disk map, finds the real reclaimable bytes, and hands JSON to an agent"></a><br>
  <sub><a href="https://github.com/alexsorokoletov/chonkmap/raw/main/docs/media/chonkmap-launch.mp4">Watch with sound (37 s)</a></sub>
</p>

```
brew install alexsorokoletov/tap/chonkmap
```

Read-only disk space analyzer for macOS APFS, made for coding agents (Claude Code, opencode, Codex).
It tells an agent how many bytes come back when a path is deleted, with the APFS rules applied:
clones, hard links, sparse files, compressed files, dataless (cloud) files, and snapshots.

Rust, native arm64. Output is JSON. The tool never deletes or changes files, and it writes no
file unless you give `--keep`.

chonkmap was called `apfs-du` before version 0.2. The old command name still works, and the
old `APFS_DU_*` environment variables are still read.

## Why not `du`

| Case on APFS | `du` says | True value |
|---|---|---|
| 64 MB file with 10 clones, in one directory | 704 MB | 64 MB come back |
| One clone of that set | 64 MB | 0 bytes come back |
| Directory with 1 of 4 hard-link names | 8 MB | 0 bytes come back |
| Two clones, 4 MB changed in one, both deleted | 32 MB | 20 MB come back |

`chonkmap` reads the physical block addresses of files that can share blocks. Blocks with the same
address are the same blocks. A block comes back only when all its owners are deleted.

## Install

Apple silicon, macOS:

```
brew install alexsorokoletov/tap/chonkmap
```

A prebuilt binary is also attached to each
[GitHub release](https://github.com/alexsorokoletov/chonkmap/releases). Or build from source
(a recent stable Rust):

```
cargo install --path .         # or: ./scripts/install.sh (installs in ~/.local/bin)
```

## Agent skill

`SKILL.md` tells a coding agent when and how to use the tool (rank by `reclaimable`, use
`batch`, no full-volume scan or delete without the user's OK). Add it with
`npx skills add alexsorokoletov/chonkmap`.

## Use

```
chonkmap top ~/Library -n 15    # 15 largest items that do not overlap (scans, answers from memory)
chonkmap scan ~ --keep          # save the scan (24 h): the queries below then answer in milliseconds
chonkmap scan / --keep          # full disk: exact values, minutes of work
chonkmap tree ~/Library --depth 2
chonkmap explain ~/Library/Caches
chonkmap explain build-a build-b   # the bytes that the two free when both are deleted
chonkmap diff                   # what changed between the last two kept scans
chonkmap dupes ~/Downloads      # files with equal content that are real copies (reads file contents)
chonkmap batch ~/proj -- top . -n 5 -- explain a b -- tree src   # many questions, one scan, no file
chonkmap clean                  # delete the kept scans in the current directory
chonkmap volume                 # container, snapshots, and the gap the scan cannot explain
chonkmap --help                 # the full interface; sufficient for an agent
```

With a kept scan (about 13 MB for a 5.6M-entry volume), `top`, `tree`, `explain` and `diff` answer
in milliseconds.

## Sizes

- `reclaimable`: bytes that come back if you delete the item. Use this number.
- `reclaimable_max`: upper limit, when the value is a range.
- `allocated`: the same as `du`.
- `logical`: apparent size.
- `shared_outside`: bytes also used by clones or hard links outside the item.

Values are exact for a scan of a full volume. A scan of one directory cannot see clone partners
outside it, so it can give a range.

## Load on the machine

A large scan loads the kernel file-system locks for all programs. The defaults are careful:
2 threads, utility priority, and a governor that drops to 1 thread when the kernel gets slow.
`--background` uses the efficiency cores. Read the incident note in
[docs/design/REPORT.md](docs/design/REPORT.md) before you use `--threads 4` or more on a
full volume.

## Duplicates

`dupes DIR` finds files with equal content that do not share blocks. It is the only command
that reads file contents. The reads are staged: the size (no read), 128 KiB of each candidate,
then 1 MiB of samples. The result of that is "probable"; `--confirm` reads the full files.
`--max-read` is the read budget (default 2 GB), `--min` the smallest file (default 10 MB).
The reads bypass the file cache of the system and use throttled I/O.
Design and costs: [docs/design/DUPES.md](docs/design/DUPES.md).

## Documents

- [Specification](docs/design/SPEC.md)
- [Report: measured numbers and limits](docs/design/REPORT.md)
- [`dupes`: design and costs](docs/design/DUPES.md)
- [Spike results: what the kernel returns](docs/design/spike-results.md)
- [Apple reference links](docs/apple/README.md)
- [Development: setup, version, tests, release](DEVELOPMENT.md)

Copyright © 2026 Alex Sorokoletov. [MIT License](LICENSE).

## Output format

JSON when an agent or a pipe reads the output; text when a person runs the tool in a terminal.
Force one with `--json`, `--text`, `--format json|text` or `CHONKMAP_FORMAT`.

## Kept scans (the cache)

A scan holds the names of your directories and of your large files. That is private data, so
the default is: no file. `top`, `tree` and `explain` scan the path and answer from memory.

`--keep` saves the scan in the current directory as `chonkmap-scan-<id>.cache` (owner only). The
file is in plain view on purpose: you, or the agent that made it, see it as a new file and delete
it. `chonkmap clean` deletes the kept scans of the current directory. A run of the tool in that
directory also deletes kept scans older than 24 hours (`CHONKMAP_CACHE_TTL` sets seconds).
Queries find a kept scan only from the directory that holds it. The tool has no central cache
directory. Do not commit the file: it holds the names of your files.
A query writes only with `--keep`. A file that you name with `--cache FILE` is yours: the tool
does not delete it.

## Cache age

`top`, `tree` and `explain` read a kept scan that covers the path. If it is older than 60 seconds
they scan the path again, answer from memory, and say so. They write the new scan only with
`--keep`. `--max-age 5m`, `--max-age 0` or `--max-age never` change
the limit. A scan of a full volume is not started again automatically: you get a warning with
the age.
If no kept scan covers the path, a query scans it first. A query never starts a scan of a large full
volume (more than 500,000 files; `CHONKMAP_BIG_VOLUME` sets another limit): run `chonkmap scan /`
for that. A scan that a query starts also stops after 500,000 entries (the same limit), with an
error: for a large directory such as the home folder, run `chonkmap scan ~ --keep` first. A small volume (a disk image, a USB stick) is scanned as a directory is. `scan` has
no default path.
If fresh scans overlap, the scan with the widest root answers, because it knows more partners
of shared blocks. If no scan is fresh, the scan with the most specific root is made again.
`--no-cache` on a query reads no kept scan: it scans the path and answers from memory.

## Shared blocks

`explain PATH` lists the items that use the same blocks (`shared_with`). `explain PATH1 PATH2 ...`
gives the bytes that the set frees when all of it is deleted (`together`). `explain DIR` also
lists the groups of items below DIR that share blocks with each other (`shared_inside`): a group
frees its bytes when all its items are deleted. The cache holds one
record for each group of items that share blocks; a full disk with 500,000 clone files adds a
few megabytes.
