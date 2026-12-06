//! Virtual filesystem layer.
//! Rust port of `c/fs/vfs.c`.  Dispatches file operations to mounted
//! filesystem drivers via the `vfs_fs_ops` table.

use core::ffi::c_char;
use core::ptr;

use crate::mm::mem::memcpy;
use crate::support::string::strncmp;
use crate::drivers::blockdev::BlockDevice;

const VFS_MAX_MOUNTS: usize = 8;
const VFS_MAX_PATH: usize = 256;
const VFS_NAME_MAX: usize = 64;

const VFS_TYPE_FILE: u32 = 0;
const VFS_TYPE_DIR: u32 = 1;

const VFS_READDIR_EOF: i32 = 1;

const VFS_ERR_INVALID: i32 = -1;
const VFS_ERR_NOT_FOUND: i32 = -2;
const VFS_ERR_NOT_DIRECTORY: i32 = -3;
const VFS_ERR_IS_DIRECTORY: i32 = -4;
const VFS_ERR_EXISTS: i32 = -5;
const VFS_ERR_NO_MEMORY: i32 = -6;
const VFS_ERR_NO_SPACE: i32 = -7;
const VFS_ERR_READ_ONLY: i32 = -8;
const VFS_ERR_IO: i32 = -9;
const VFS_ERR_OPERATION: i32 = -10;
const VFS_ERR_LIMIT: i32 = -11;
const VFS_ERR_NOT_EMPTY: i32 = -12;

#[repr(C)]
pub struct VfsFile {
    pub mount: *mut VfsMount,
    pub fs_handle: *mut core::ffi::c_void,
    pub size: u64,
    pub file_type: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VfsFsOps {
    pub open: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char, *mut VfsFile) -> i32>,
    pub close: Option<unsafe extern "C" fn(*mut VfsMount, *mut VfsFile)>,
    pub read: Option<unsafe extern "C" fn(*mut VfsMount, *mut VfsFile, u64, u64, *mut core::ffi::c_void, *mut u64) -> i32>,
    pub write: Option<unsafe extern "C" fn(*mut VfsMount, *mut VfsFile, u64, u64, *const core::ffi::c_void, *mut u64) -> i32>,
    pub truncate: Option<unsafe extern "C" fn(*mut VfsMount, *mut VfsFile, u64) -> i32>,
    pub readdir: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char, i32, *mut c_char, usize, *mut u32) -> i32>,
    pub stat: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char, *mut u64, *mut u32) -> i32>,
    pub create: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32>,
    pub unlink: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32>,
    pub mkdir: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32>,
    pub rmdir: Option<unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32>,
}

#[repr(C)]
pub struct VfsMount {
    pub path: *const c_char,
    pub name: *const c_char,
    pub dev: *mut BlockDevice,
    pub ops: VfsFsOps,
    pub fs_data: *mut core::ffi::c_void,
    pub in_use: i32,
}

static mut VFS_MOUNTS: [VfsMount; VFS_MAX_MOUNTS] = unsafe { core::mem::zeroed() };
static mut VFS_READY: bool = false;

unsafe fn cstr_eq(a: *const c_char, b: *const c_char) -> bool {
    if a.is_null() || b.is_null() { return false; }
    let mut i = 0usize;
    loop {
        let ca = *a.add(i);
        let cb = *b.add(i);
        if ca != cb { return false; }
        if ca == 0 { return true; }
        i += 1;
    }
}

unsafe fn cstrlen(s: *const c_char) -> usize {
    let mut n = 0usize;
    while *s.add(n) != 0 { n += 1; }
    n
}

#[no_mangle]
pub unsafe extern "C" fn vfs_init() -> i32 {
    for i in 0..VFS_MAX_MOUNTS {
        ptr::write_bytes(&mut VFS_MOUNTS[i] as *mut VfsMount as *mut u8, 0, core::mem::size_of::<VfsMount>());
        VFS_MOUNTS[i].in_use = 0;
        VFS_MOUNTS[i].path = ptr::null();
        VFS_MOUNTS[i].dev = ptr::null_mut();
        VFS_MOUNTS[i].fs_data = ptr::null_mut();
    }
    VFS_READY = true;
    0
}

#[no_mangle]
pub unsafe extern "C" fn vfs_do_mount(mount_point: *const c_char, fs_name: *const c_char,
                                       dev: *mut BlockDevice, ops: *const VfsFsOps,
                                       fs_data: *mut core::ffi::c_void) -> i32 {
    if !VFS_READY || mount_point.is_null() || ops.is_null() || dev.is_null() { return VFS_ERR_OPERATION; }
    let mut i = 0usize;
    while i < VFS_MAX_MOUNTS {
        if VFS_MOUNTS[i].in_use != 0 && cstr_eq(VFS_MOUNTS[i].path, mount_point) { return VFS_ERR_OPERATION; }
        i += 1;
    }
    let mut i = 0usize;
    while i < VFS_MAX_MOUNTS {
        if VFS_MOUNTS[i].in_use == 0 {
            VFS_MOUNTS[i].path = mount_point;
            VFS_MOUNTS[i].name = fs_name;
            VFS_MOUNTS[i].dev = dev;
            VFS_MOUNTS[i].ops = *ops;
            VFS_MOUNTS[i].fs_data = fs_data;
            VFS_MOUNTS[i].in_use = 1;
            return 0;
        }
        i += 1;
    }
    VFS_ERR_OPERATION
}

