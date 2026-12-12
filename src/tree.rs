//! The scan result (tree) and its cache file.
use std::io::Write;
use std::os::fd::AsRawFd;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Unread { pub id: u32, pub errno: i32 }

pub const F_DIR: u16 = 1;
pub const F_FILE: u16 = 2;
pub const F_UNREADABLE: u16 = 4;
pub const F_OTHER_VOLUME: u16 = 8;
pub const F_DATALESS: u16 = 16;
pub const F_COMPRESSED: u16 = 32;
pub const F_CLONE: u16 = 64;
pub const F_HARDLINK: u16 = 128;
pub const F_SPARSE: u16 = 256;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Node {
    pub logical: u64,
    pub alloc: u64,
    pub reclaim: u64,
    pub uncertain: u64,
    pub shared_out: u64,
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    pub name_off: u32,
    pub files: u32,
    pub name_len: u16,
    pub flags: u16,
}

const MAGIC: [u8; 8] = *b"APFSDU01";
pub const HEADER_VOLUME_ROOT: u32 = 1;
/// The scan read the block addresses of all files that can share blocks (`--exact`).
pub const HEADER_EXACT: u32 = 2;
/// Share group: the bytes are only possibly free (a scan of a part of a volume).
pub const SHARE_SOFT: u32 = 1;
/// Share group: some owners of the blocks are not in the scan.
pub const SHARE_MISSING: u32 = 2;
/// Share group: the names of one hard-linked file. `allocated` counts the file for each name.
pub const SHARE_HARD: u32 = 4;
/// Share group: the bytes are the allocated size of one hard-linked file, for the sum of
/// `allocated` only. They are not bytes that the group frees (the file is also a clone).
pub const SHARE_ALLOC: u32 = 8;
/// A group with one of these flags does not free its bytes when its nodes are deleted.
pub const SHARE_NOT_FREE: u32 = SHARE_MISSING | SHARE_SOFT | SHARE_ALLOC;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    pub magic: [u8; 8],
    pub version: u32,
    pub node_count: u32,
    pub names_len: u64,
    pub unscanned_count: u32,
    pub root_len: u32,
    pub mount_len: u32,
    pub threads: u32,
    pub scanned_at: u64,
    pub elapsed_us: u64,
    pub entries: u64,
    pub dirs: u64,
    pub vol_size: u64,
    pub vol_free: u64,
    pub vol_used: u64,
    pub snapshots: i32,
    pub flags: u32,
    pub min_file: u64,
    pub skipped_other: u32,
    pub skipped_dataless: u32,
    /// Length of the share section, in 32-bit words.
    pub share_words: u32,
    pub pad: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<Header>() == 128 && std::mem::size_of::<Node>() == 64);

/// Read-only view of a scan. The data is in memory or in a mapped cache file.
pub struct Tree<'a> {
    pub hdr: Header,
    pub nodes: &'a [Node],
    pub unscanned: &'a [Unread],
    /// Groups of nodes that share blocks. One group: node count, flags (SHARE_*), bytes (low
    /// word, high word), then the node IDs in ascending order.
    pub share: &'a [u32],
    pub names: &'a [u8],
    pub root: &'a [u8],
    pub mount: &'a [u8],
}

fn bytes_of<T>(s: &[T]) -> &[u8] { unsafe { std::slice::from_raw_parts(s.as_ptr() as *const u8, std::mem::size_of_val(s)) } }

impl<'a> Tree<'a> {
    pub fn name(&self, i: u32) -> &'a [u8] {
        let n = &self.nodes[i as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }
    pub fn children(&self, i: u32) -> std::ops::Range<u32> {
        let n = &self.nodes[i as usize];
        n.first_child..n.first_child + n.child_count
    }
    /// Path of node `i` relative to node `base` (empty for `base`).
    pub fn rel_path(&self, i: u32, base: u32) -> String {
        let mut parts: Vec<&[u8]> = Vec::new();
        let mut c = i;
        while c != base && c != u32::MAX { parts.push(self.name(c)); c = self.nodes[c as usize].parent; }
        let mut s = Vec::new();
        for p in parts.iter().rev() { if !s.is_empty() { s.push(b'/'); } s.extend_from_slice(p); }
        String::from_utf8_lossy(&s).into_owned()
    }
    pub fn abs_path(&self, i: u32) -> String {
        let rel = self.rel_path(i, 0);
        let root = String::from_utf8_lossy(self.root);
        if rel.is_empty() { root.into_owned() } else if root.ends_with('/') { format!("{root}{rel}") } else { format!("{root}/{rel}") }
    }
    /// Finds the node for an absolute path. None if the path is not in the tree.
    pub fn find(&self, path: &[u8]) -> Option<u32> {
        let root = self.root;
        let rest: &[u8] = if path == root { b"" }
            else if path.starts_with(root) && (root.ends_with(b"/") || path.get(root.len()) == Some(&b'/')) { &path[root.len()..] }
            else if root == b"/System/Volumes/Data" && path.starts_with(b"/") { path }
            else { return None };
        let mut cur = 0u32;
        for comp in rest.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            cur = self.children(cur).find(|&c| self.name(c) == comp)?;
        }
        Some(cur)
    }
    /// The share groups: (flags, bytes, node IDs).
    pub fn groups(&self) -> impl Iterator<Item = (u32, u64, &'a [u32])> + '_ {
        let s = self.share;
        let mut p = 0usize;
        std::iter::from_fn(move || {
            if p + 4 > s.len() { return None; }
            let n = s[p] as usize;
            if p + 4 + n > s.len() { return None; }
            let g = (s[p + 1], s[p + 2] as u64 | (s[p + 3] as u64) << 32, &s[p + 4..p + 4 + n]);
            p += 4 + n;
            Some(g)
        })
    }
    pub fn covers(&self, path: &[u8]) -> bool {
        let root = self.root;
        path == root || (path.starts_with(root) && (root.ends_with(b"/") || path.get(root.len()) == Some(&b'/'))) || root == b"/System/Volumes/Data"
    }
    pub fn write(&self, path: &std::path::Path) -> std::io::Result<u64> {
        // New file, owner only, never through a symlink: the cache holds private file paths.
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
        let mut f = std::io::BufWriter::with_capacity(1 << 20, file);
        f.write_all(bytes_of(std::slice::from_ref(&self.hdr)))?;
        f.write_all(bytes_of(self.nodes))?;
        f.write_all(bytes_of(self.unscanned))?;
        f.write_all(bytes_of(self.share))?;
        f.write_all(self.names)?;
        f.write_all(self.root)?;
        f.write_all(self.mount)?;
        f.flush()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(std::fs::metadata(path)?.len())
    }
}

