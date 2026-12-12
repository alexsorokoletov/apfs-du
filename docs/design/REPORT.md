# chonkmap report

Date: 2026-11-16. Machine: MacBook Pro, Apple M1 Max (8 performance + 2 efficiency cores), macOS 27.2.1,
APFS Data volume with FileVault, 789 GB used, 2 Time Machine local snapshots.

Copyright © 2026 Alex Sorokoletov. MIT License.

## 1. Result against the specification

| # | Criterion | Result | Status |
|---|---|---|---|
| V1 | Clones counted one time | 64 MB + 10 clones: reclaimable 64 MB, logical 704 MB | Pass |
| V2 | Reclaim number is true | 11 delete cases; worst error 0.55% on cases above 1 MB | Pass |
| V3 | Hard links, sparse, compressed | Exact to the block size | Pass |
| V4 | Agreement with `du` | 11 directories, difference 0 | Pass |
| V5 | Full disk explained | Fixture volume: gap 0.09%. Real volume: gap 4.28% (33.8 GB) | Pass on fixture, fail on real disk |
| V6 | Faster than the best rival | 4 threads: 3.32 s; `dua`: 3.21 s. Default 2 threads: 5.2 s | Fail |
| V7 | CPU cost not above the best rival | 12.8 CPU-s; `dua` 25.2 CPU-s | Pass for CPU, wall time is not equal |
| V8 | Scan memory ≤ 150 MB (5.5M inodes) | 101.6 MB measured on the full Data volume (fourth layout, section 5) | Pass |
| V9 | Query memory ≤ 20 MB | 1.8 MB | Pass |
| V10 | No write other than the cache; cache ≤ 50 MB | Cache 11.5 MB. `fs_usage` check needs root | Cache pass; write trace not measured |
| V11 | Agent use with `--help` only | Codex and opencode2: correct, 3 calls, about 1,300 output tokens | Pass |
| V12 | CI | GitHub Actions, arm64 macOS runner: fixture tests and delete test pass | Pass |

## 2. Accuracy

Delete test (`tests/delete.rs`): the tool predicts the reclaim for a path, the test deletes the path,
and `df` on the closed disk image gives the real change.

| Case | Predicted | Real | Error |
|---|---|---|---|
| One clone of five | 0 | 0 | 0 |
| Plain directory | 6,701,056 | 6,737,920 | 0.55% |
| One of two hard-link names | 0 | 0 | 0 |
| The last hard-link name | 4,194,304 | 4,194,304 | 0 |
| All clones together | 4,194,304 | 4,194,304 | 0 |
| Clone with a partner in a different directory | 0 | 4,096 | 4 KiB |
| The last owner after that | 6,291,456 | 6,291,456 | 0 |
| Sparse file | 1,064,960 | 1,064,960 | 0 |
| Compressed file | 73,728 | 73,728 | 0 |
| Changed clone, one side | 2,097,152 | 2,105,344 | 0.39% |
| Changed clone, the last owner | 8,388,608 | 8,388,608 | 0 |

The small errors are file system metadata (directory records, extent records).

Real Data volume (one scan): 5,492,799 entries, 730,949 directories. The scan found
753.4 to 754.7 GB that files own. The volume uses 789.35 GB. The gap is 33.8 GB (4.28%).
Known causes: 2 snapshots, 183 directories that only root can read, file system metadata.
The tool prints this gap; it does not hide it.

## 3. Findings about APFS that changed the design

1. `ATTR_CMNEXT_PRIVATESIZE` subtracts blocks that a snapshot holds. On a Mac with Time Machine,
   old files report 0. It tells "bytes that come back at once", not "bytes this file owns".
   The tool shows it as `frees_now` in `explain FILE`.
2. That attribute is also slow in a bulk read, and it increases lock contention.
3. `fcntl(F_LOG2PHYS_EXT)` gives physical block addresses with no root and no content read.
   Equal addresses are shared blocks. This makes changed clones exact.
4. To open a file costs a kernel vnode. The kernel holds 263,168 vnodes on this machine. For this
   reason only files of 128 KiB and larger that can share blocks are opened (`--exact` opens all).
5. The clone flag stays on a file after its partner is deleted. Large media libraries are an
   example: most of their bytes looked "possibly shared" before the extent read, and are owned by one file.

## 4. Speed

Directory with 1,329,168 entries, warm cache, `hyperfine`, 5 runs each, chonkmap at 4 threads:

| Tool | Wall | CPU (user + system) | Memory |
|---|---|---|---|
| chonkmap, 4 threads | 3.32 s | 12.8 s | 84 MB |
| dua | 3.21 s | 25.2 s | 23 MB |
| dust | 6.65 s | n/a | 511 MB |
| du | 17.35 s | 16.9 s | 5 MB |

The memory value for chonkmap is from the layout before the last memory change.

Thread scaling, same directory (two passes, values agree to 2%):

