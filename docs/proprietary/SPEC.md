# apfs-du specification

Version: 0.7 (2026-11-17). Status: implemented; see REPORT.md for measured results.

Copyright © 2026 Alex Sorokoletov. All rights reserved.

## 1. Goal

`apfs-du` is a read-only disk space analyzer for macOS APFS. Its users are
coding agents (Claude Code, opencode, Codex).

The one claim:

> For any path, `apfs-du` tells an agent how many bytes come back on delete,
> and it does this faster and with less CPU and memory than `du`, `gdu`,
> `dust`, and `dua`.

The question the tool answers is "what uses the actual space on this disk",
with the APFS rules for space accounting applied.

## 2. Scope

### 2.1 In scope (v1)

- Command-line tool with JSON output.
- macOS on Apple silicon (aarch64), APFS volumes.
- One APFS volume for each scan.
- Read-only operation.

### 2.2 Out of scope (v1)

- MCP server.
- Deletion or any change to scanned files.
- Raw block-device parsing of APFS structures.
- File systems that are not APFS.
- Commands that need `sudo`.

## 3. Size model

On APFS, one file does not have one size. The tool reports three sizes for
each node.

| Size | Meaning |
|---|---|
| `logical` | The byte length of the data that an application reads. |
| `allocated` | The blocks that the file refers to. This agrees with `du`. |
| `reclaimable` | The bytes that become free when the node is deleted. |

The tool must handle these APFS cases correctly:

| Case | Effect |
|---|---|
| Clones (`cp -c`) | Clones share blocks. To delete one clone frees only its private blocks. A set of clones is counted one time. |
| Hard links | A file with many links is counted one time. To delete one link frees nothing while other links stay. |
| Sparse files | `logical` is larger than `allocated`. |
| Compressed files | `logical` is larger than `allocated`. |
| Dataless files (iCloud) | The data is not on the disk. `allocated` is near zero. |
| Directories | `reclaimable` of a directory includes shared blocks when all the owners of those blocks are in the directory. |

The tool also reports space that a tree walk cannot find:

- Local snapshots.
- Purgeable space.
- Other volumes in the same APFS container.
- Paths that the tool could not read ("unscanned"), with the cause.

The tool reconciles its total against the used bytes of the container and
prints the gap that it cannot explain. A silent undercount is a defect.

If the kernel does not supply an exact private size for a file type, the
tool marks the `reclaimable` value of that node as an estimate.

## 4. Agent surface

- Sub-commands: `scan`, `top`, `tree`, `explain <path>...`, `batch`, `dupes`, `diff`, `volume`, `clean`.
- JSON output with a schema version. The order of the output is deterministic.
- Output format (amendment 8): JSON for an agent or a pipe, text for a person in a terminal.
- Limits that control output size: top-N, depth, minimum size.
- A scan cache. Drill-down and diff queries read the cache and do not scan again.
- `--help` is sufficient for an agent to use the tool with no other document.
- Exit codes tell success, partial scan, and failure apart.

## 5. Efficiency requirements

### 5.1 Speed

- Traversal uses `getattrlistbulk`, which returns many entries for each system call.
- Directory reads run in parallel.

### 5.2 Memory

- Directories are full nodes.
- Files below a size cutoff are summed into one "small files" entry for each directory.
- Clone and hard-link tracking stores IDs only for shared files.
- Names are stored one time in a packed buffer.
- The scan cache is a compact binary file. Queries read it through `mmap`.

### 5.3 Cores

- The measure is CPU-seconds (user + system), not only wall time.
- The default thread count is the knee of the measured scaling curve.
- `--background` runs the scan at low QoS on the efficiency cores.
- The work queue does not busy-wait.

### 5.4 SSD

- The tool reads metadata only. It never reads file contents. The one exception is the
  `dupes` command (amendment 19), which the caller must name.
- There is no sort by disk order, because an SSD has no seek penalty.
- The scan writes nothing. The tool writes one cache file only if the caller gives `--keep`
  (amendment 17). The default run has zero writes.
- Test fixtures are small and are built one time, to keep SSD wear low.

### 5.5 "ARM optimized"

