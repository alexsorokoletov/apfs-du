# `dupes`: design proposal

Status: built (2026-11-17), but for the store of hashes (section 2, "Repeat runs"). That
store is a file, and the tool writes no file unless the caller gives `--keep`. It is open
if `dupes --keep` must save the hashes.

Copyright © 2026 Alex Sorokoletov. All rights reserved.

## 1. Goal

Find files with equal content that do not share blocks, and tell how many bytes come back
if all copies but one are deleted (or replaced by clones).

`dupes` is the only command that reads file contents. SPEC.md section 5.4 ("the tool never
reads file contents") stays true for all other commands. The caller must name the command;
no other command starts it.

## 2. Rules for reads

Reads do not wear an SSD: wear comes from writes (program and erase cycles). The costs of
reads are time, energy, load on other programs, and the file cache of the system. The
design limits each one.

| Cost | Limit |
|---|---|
| Bytes read | Staged: the cheap stages remove most candidates. A budget (`--max-read`, default 2G) stops the run; the result says what was not checked. |
| File cache of the system | `F_NOCACHE` on each file: the data that `dupes` reads does not push the data of other programs out of memory. |
| Load on other programs | Utility priority and throttled I/O (`setiopolicy_np`, `IOPOL_THROTTLE`). One reader thread by default. |
| Repeat runs | A hash is kept with the file ID, size and change time. A file that did not change is not read again. |
| Writes | One small file of hashes (40 bytes for each hashed file). No other write. |
| Memory | 40 bytes for each candidate, one 1 MiB buffer for each thread. |

## 3. Algorithm

```
dupes(DIR, min_size = 10M, max_read = 2G, confirm = false):

  # Stage 0: candidates. Metadata only.
  files = records of the scan cache below DIR (or one walk, if there is no fresh scan)
  keep regular files with logical size >= min_size
  drop dataless (cloud) files: a read would download them
  group by logical size; drop groups of one

  # Stage 1: blocks that are shared already. No content read.
  in each group: files with the same file ID (hard links) or the same
                 physical extents (clones) count as one file

  # Stage 2: edges. 128 KiB for each file.
  key = hash(first 64 KiB + last 64 KiB)
  split each group by key; drop groups of one

  # Stage 3: samples. 1 MiB for each file.
  key = hash(16 blocks of 64 KiB at fixed offsets spread over the file)
  split each group by key; drop groups of one
  -> result "probable"

  # Stage 4: proof. Only with --confirm. Reads the full file.
  key = hash(full content), streamed
  split each group by key; drop groups of one
  -> result "confirmed"

  each stage stops when the read budget is used; groups not checked are reported as such
  output: groups, largest wasted bytes first; wasted = allocated * (copies - 1)
```

Sparse files: holes are skipped with `SEEK_DATA`, so a hole costs no read.

Hash: BLAKE3, 128 bits kept. Two different files with the same 128-bit hash are not a
practical risk.

## 4. Cost

n = files walked, c = candidates after stage 1, d = bytes of files that are real duplicates.

| Stage | Time | Bytes read |
|---|---|---|
| 0, 1 | O(n) walk (0 with a scan cache), O(c log c) sort | 0 |
| 2 | O(c) | c × 128 KiB |
| 3 | O(c) | at most c × 1 MiB |
| 4 (`--confirm`) | O(d) | about d: only files that passed stage 3 |

Space: O(c).

Measured on a 5.6M-entry volume (counts from a scan cache, minimum size 10 MB): 5,299 files,
786 candidates. Stage 2 reads 0.1 GB, stage 3 at most 0.8 GB. A full read of all candidates
would be 39.5 GB; the staged design reads that much only if all candidates are real
duplicates and the caller gives `--confirm` and a larger budget.

## 5. Output (JSON)

```
{"schema":1,"command":"dupes","path":"...","min_size":10485760,
 "read_bytes":912345678,"read_budget":2147483648,"complete":true,
 "wasted":123456789,
 "groups":[{"size":104857600,"copies":3,"wasted":209715200,"certainty":"probable",
            "paths":["...","...","..."]}],
 "not_checked":{"groups":0,"bytes":0},
 "notes":["probable: the size and 17 samples are equal. --confirm reads the full files."]}
```

## 6. Limits

- `probable` can be wrong for two files that differ only between the samples (for example
  two disk images with one changed block). `--confirm` removes this risk.
- Files below `--min-file` of the scan have no record: with a minimum size below that value,
  `dupes` walks the directory again.
- The tool stays read-only. It reports duplicates; it does not replace them with clones.

## 7. Tests (written first)

| Case | Pass condition |
|---|---|
| Two equal 12 MB files, not clones | One group, `wasted` = 12 MB |
| A file and its clone | Not a group (stage 1) |
| Same size, different content | Not a group; read bytes ≤ 128 KiB for each file |
| Same size, same edges, one changed block in the middle | `probable` without `--confirm`; no group with `--confirm` |
| Budget of 1 MiB | `complete: false`, `not_checked` is not empty |
| Second run, no change | `read_bytes` = 0 (not built) |
| `fs_usage` during a run | No write other than the hash file |

## 8. Changes after the code review (2026-11-17)

A review of the first version (Codex) found five defects. Each one has a test now.

| Defect | Change |
|---|---|
| A compressed file was hashed as zeros with `--confirm` (false "confirmed") | Holes are skipped only for a file that the scan marks as sparse and not compressed |
| `wasted` counted blocks that the copies share (a clone with one changed block) | `wasted` = blocks of all copies, less the shared blocks, less one copy |
| With a kept scan of a parent, a path outside DIR was read and shown | The file that stands for a set of clones is one below DIR |
| Sparse and compressed files were not candidates | The scan keeps a record for a file whose logical size reaches `--min-file` (cache version 5) |
| A file that could not be read was dropped with no sign | `not_checked.files_not_read`, and `complete` is false |

Measured (M1 Max, one thread): memory 2.4 MB peak for the test disks. The hash runs at
1.7 GB for each second (8 GiB of holes of two sparse files in 4.9 s CPU, no I/O). The read
buffer is 64 KiB; it grows to 1 MiB only for a full read. The scan with the new record rule
uses the same memory and time on a real folder (5.8 MB, 1.3 s) as before.

Known cost: the holes of a sparse file are hashed as zeros, which uses CPU but no I/O. To
hash only the map of the holes is faster, but two equal files with different holes would
then not be found.

## 9. Changes after the second code review (2026-11-17)

Four more defects. Each one has a test now (16 tests).

| Defect | Change |
|---|---|
| `wasted` counted copies that have a hard link or a clone outside DIR (to delete them frees nothing) | The bytes that owners outside DIR (or outside the scan) hold are not counted. The copy that stays is the one that frees the smallest number of bytes. A note tells the reader |
| A directory that the scan could not read gave `complete: true` | `not_checked.dirs_not_read`, and `complete` is false |
| A file with a resource fork was rejected as changed (the scan size is data fork and resource fork together) | The data fork is hashed with its length. The resource fork is read in full with the edges |
| A directory that is not in the kept scan gave an empty result | The directory is scanned in memory (`scanned` in the result) |

Measured on the full disk (5.7M entries, from a kept scan, default options): 8,503 files of
10 MB or more, 1,380 candidates, 1.08 GB read, 4.5 s, 2.1 MB memory footprint, 332 groups.
The full scan with the record rule of section 8: 111 MB peak (116 MB before), cache 13.9 MB
(13.4 MB before, with 2% more entries).