/// Version 2 added the share groups. A version 1 cache has none, so a set query on it gave 0.
/// Version 3 added SHARE_HARD and the clone flag of a hard-linked file. Version 4: SHARE_ALLOC.
/// Version 5: a file with a large logical size has a record.
const VERSION: u32 = 5;

pub fn new_header() -> Header { let mut h: Header = unsafe { std::mem::zeroed() }; h.magic = MAGIC; h.version = VERSION; h }

/// A cache file mapped into memory. Pages load only when a query reads them.
pub struct Mapped { ptr: *mut libc::c_void, len: usize }

impl Mapped {
    /// `private`: the file must be a regular file of this user that no other user can read
    /// or write, and not a symlink. The check is on the open file, so the file cannot be
    /// changed for a different one between the check and the read.
    pub fn open(path: &std::path::Path, private: bool) -> Result<Mapped, String> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let f = std::fs::OpenOptions::new().read(true).custom_flags(if private { libc::O_NOFOLLOW } else { 0 }).open(path).map_err(|e| format!("cannot open cache {}: {e}", path.display()))?;
        let md = f.metadata().map_err(|e| e.to_string())?;
        if private && (!md.file_type().is_file() || md.uid() != unsafe { libc::getuid() } || md.mode() & 0o077 != 0) { return Err(format!("{} is not a private file of this user", path.display())); }
        let len = md.len() as usize;
        if len < 128 { return Err(format!("{} is not an chonkmap cache", path.display())); }
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED { return Err("mmap failed".into()); }
        let m = Mapped { ptr, len };
        m.tree()?;
        Ok(m)
    }
    pub fn tree(&self) -> Result<Tree<'_>, String> {
        let b = unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) };
        let hdr: Header = unsafe { std::ptr::read(b.as_ptr() as *const Header) };
        if hdr.magic != MAGIC || hdr.version != VERSION { return Err("not an chonkmap cache, or a different version; run scan again".into()); }
        let n = hdr.node_count as usize;
        let u = hdr.unscanned_count as usize;
        let o_nodes = 128usize;
        // Checked sums: a damaged or hostile header must not give an offset that wraps.
        let sizes = [n.checked_mul(64), u.checked_mul(8), (hdr.share_words as usize).checked_mul(4), usize::try_from(hdr.names_len).ok(), Some(hdr.root_len as usize), Some(hdr.mount_len as usize)];
        let mut offs = [o_nodes; 7];
        for (k, s) in sizes.iter().enumerate() {
            offs[k + 1] = s.and_then(|s| offs[k].checked_add(s)).ok_or("cache file is damaged; run scan again")?;
        }
        let [_, o_un, o_share, o_names, o_root, o_mount, end] = offs;
        if end != self.len || n == 0 { return Err("cache file is damaged; run scan again".into()); }
        unsafe {
            Ok(Tree {
                hdr,
                nodes: std::slice::from_raw_parts(b.as_ptr().add(o_nodes) as *const Node, n),
                unscanned: std::slice::from_raw_parts(b.as_ptr().add(o_un) as *const Unread, u),
                share: std::slice::from_raw_parts(b.as_ptr().add(o_share) as *const u32, hdr.share_words as usize),
                names: &b[o_names..o_root],
                root: &b[o_root..o_mount],
                mount: &b[o_mount..],
            })
        }
    }
}

impl Drop for Mapped { fn drop(&mut self) { unsafe { libc::munmap(self.ptr, self.len); } } }