The bottleneck is kernel system calls, not vector instructions. The true
claim is: native aarch64 build, bulk attribute calls, thread count tuned to
the performance and efficiency cores, and link-time optimization.

## 6. Verification

Tests are written before the code and fail first (red), then the code makes
them pass (green). No check depends on the opinion of the author.

Fixtures are on an APFS sparse disk image made with `hdiutil`. This needs no
`sudo`. The image is a closed volume, so `df` before and after a delete is an
exact judge. Detach and attach of the image gives a cold cache.

| # | Criterion | Check | Pass condition |
|---|---|---|---|
| V1 | Clones are counted one time | 64 MB file with 10 clones | `reclaimable` ≈ 64 MB, `logical` = 704 MB |
| V2 | The reclaim number is true | Delete on the image, compare the `df` change | Error < 1% |
| V3 | Hard links, sparse, compressed | One fixture for each, with known bytes | Exact to the block size |
| V4 | Agreement with `du` | `du -sk` on fixtures and on `~` | Difference < 0.1% |
| V5 | The full disk is explained | Total + snapshots + unscanned against container used bytes | Gap < 2%, gap printed |
| V6 | Speed | `hyperfine`: warm cache on `~`, cold cache on the image | Faster than the best rival |
| V7 | CPU cost | CPU-seconds for the same runs | ≤ the best rival at equal or better wall time |
| V8 | Memory, scan | `/usr/bin/time -l` on the full Data volume (5.5M inodes) | Peak ≤ 150 MB |
| V9 | Memory, query | `/usr/bin/time -l` on a cache query | Peak ≤ 20 MB |
| V10 | Writes | `fs_usage` during a scan | No write other than the cache; cache ≤ 50 MB |
| V11 | Agent use | A new subagent with `--help` only finds the top 5 reclaimable items | Correct, ≤ 3 calls, < 2k output tokens |
| V12 | Repeatable | CI on an arm64 macOS runner runs the fixture tests | Green |

Rivals for V6 and V7: `du`, `gdu`, `dust`, `dua`.

Known limit: a cold-cache number for the real home directory is not possible
without `sudo purge`. The report must say so.

## 7. Steps

1. **Spike.** Call `getattrlistbulk` and prove which attributes the kernel
   returns (private size, clone ID, link ID, dataless flag). Find which
   snapshot and purgeable numbers are readable without root. The result
   fixes the size model. If private size is not available for some file
   types, stop and report.
2. **Fixtures and red tests.** A script builds the disk image with clone,
   hard-link, sparse, compressed, and nested cases. A synthetic tree of 1M
   empty files is the memory test.
3. **Scanner.** Parallel walk, compact tree, three sizes for each node.
4. **Volume accounting.** Snapshots, purgeable space, other volumes,
   unscanned paths, and the printed gap.
5. **Agent surface.** Sub-commands, scan cache, JSON schema, output limits.
6. **Efficiency.** Profile, tune the thread count, and benchmark. The report
   gives wall time, CPU-seconds, peak memory, and system call count for each
   rival.
7. **Publish.** README, CI, final report.

## 8. Rules for the repository

- Private repository `alexsorokoletov/apfs-du`.
- Documents and reference material go into `docs/<license-type>/`.
- Apple documentation is referred to by link and notes. It is not copied.
- No output of a scan of a real disk goes into the repository, CI, or issues.
  File paths are private data. Fixtures are synthetic.
- CI runs on push to `main` only, because macOS minutes for a private
  repository have a 10x cost.

## 9. Deliverable

- The repository with code, tests, fixtures script, and documents.
- A short report with measured numbers: files for each second, speed ratio
  for each rival, CPU-seconds, peak memory, accuracy for each fixture, and
  the limits of the claim.

## 10. Amendments (version 0.2)

These points changed after the spike and the first real scans. REPORT.md gives the evidence.

1. `reclaimable` does not come from the kernel private size. That value subtracts blocks that
   snapshots hold, and it is slow. The tool reads physical extents and finds shared blocks by
   address. The private size is shown as `frees_now` for one file.
2. Exact values need a scan of a full volume. Other scans can give a range.
3. Files below 128 KiB that can share blocks are not opened by default (`--exact` opens all).
4. Directories below the file cutoff are folded into the parent in the cache. A query for one
   of them is answered with a live read.