#[no_mangle]
pub unsafe extern "C" fn vfs_unmount(mount_point: *const c_char) -> i32 {
    let mut i = 0usize;
    while i < VFS_MAX_MOUNTS {
        if VFS_MOUNTS[i].in_use != 0 && cstr_eq(VFS_MOUNTS[i].path, mount_point) {
            VFS_MOUNTS[i].in_use = 0;
            VFS_MOUNTS[i].path = ptr::null();
            VFS_MOUNTS[i].dev = ptr::null_mut();
            VFS_MOUNTS[i].fs_data = ptr::null_mut();
            return 0;
        }
        i += 1;
    }
    VFS_ERR_OPERATION
}

#[no_mangle]
pub unsafe extern "C" fn vfs_find_mount(path: *const c_char) -> *mut VfsMount {
    if path.is_null() { return ptr::null_mut(); }
    let mut best: *mut VfsMount = ptr::null_mut();
    let mut best_len: usize = 0;
    let mut i = 0usize;
    while i < VFS_MAX_MOUNTS {
        if VFS_MOUNTS[i].in_use == 0 { i += 1; continue; }
        let mlen = cstrlen(VFS_MOUNTS[i].path);
        if strncmp(path, VFS_MOUNTS[i].path, mlen) == 0 &&
            (mlen == 1 || *path.add(mlen) == 0 || *path.add(mlen) as u8 == b'/') {
            if mlen >= best_len {
                best = &mut VFS_MOUNTS[i] as *mut VfsMount;
                best_len = mlen;
            }
        }
        i += 1;
    }
    best
}

