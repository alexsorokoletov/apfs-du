//! macOS system interface: bulk attribute reads, volume data, QoS.
use std::ffi::{c_void, CString};

#[repr(C)]
pub struct AttrList { pub bitmapcount: u16, pub reserved: u16, pub commonattr: u32, pub volattr: u32, pub dirattr: u32, pub fileattr: u32, pub forkattr: u32 }

extern "C" {
    fn getattrlistbulk(dirfd: i32, al: *const AttrList, buf: *mut c_void, size: usize, options: u64) -> i32;
    fn getattrlist(path: *const libc::c_char, al: *const AttrList, buf: *mut c_void, size: usize, options: u32) -> i32;
    fn fgetattrlist(fd: i32, al: *const AttrList, buf: *mut c_void, size: usize, options: u32) -> i32;
    fn pthread_set_qos_class_self_np(qos: u32, relpri: i32) -> i32;
}

const ATTR_CMN_NAME: u32 = 0x1;
const ATTR_CMN_OBJTYPE: u32 = 0x8;
const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
const ATTR_CMN_FILEID: u32 = 0x0200_0000;
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_DIR_ENTRYCOUNT: u32 = 0x2;
const ATTR_DIR_MOUNTSTATUS: u32 = 0x4;
const ATTR_FILE_LINKCOUNT: u32 = 0x1;
const ATTR_FILE_TOTALSIZE: u32 = 0x2;
const ATTR_FILE_ALLOCSIZE: u32 = 0x4;
const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x8;
const ATTR_CMNEXT_CLONEID: u32 = 0x100;
const ATTR_CMNEXT_EXT_FLAGS: u32 = 0x200;
const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x1000;
const ATTR_VOL_INFO: u32 = 0x8000_0000;
const ATTR_VOL_SPACEUSED: u32 = 0x0080_0000;
const FSOPT_NOFOLLOW: u32 = 0x1;
const FSOPT_ATTR_CMN_EXTENDED: u32 = 0x20;

pub const VREG: u32 = 1;
pub const VDIR: u32 = 2;
pub const SF_DATALESS: u32 = 0x4000_0000;
pub const UF_COMPRESSED: u32 = 0x20;
pub const EF_MAY_SHARE_BLOCKS: u64 = 0x1;
pub const EF_IS_SPARSE: u64 = 0x10;
pub const EF_SHARES_ALL_BLOCKS: u64 = 0x40;

pub const ENTRY_ATTRS: AttrList = AttrList {
    bitmapcount: 5,
    reserved: 0,
    commonattr: ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_FLAGS | ATTR_CMN_FILEID | ATTR_CMN_ERROR,
    volattr: 0,
    dirattr: ATTR_DIR_ENTRYCOUNT | ATTR_DIR_MOUNTSTATUS,
    fileattr: ATTR_FILE_LINKCOUNT | ATTR_FILE_TOTALSIZE | ATTR_FILE_ALLOCSIZE,
    // No PRIVATESIZE here: it is slow (the kernel reads the extent tree) and it subtracts
    // blocks that snapshots hold. Sharing is found from physical extents (see `map_extents`).
    forkattr: ATTR_CMNEXT_CLONEID | ATTR_CMNEXT_EXT_FLAGS | ATTR_CMNEXT_CLONE_REFCNT,
};

/// The same set with PRIVATESIZE, for a live read of one file.
pub const ONE_ATTRS: AttrList = AttrList { forkattr: ENTRY_ATTRS.forkattr | ATTR_CMNEXT_PRIVATESIZE, ..ENTRY_ATTRS };

#[derive(Default)]
pub struct Entry<'a> {
    pub name: &'a [u8],
    pub typ: u32,
    pub flags: u32,
    pub fileid: u64,
    pub err: u32,
    pub mount: u32,
    /// Number of entries of a directory. u32::MAX if the kernel did not give it.
    pub entries: u32,
    pub nlink: u32,
    pub total: u64,
    pub alloc: u64,
    pub private: u64,
    pub cloneid: u64,
    pub ext: u64,
    pub refcnt: u32,
}

#[inline(always)]
fn rd32(b: &[u8], o: usize) -> u32 { u32::from_ne_bytes(b[o..o + 4].try_into().unwrap()) }
#[inline(always)]
fn rd64(b: &[u8], o: usize) -> u64 { u64::from_ne_bytes(b[o..o + 8].try_into().unwrap()) }