5. Default thread count is 2, with a governor and utility priority, after the incident in
   REPORT.md section 6.
6. Added command: `volume`.
7. A small directory gives its sums to the parent and releases its record when the walk
   completes it, not at the end of the scan. The maximum thread count is 32.
8. Output format. The order of the rules is:
   1. `--json`, `--text` or `--format json|text`.
   2. The environment variable `APFS_DU_FORMAT`.
   3. JSON, if an agent runs the tool. The tool looks for these variables: `CLAUDECODE`,
      `CODEX_SANDBOX`, `CODEX_THREAD_ID`, `OPENCODE`, `AI_AGENT`, `AGENT`, `CURSOR_AGENT`,
      `GEMINI_CLI`.
   4. JSON, if the output is not a terminal (a pipe or a file).
   5. Text.
   The text is a view of the JSON result: the same numbers, rounded, in decimal units. The JSON
   path must not become slower or larger because of the text path.
9. Version: `0.1.<commit count> (build <local build number>, <commit hash>)`. The script
   `scripts/install.sh` installs the binary in `~/.local/bin`, and a `post-commit` hook runs it.
10. Scan memory on the full Data volume is measured: 101.6 MB (V8 pass). See REPORT.md section 5.
11. Cache age. `top`, `tree` and `explain` scan the path again when the cache is older than
    60 seconds, and the result says so (`rescanned`). `--max-age` changes the limit (`0` =
    always, `never` = no limit). Two exceptions:
    - A scan of a full volume is not started again, because it is long and loads the machine.
      The result has `stale` with the age.
    - A cache file that the caller names with `--cache` is used as it is, unless the caller
      also gives `--max-age`.
    `scan` tells the time for which queries use the cache (`cache.fresh_for_s`).
12. A query with no scan. If no cache covers the path, `top`, `tree` and `explain` scan the path
    first and say so (`scanned`). `explain` of one file reads only that file. A query never
    starts a scan of a full volume: the caller must run `scan`. `APFS_DU_CACHE_DIR` sets
    another cache directory; the owner and mode checks stay.
13. Tests with agents (Codex, opencode with a DeepSeek model; 12 sessions on a synthetic disk)
    gave these changes. REPORT.md section 8 gives the results.
    - `scan` has no default path. A scan of the full disk must name `/`. A hint in the output
      always names the path to scan.
    - An option that the command does not use is a usage error (exit code 2).
    - `--no-cache` on `top`, `tree` and `explain`: no cache is read or written. The tool scans
      the path and answers from memory. Not for a full volume.
    - Results have `scan_root`. `top` has `notes` when its rows do not add up to the total.
      `explain` has notes for sparse and compressed files, for hard links, and for a directory
      whose children share blocks with each other. `live.ext_flags` is removed.
14. Partner list. The cache has a section with share groups: the nodes that share blocks, and
    the bytes. A file with no record stands for its directory. A group inside one node is not
    stored, and groups with the same nodes are one group. `explain` gives `shared_with` (the
    10 largest partners). Cost: 4 bytes for each member in the scan, plus 16 bytes for each
    group in the cache.
15. `explain PATH1 PATH2 ...` gives `together`: the bytes that the set frees when all of it is
    deleted. This is the sum of the items plus the groups whose owners are all in the set and
    not in one item. A path below another path of the set is not counted two times. A path with
    no record (small file, small directory) is counted with its own value from a live read.
    All paths must be in one scan; the tool does not start a scan for a set. The delete test
    (V2) checks two sets against the real change of free space.