| Threads | 1 | 2 | 3 | 4 | 6 | 8 | 10 |
|---|---|---|---|---|---|---|---|
| Wall, s | 9.4 | 5.2 | 4.0 | 3.5 | 3.8 | 4.0 | 4.4 |
| CPU, s | 9.2 | 10.2 | 11.7 | 13.3 | 21.6 | 29.8 | 38.6 |

Above 4 threads the kernel locks give no more speed. The default is 2 threads (see section 6).

True wording of the speed claim: "equal to the fastest tool (within 4%) at 4 threads, with about
half its CPU time; 5 times faster than `du`. The default of 2 threads is 1.6 times slower than
`dua` and uses 40% of its CPU time."

"ARM optimized" means: native arm64 build, bulk attribute calls, link-time optimization, and
a thread count from measurement. The limit is kernel time (user time is 2% of the total).
Vector instructions do not help here.

Things that were measured and gave nothing: a larger read buffer, `openat` relative to the parent,
`FSOPT_NOINMEMUPDATE`, more than 4 threads.

## 5. Memory and writes

- Query: 1.8 MB peak, near 0 s, from a cache that is mapped into memory.
- Cache: 11.5 MB for the full volume. Directories smaller than 1 MiB are folded into their
  parent; a question about one of them gets a live answer.
- Scan: 293 MB with the first layout, 176 MB with the second. The third layout (smaller records,
  no large name buffers) is not measured on the full volume, because of the incident in section 6.
- Estimate for the third layout (not a full-volume measurement): the fixed cost is 4.5 MB. A
  synthetic tree of 220,201 directories uses 20.0 MB, which is 71 bytes for each directory
  (56-byte record + name + 8 bytes of work arrays). A real folder with longer names uses 91 bytes.
  The full volume had 813,267 records, so the tree part is 60 to 75 MB. The records for clones
  and extents are not known for the full volume. Estimated peak: 85 to 110 MB.
- That layout was not ideal. The cache keeps 133,497 of the 813,267 records. The other 84%
  were small directories that the scan held until the end and then folded into the parent.
- Fourth layout: when the walk completes a directory, its sums go to the parent. If the
  directory is below the cutoff, and has no unreadable entry and no clone or hard-link record
  below it, its record is released at once. The cache body is byte-identical to the third
  layout on three system folders. Peak memory, 2 threads (fixed cost 4.5 MB):

  | Folder | Entries | Third layout | Fourth layout |
  |---|---|---|---|
  | Real folder A | 658,934 | 9.6 MB | 4.7 MB |
  | Real folder B | 316,308 | 11.4 MB | 6.9 MB |
  | Synthetic, 70,100 small directories | 80,100 | 9.4 MB | 4.5 MB |

  `tests/memory.rs` is the guard: at most 16 bytes for each small directory (measured 0 to 4).
  The estimate for the full volume was 25 to 45 MB. The estimate was wrong.
- Full Data volume, measured with the fourth layout (1 thread, `--background`, machine idle):
  5,515,845 entries, 738,195 directories, 127.7 s, 57.2 CPU-seconds, peak memory 101.6 MB,
  cache 12.1 MB, 0 governor back-offs, gap 4.46%. The machine stayed responsive.
  The memory is larger than the estimate because of the sharing records, which the test folders
  have few of (hundreds of thousands of clone files, hard-link names and extents on the full volume). A directory with a
  clone or hard-link record below it keeps its record until the end.
- Text output (for a person in a terminal) is made from the JSON result. Cost on a cache of
  316,308 entries: a default `top` uses 2.4 MB as JSON and 2.5 MB as text, both near 0 s. An
  extreme query (`tree --depth 12 -n 1000`, 829 kB of JSON) uses 4.5 MB as JSON and 10.4 MB as
  text, 0.01 s. The JSON path does not parse anything. The binary grew from 571 kB to 654 kB.
- The scan reads metadata and block addresses only. At the time of this report it wrote one
  cache file (owner-only, in `~/Library/Caches/chonkmap/`), and `--no-cache` wrote nothing.
  Note (later change): the tool now writes no file unless the caller gives `--keep`. A kept
  scan goes into the current directory as `chonkmap-scan-<id>.cache`. See the README.

## 6. Incident: kernel panic during tests

On 2026-11-16 at 01:12 the Mac had a kernel panic: "userspace watchdog timeout: no successful
checkins from WindowServer in 120 seconds". At that time a test ran two full-volume scans, one
after the other, with 4 threads. The first of them took 135 s with 125 s of kernel time; a normal
run is 27 s. Memory was not exhausted (about 19 GB free).

Probable cause, not proven: the scan loaded the kernel file-system locks and the vnode cache
(730k directories against a limit of 263k vnodes), and WindowServer could not do its own file work.
A kernel trace needs root, which was not available.

Changes after the incident:
- Default 2 threads (was 4).
- Scan threads run at utility priority; `--background` uses the efficiency cores.
- A governor measures the wall time for each entry. If it is 10 times the best value and above
  50 microseconds, only one thread continues until the time is good again. The scan output shows
  `backoffs`.