/// Parses one packed entry at `p`. Returns the entry and its length.
#[inline]
pub fn parse_entry(b: &[u8], p: usize) -> (Entry<'_>, usize) {
    let len = rd32(b, p) as usize;
    let mut o = p + 4;
    let (rc, rd, rf, rk) = (rd32(b, o), rd32(b, o + 8), rd32(b, o + 12), rd32(b, o + 16));
    o += 20;
    let mut e = Entry { entries: u32::MAX, ..Entry::default() };
    if rc & ATTR_CMN_NAME != 0 {
        let off = rd32(b, o) as i32 as isize;
        let l = rd32(b, o + 4) as usize;
        let s = (o as isize + off) as usize;
        e.name = &b[s..s + l.saturating_sub(1)];
        o += 8;
    }
    if rc & ATTR_CMN_OBJTYPE != 0 { e.typ = rd32(b, o); o += 4; }
    if rc & ATTR_CMN_FLAGS != 0 { e.flags = rd32(b, o); o += 4; }
    if rc & ATTR_CMN_FILEID != 0 { e.fileid = rd64(b, o); o += 8; }
    if rc & ATTR_CMN_ERROR != 0 { e.err = rd32(b, o); o += 4; }
    if rd & ATTR_DIR_ENTRYCOUNT != 0 { e.entries = rd32(b, o); o += 4; }
    if rd & ATTR_DIR_MOUNTSTATUS != 0 { e.mount = rd32(b, o); o += 4; }
    if rf & ATTR_FILE_LINKCOUNT != 0 { e.nlink = rd32(b, o); o += 4; }
    if rf & ATTR_FILE_TOTALSIZE != 0 { e.total = rd64(b, o); o += 8; }
    if rf & ATTR_FILE_ALLOCSIZE != 0 { e.alloc = rd64(b, o); o += 8; }
    if rk & ATTR_CMNEXT_PRIVATESIZE != 0 { e.private = rd64(b, o); o += 8; }
    if rk & ATTR_CMNEXT_CLONEID != 0 { e.cloneid = rd64(b, o); o += 8; }
    if rk & ATTR_CMNEXT_EXT_FLAGS != 0 { e.ext = rd64(b, o); o += 8; }
    if rk & ATTR_CMNEXT_CLONE_REFCNT != 0 { e.refcnt = rd32(b, o); }
    (e, len)
}

/// Reads the next batch of entries of an open directory. Returns the entry count.
#[inline]
pub fn read_dir_bulk(fd: i32, buf: &mut [u8]) -> Result<usize, i32> {
    let n = unsafe { getattrlistbulk(fd, &ENTRY_ATTRS, buf.as_mut_ptr() as *mut c_void, buf.len(), FSOPT_ATTR_CMN_EXTENDED as u64) };
    if n < 0 { Err(errno()) } else { Ok(n as usize) }
}

/// Reads the attributes of one path (no symlink follow) into `buf`.
pub fn stat_one(path: &[u8], buf: &mut [u8]) -> Result<(), i32> {
    let c = CString::new(path).map_err(|_| libc::EINVAL)?;
    let r = unsafe { getattrlist(c.as_ptr(), &ONE_ATTRS, buf.as_mut_ptr() as *mut c_void, buf.len(), FSOPT_NOFOLLOW | FSOPT_ATTR_CMN_EXTENDED) };
    if r < 0 { Err(errno()) } else { Ok(()) }
}

pub fn errno() -> i32 { std::io::Error::last_os_error().raw_os_error().unwrap_or(0) }

pub fn errno_text(e: i32) -> String {
    match e {
        libc::EPERM => "operation not permitted (privacy protection; give Full Disk Access)".into(),
        libc::EACCES => "permission denied".into(),
        libc::ENOENT => "not found".into(),
        libc::ENAMETOOLONG => "path too long".into(),
        libc::EMFILE | libc::ENFILE => "too many open files".into(),
        _ => format!("read error: {}", std::io::Error::from_raw_os_error(e)),
    }
}

#[derive(Default, Clone)]
pub struct VolInfo { pub mount: String, pub size: u64, pub free: u64, pub used: u64, /// Files and directories on the volume.
    pub files: u64 }