16. Changes after the second round of tests with agents (REPORT.md section 8).
    - Large volume. A query starts no scan of a full volume with more than 500,000 files
      (`APFS_DU_BIG_VOLUME` sets another limit). A smaller volume is scanned as a directory
      is: first scan, scan again when old, and `--no-cache`. This replaces "never a full
      volume" in amendments 11, 12 and 13.
    - Cache choice. Of the scans that cover the path and are not older than `--max-age`, the
      scan with the widest root answers: it knows more partners, so more values are exact.
      If no scan is fresh, the scan with the most specific root is used (and made again).
    - `explain DIR` gives `shared_inside`: the 5 largest groups of items below DIR that share
      blocks only with each other, each with its bytes, the number of items, and 4 paths.
    - A set counts the allocated bytes of a hard-linked file one time (share groups have a
      flag for hard links). The `clone` flag of a hard-linked file is the same from a scan and
      from a live read: set only if the file is also a clone.
    - Text output gives the sizes in notes in the units of the text.
    - Scan counters have new names: `full_clones`, `part_clones`, `part_clones_not_mapped`.
      `--help` explains them.
    - A negative gap does not suggest `--exact` when the scan used `--exact`.
    - The cache format is version 3. A cache of an older version is not used.
    - One name, `rest`, for the bytes of a directory that are not in its listed items. `tree`
      has `rest` with `bytes`, `not_shown`, `not_shown_bytes`, `shared_between_children` and
      `small_files` (`other` and `omitted` are removed). A `rest` row of `top` has
      `shared_between_children`. `top --files` has a last `rest` row for the bytes that are in
      no file row.
    - Scan memory on the full Data volume with the share groups is measured: 116.3 MB peak
      (5.58M entries, 503,000 full clones, 2 threads, 171 s), cache 13.4 MB. V8 passes.
17. No file unless the caller asks. A scan holds the names of directories and of large files,
    also from folders that macOS protects (if the terminal has Full Disk Access). So:
    - `scan`, `top`, `tree` and `explain` write no file by default. A query with no kept scan
      scans the path and answers from memory (`scanned`). This is also true for a set of paths.
    - `--keep` saves the scan in the current directory as `apfs-du-scan-<id>.cache`, mode 600.
      The file is in plain view: the caller sees it as a new file and deletes it. There is no
      central cache directory and no `APFS_DU_CACHE_DIR`. Queries look for kept scans only in
      the current directory, and only at files with that name.
    - `--cache FILE` on `scan` also writes, to the file that the caller names.
    - A query writes only with `--keep`. A kept scan of a directory that is older than
      `--max-age` is made again in memory (`rescanned`, with `saved`).
    - `clean` deletes the kept scans of the current directory. Each run also deletes those
      older than 24 hours (`APFS_DU_CACHE_TTL`, in seconds). Only files named `apfs-du-scan-*`
      are deleted. A file named with `--cache` is not deleted.
    - The scan result gives `cache.path`, `cache.expires_in_s` and a note to delete the file,
      or `cache_hint` when nothing was saved. A query that reads a kept scan gives `kept_scan`.
    - `--no-cache` means: read no kept scan.
    This replaces the automatic cache of amendments 11 and 12. Costs: without `--keep`, each
    query on a large directory is a new scan; a kept scan in a directory that the caller does
    not visit again stays until the caller deletes it; the caller must not commit the file.
18. Changes after the third round of tests with agents (REPORT.md section 8).
    - `batch DIR -- QUERY -- QUERY ...`: one scan of DIR answers many `top`, `tree` and
      `explain` queries. Relative paths are relative to DIR; a path outside DIR is an error.
      The result is `{"command":"batch","results":[...]}` with the usual result of each query.
      Reason: with no kept scan, each single query makes its own scan.
    - `explain FILE` with no scan, for a file that can share blocks: the note says that one
      file alone does not show its partners, and `shared_outside` is null (it was 0, with a
      note about a small file).
    - A file that is a hard link and also a clone: a set counts its allocated bytes one time
      (share group flag `SHARE_ALLOC`; cache version 4).
    - `volume` with no kept scan of the volume root: a small volume is scanned now, in memory,
      for the gap. For a large volume the result has `reconcile_hint`.
    - `gap_causes` gives possible causes, not a fact.
19. `dupes DIR`: files with equal content that do not share blocks. DUPES.md gives the design,
    the costs and the tests. It is the only command that reads file contents. The reads are
    staged (size, 128 KiB of edges, 1 MiB of samples, and the full file only with `--confirm`),
    limited by `--max-read` (default 2 GB), not kept in the file cache of the system, and
    throttled. Clones and hard links are not copies. The command writes no file.
    `wasted` does not count bytes that a hard link or a clone outside DIR holds. `complete` is
    false if a file or a directory could not be read. A resource fork is part of the content.