unsafe fn vfs_relative_path(mount: *const VfsMount, path: *const c_char) -> *const c_char {
    let mount_len = cstrlen((*mount).path);
    if mount_len == 1 { return path; }
    path.add(mount_len)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_open(path: *const c_char, out: *mut VfsFile) -> i32 {
    if path.is_null() || out.is_null() { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.open.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.open.unwrap()(m, vfs_relative_path(m, path), out)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_close(f: *mut VfsFile) {
    if f.is_null() || (*f).mount.is_null() { return; }
    let m = (*f).mount;
    if (*m).ops.close.is_some() { (*m).ops.close.unwrap()(m, f); }
    (*f).mount = ptr::null_mut();
    (*f).fs_handle = ptr::null_mut();
    (*f).size = 0;
}

#[no_mangle]
pub unsafe extern "C" fn vfs_read(f: *mut VfsFile, offset: u64, size: u64,
                                   buf: *mut core::ffi::c_void, got: *mut u64) -> i32 {
    if f.is_null() || (*f).mount.is_null() || buf.is_null() || got.is_null() { return VFS_ERR_INVALID; }
    let m = (*f).mount;
    if (*m).ops.read.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.read.unwrap()(m, f, offset, size, buf, got)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_write(f: *mut VfsFile, offset: u64, size: u64,
                                    buf: *const core::ffi::c_void, written: *mut u64) -> i32 {
    if f.is_null() || (*f).mount.is_null() || buf.is_null() || written.is_null() { return VFS_ERR_INVALID; }
    let m = (*f).mount;
    if (*m).ops.write.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.write.unwrap()(m, f, offset, size, buf, written)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_truncate(f: *mut VfsFile, size: u64) -> i32 {
    if f.is_null() || (*f).mount.is_null() { return VFS_ERR_INVALID; }
    let m = (*f).mount;
    if (*m).ops.truncate.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.truncate.unwrap()(m, f, size)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_readdir(path: *const c_char, idx: i32, name: *mut c_char,
                                      name_cap: usize, file_type: *mut u32) -> i32 {
    if path.is_null() || name.is_null() || name_cap == 0 || file_type.is_null() || idx < 0 { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.readdir.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.readdir.unwrap()(m, vfs_relative_path(m, path), idx, name, name_cap, file_type)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_stat(path: *const c_char, size: *mut u64, file_type: *mut u32) -> i32 {
    if path.is_null() || size.is_null() || file_type.is_null() { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.stat.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.stat.unwrap()(m, vfs_relative_path(m, path), size, file_type)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_create(path: *const c_char) -> i32 {
    if path.is_null() { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.create.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.create.unwrap()(m, vfs_relative_path(m, path))
}

#[no_mangle]
pub unsafe extern "C" fn vfs_unlink(path: *const c_char) -> i32 {
    if path.is_null() { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.unlink.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.unlink.unwrap()(m, vfs_relative_path(m, path))
}

#[no_mangle]
pub unsafe extern "C" fn vfs_mkdir(path: *const c_char) -> i32 {
    if path.is_null() { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.mkdir.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.mkdir.unwrap()(m, vfs_relative_path(m, path))
}

#[no_mangle]
pub unsafe extern "C" fn vfs_rmdir(path: *const c_char) -> i32 {
    if path.is_null() { return VFS_ERR_INVALID; }
    let m = vfs_find_mount(path);
    if m.is_null() || (*m).ops.rmdir.is_none() { return VFS_ERR_OPERATION; }
    (*m).ops.rmdir.unwrap()(m, vfs_relative_path(m, path))
}

unsafe fn vfs_normalize_absolute(path: *const c_char, out: *mut u8, cap: usize) -> i32 {
    if path.is_null() || out.is_null() || cap < 2 || *path as u8 != b'/' { return VFS_ERR_INVALID; }

    let mut starts = [0usize; VFS_MAX_PATH / 2];
    let mut depth = 0usize;
    let mut pos = 1usize;
    *out = b'/';

    let mut i = 0usize;
    while *path.add(i) != 0 {
        while *path.add(i) as u8 == b'/' { i += 1; }
        if *path.add(i) == 0 { break; }
        let start = i;
        while *path.add(i) != 0 && *path.add(i) as u8 != b'/' { i += 1; }
        let len = i - start;

        if len == 1 && *path.add(start) as u8 == b'.' { continue; }
        if len == 2 && *path.add(start) as u8 == b'.' && *path.add(start + 1) as u8 == b'.' {
            if depth > 0 {
                pos = starts[depth - 1];
                depth -= 1;
                while pos > 1 && *out.add(pos - 1) as u8 == b'/' { pos -= 1; }
            }
            continue;
        }

        if len > VFS_NAME_MAX || depth >= VFS_MAX_PATH / 2 { return VFS_ERR_LIMIT; }
        if pos + (if pos > 1 { 1 } else { 0 }) + len + 1 > cap { return VFS_ERR_LIMIT; }
        if pos > 1 { *out.add(pos) = b'/'; pos += 1; }
        starts[depth] = pos;
        depth += 1;
        let mut j = 0usize;
        while j < len { *out.add(pos) = *path.add(start + j) as u8; pos += 1; j += 1; }
    }

    *out.add(pos) = 0;
    0
}

#[no_mangle]
pub unsafe extern "C" fn vfs_resolve_path(path: *const c_char, cwd: *const c_char,
                                           out: *mut u8, cap: usize) -> i32 {
    if path.is_null() || cwd.is_null() || out.is_null() || cap == 0 || *cwd as u8 != b'/' { return VFS_ERR_INVALID; }

    let mut absolute = [0u8; VFS_MAX_PATH];

    if *path as u8 == b'/' {
        let len = cstrlen(path);
        if len + 1 > absolute.len() { return VFS_ERR_LIMIT; }
        memcpy(absolute.as_mut_ptr() as *mut core::ffi::c_void, path as *const core::ffi::c_void, len + 1);
    } else {
        let cwd_len = cstrlen(cwd);
        let path_len = cstrlen(path);
        if path_len == 0 || cwd_len + 1 + path_len + 1 > absolute.len() { return VFS_ERR_LIMIT; }
        let mut i = 0usize;
        while i < cwd_len { absolute[i] = *cwd.add(i) as u8; i += 1; }
        absolute[i] = b'/'; i += 1;
        let mut j = 0usize;
        while j <= path_len { absolute[i] = *path.add(j) as u8; i += 1; j += 1; }
    }

    vfs_normalize_absolute(absolute.as_ptr() as *const c_char, out, cap)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_chdir(path: *const c_char, cwd: *const c_char,
                                    new_cwd: *mut c_char, cap: usize) -> i32 {
    if new_cwd.is_null() || cap == 0 { return VFS_ERR_INVALID; }

    let mut resolved = [0u8; VFS_MAX_PATH];
    let rc = vfs_resolve_path(path, cwd, resolved.as_mut_ptr() as *mut u8, resolved.len());
    if rc != 0 { return rc; }

    let mut size: u64 = 0;
    let mut ftype: u32 = 0;
    let rc = vfs_stat(resolved.as_ptr() as *const c_char, &mut size, &mut ftype);
    if rc != 0 { return rc; }
    if ftype != VFS_TYPE_DIR { return VFS_ERR_NOT_DIRECTORY; }

    let len = cstrlen(resolved.as_ptr() as *const c_char);
    if len + 1 > cap { return VFS_ERR_LIMIT; }
    let mut i = 0usize;
    while i <= len { *new_cwd.add(i) = resolved[i] as c_char; i += 1; }
    0
}