/// Container size and free bytes (statfs) and bytes used by the volume of `path`.
pub fn volume_info(path: &[u8]) -> Option<VolInfo> {
    let c = CString::new(path).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 { return None; }
    let mount = unsafe { std::ffi::CStr::from_ptr(st.f_mntonname.as_ptr()) }.to_string_lossy().to_string();
    let al = AttrList { bitmapcount: 5, reserved: 0, commonattr: 0, volattr: ATTR_VOL_INFO | ATTR_VOL_SPACEUSED, dirattr: 0, fileattr: 0, forkattr: 0 };
    let mut buf = [0u8; 16];
    let m = CString::new(mount.as_bytes()).ok()?;
    let r = unsafe { getattrlist(m.as_ptr(), &al, buf.as_mut_ptr() as *mut c_void, buf.len(), 0) };
    let used = if r == 0 { rd64(&buf, 4) } else { 0 };
    Some(VolInfo { mount, size: st.f_blocks * st.f_bsize as u64, free: st.f_bfree * st.f_bsize as u64, used, files: st.f_files.saturating_sub(st.f_ffree) })
}

/// Number of APFS snapshots of the volume, from `diskutil` (no root). None if not known.
pub fn snapshot_count(mount: &str) -> Option<i32> {
    let out = std::process::Command::new("/usr/sbin/diskutil").args(["apfs", "listSnapshots", mount]).output().ok()?;
    if !out.status.success() { return None; }
    let t = String::from_utf8_lossy(&out.stdout);
    Some(t.lines().filter(|l| l.contains("Snapshot UUID") || l.trim_start().starts_with("+-- ")).count() as i32)
}

pub fn perf_cores() -> usize {
    let mut v: i32 = 0;
    let mut len = 4usize;
    let name = b"hw.perflevel0.physicalcpu\0";
    let r = unsafe { libc::sysctlbyname(name.as_ptr() as *const libc::c_char, &mut v as *mut i32 as *mut c_void, &mut len, std::ptr::null_mut(), 0) };
    if r == 0 && v > 0 { v as usize } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) }
}

/// Sets the priority class of the calling thread. A scan is never at interactive priority:
/// utility by default, background (efficiency cores, low I/O priority) on request.
pub fn set_qos(background: bool) { unsafe { pthread_set_qos_class_self_np(if background { 0x09 } else { 0x11 }, 0); } }

#[repr(C, packed(4))]
struct Log2Phys { flags: u32, contigbytes: i64, devoffset: i64 }
const F_LOG2PHYS_EXT: i32 = 65;

/// One open file whose physical extents can be read. No file content is read.
pub struct ExtentReader { fd: i32 }

impl ExtentReader {
    /// Opens `name` (NUL-terminated) in the directory `dirfd`. Does not follow a symlink.
    pub fn open(dirfd: i32, name: &[u8]) -> Result<ExtentReader, i32> {
        let fd = unsafe { libc::openat(dirfd, name.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if fd < 0 { Err(errno()) } else { Ok(ExtentReader { fd }) }
    }
    /// Calls `f(physical_offset, length)` for each allocated run of the data fork below `size`.
    /// Returns false if the file system cannot give the addresses (for example a compressed file).
    pub fn extents(&self, size: u64, mut f: impl FnMut(u64, u64)) -> bool {
        let mut off = 0u64;
        let mut ok = false;
        let mut guard = 0u32;
        while off < size && guard < 8_000_000 {
            let mut l = Log2Phys { flags: 0, contigbytes: (size - off) as i64, devoffset: off as i64 };
            if unsafe { libc::fcntl(self.fd, F_LOG2PHYS_EXT, &mut l as *mut Log2Phys) } < 0 { break; }
            let (len, phys) = (l.contigbytes, l.devoffset);
            if len <= 0 { break; }
            ok = true;
            if phys >= 0 { f(phys as u64, len as u64); } // phys < 0: a hole of a sparse file
            off += len as u64;
            guard += 1;
        }
        ok
    }
    /// Bytes that become free at once if the file is deleted (blocks that snapshots hold are not included).
    pub fn private_size(&self) -> u64 {
        let al = AttrList { bitmapcount: 5, reserved: 0, commonattr: 0, volattr: 0, dirattr: 0, fileattr: 0, forkattr: ATTR_CMNEXT_PRIVATESIZE };
        let mut buf = [0u8; 16];
        let r = unsafe { fgetattrlist(self.fd, &al, buf.as_mut_ptr() as *mut c_void, buf.len(), FSOPT_ATTR_CMN_EXTENDED) };
        if r == 0 { rd64(&buf, 4) } else { 0 }
    }
}

impl Drop for ExtentReader { fn drop(&mut self) { unsafe { libc::close(self.fd); } } }

