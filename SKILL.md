---
name: chonkmap
description: Answer disk-space questions on macOS (APFS) with chonkmap, which gives the bytes that really come back when a path is deleted (clones, hard links, sparse, compressed and cloud files counted correctly). Use when the user asks what uses disk space, why the disk is full, what to delete to free space, how much a folder or a set of folders frees, or to find duplicate files on a Mac. Do not use du for these questions on APFS.
---

# chonkmap: disk space on macOS, for agents

`chonkmap` is read-only for your files: it never deletes or changes them. Output is JSON for an agent.
`chonkmap --help` is the full interface. Install: see the README of
https://github.com/alexsorokoletov/chonkmap (check with `chonkmap --version`).

## Rules

1. **Rank by `reclaimable`.** It is the bytes that come back when the item is deleted. Do not
   use `allocated` or `logical` (the `du` numbers) to choose what to delete: clones and hard
   links make them too large. When `exact` is false, the value is a range up to
   `reclaimable_max`; say so.
2. **Several questions: use `batch`.** One scan answers all of them, and no file is written:
   `chonkmap batch ~/proj -- top . -n 10 -- explain build dist -- tree src --depth 1`
3. **No large scans without the user's OK.** Do not run `chonkmap scan /`, `scan ~`, or any scan
   of a full volume or the home folder until the user agrees: it takes minutes and loads the
   machine. Start with a specific directory (`~/Library/Caches`, `~/Downloads`, a project). If
   a query stops with "more than N entries", ask the user before you run
   `chonkmap scan PATH --keep`. Give `--threads 1 --background` when the user is working.
4. **Never delete before you show the numbers.** Show the user each path with its
   `reclaimable` bytes (and `together` for a set), and wait for the user to say what to
   delete. `chonkmap` does not delete; the user or you do it after the OK.
5. **Clean up.** A scan with `--keep` writes `chonkmap-scan-<id>.cache` in the current
   directory. It holds file names. Run `chonkmap clean` in that directory when you are done.

## Commands

- `chonkmap top DIR -n 15`: the largest items below DIR that do not overlap.
- `chonkmap tree DIR --depth 2`: a nested view, largest first.
- `chonkmap explain PATH`: all sizes of one path, and why (`shared_with`, notes).
- `chonkmap explain A B C`: `together` = the bytes that the set frees when all of it is deleted.
- `chonkmap dupes DIR`: files with equal content that are real copies (reads file contents).
- `chonkmap volume`: free space, snapshots, and the gap that a scan cannot explain
  (snapshots hold the blocks of deleted files).