- No full-volume scan was run after the incident. One guarded run is planned with the owner.

## 7. Limits

- Exact values need a scan of a full volume. A scan of a directory gives a range for files that
  can share blocks with files outside it.
- Files below 128 KiB that can share blocks are not mapped by default; they go into the range
  (about 1.3 GB of 789 GB on this disk). `--exact` maps them.
- A file that shares fewer blocks than 128 KiB with a small clone set can be counted too high
  by that amount.
- Space that snapshots hold is not assigned to snapshots one by one (needs root). The volume
  command prints the total gap.
- Directories that only root can read are listed as unscanned.
- Purgeable space is not reported as its own number.
- No cold-cache benchmark of the real disk (needs `sudo purge`).
- One APFS volume for each scan. Mount points of other volumes are listed and not entered.
- Dataless (cloud) directories are not entered, because a listing can start a download.
- Not measured: a write trace with `fs_usage`; memory of a full-volume scan with the share
  groups of amendment 14 (the two directory scans in section 8 grew by 0.05 MB and 0.4 MB).
- `explain` of a set does not find real duplicate copies (same content, different blocks).
  That needs a read of file contents, which this tool does not do.

## 8. Tests with agents

Two agents got six questions each about a synthetic disk (`scripts/make-devbox.sh`). They had
only `chonkmap --help`. Each one had to give an answer, its commands, and its opinion of the tool.

First round (version 0.1.21):

| | Codex | opencode, DeepSeek model |
|---|---|---|
| Correct answers | 6 of 6 | 6 of 6 |
| Commands for each question | 6 to 15 | 8 to 38 |
| Time for each question | 55 to 171 s | 79 to 273 s |

Findings, and what changed (SPEC.md amendments 13 to 15):

- The hint of the stale warning said "Run: chonkmap scan". That command scanned the full disk.
  Now the hint names the path, and `scan` has no default path.
- Two clone directories each showed 0 reclaimable bytes, and nothing told that the two together
  free 84 MB. Now `explain` lists the partners, and `explain A B` gives the value of the set.
- The agents ran one `explain` for each file, then `ls -li` and `stat`, to find the partners.
- `--no-cache` on a query was accepted and ignored. Now it works, and an option that a command
  does not use is an error.
- `explain` gave no note for a sparse file. `top --files` and `top --by allocated` gave rows
  that did not add up to the total, with no reason. Now each case has a note.
- Fields with no description in the help (`flags`, `live`, `other`, `rest`) are described.

Second round (version 0.1.22, the same questions):

| | Codex | opencode, DeepSeek model |
|---|---|---|
| Correct answers | 6 of 6 | 6 of 6 |
| Commands for each question | 4 to 18 | 14 to 38 |
| Time for each question | 35 to 132 s | 99 to 486 s |

The agents used `explain A B` and `shared_with`, but the number of commands did not go down.
The causes, and what changed (SPEC.md amendment 16):

- Codex gave `--no-cache` to each command. The test disk is a full volume, and a query
  refused to scan a full volume, so Codex scanned each directory. Now only a volume with more
  than 500,000 files is refused.
- A scan of a subdirectory hid a fresh scan of the volume. The partners outside the
  subdirectory were lost and the values became ranges. Now the widest fresh scan answers.
- Caches of round 1 were still there and had no share data: `explain A B` answered
  "0 bytes, exact". The cache format has a version check for this now.
- `explain DIR` gave the bytes that its items share with each other, but not the items. Now
  it lists the groups (`shared_inside`).
- Smaller points: allocated bytes of a set with hard links, the `clone` flag of a hard link,
  raw bytes in the notes of the text output, scan counters with no description, and a hint
  for `--exact` after a scan with `--exact`.

`other` and `omitted` of `tree` are now `rest`, the same name as in `top`, with its parts.

Not changed: a finder for files with equal content (it
must read file contents, which section 5.4 of the specification does not permit).

Third round (version 0.1.28: `--keep`, no file by default, `rest`, `shared_inside`):

| | Codex | opencode, DeepSeek model |
|---|---|---|
| Correct answers | 6 of 6 | 6 of 6 |
| Commands for each question | 3 to 9 | 10 to 40 |
| Commands in total (round 1, 2, 3) | 56, 63, 37 | 111, 160, 105 |
| Time for each question | 43 to 124 s | 89 to 464 s |

Findings, and what changed (SPEC.md amendment 18):

- With no kept scan, each query made its own scan. Now `batch` answers many queries with one.
- `explain` of one 100 MB clone with no scan blamed "one small file". The note is correct now.
- A file that is a hard link and a clone was counted two times in the allocated bytes of a set.
- `volume` with no kept scan gave no gap and no reason.
- `gap_causes` gave one cause as a fact.
- One agent hashed all files to find duplicates (40 commands). The `dupes` command is the
  answer (DUPES.md).

Two defects in the size model were found when the test disk was made, before the agents ran:
a hard-linked file that is also a clone was counted two times, and a cache of one volume
answered for a volume mounted below it. Both have tests.
