# Spike results: getattrlistbulk on APFS

Date: 2026-11-15. macOS 27.2.1, Apple M1 Max. No root.

Call: `getattrlistbulk` with `FSOPT_ATTR_CMN_EXTENDED`. All attributes below were returned.

| Fixture | allocated | PRIVATESIZE | CLONEID | CLONE_REFCNT | EXT_FLAGS | Link count |
|---|---|---|---|---|---|---|
| 64 MB file, one of 11 clones | 64 MB | 0 | same for all 11 | 11 | 0x43 | 1 |
| 16 MB clone pair, 4 MB changed in one | 16 MB | 4 MB (each) | different | 1 | 0x03 | 1 |
| 8 MB file with 4 hard links | 8 MB | 8 MB | same | 1 | 0x02 | 4 |
| Sparse, 1 GB logical | 1.06 MB | 1.06 MB | own | 1 | 0x12 | 1 |
| Compressed (decmpfs), 8 MB logical | 73,728 | 0 | own | 0 | 0x00 | 1 |

EXT_FLAGS bits: 0x01 may share blocks, 0x02 no extended attributes, 0x10 sparse, 0x40 shares all blocks.

## Conclusions

1. `PRIVATESIZE` is the bytes that become free when one file is deleted, for files that share blocks.
2. A clone group is exact: all members have one `CLONEID`, and `CLONE_REFCNT` gives the member count.
3. A hard-link group is exact: all names have one file ID, and the link count gives the name count.
4. Limit: after a clone is changed, it gets a new `CLONEID` with reference count 1. The blocks that it
   continues to share cannot be assigned to a group. For these files the tool reports a range:
   `reclaimable` (minimum) to `reclaimable_max`.
5. Limit: `PRIVATESIZE` is 0 for compressed files. The tool uses the allocated size when the
   "may share blocks" bit is not set.
6. Directories report an allocated size of 0, the same as `du`.
