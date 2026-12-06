//! Virtual filesystem layer — mount table + dispatch + path resolution.
//! Rust port of `c/fs/vfs.c`.

use core::ffi::c_char;
use core::ffi::c_void;
use core::ptr;

use crate::drivers::blockdev::BlockDevice;
use crate::fs::fat32::{
    VfsFile, VfsFsOps, VfsMount, VFS_ERR_INVALID, VFS_ERR_LIMIT, VFS_ERR_NOT_DIRECTORY,
    VFS_ERR_OPERATION, VFS_TYPE_DIR,
};
use crate::support::string::{strcmp, strlen, strncmp};

pub const VFS_MAX_MOUNTS: usize = 8;
pub const VFS_MAX_PATH: usize = 256;
pub const VFS_NAME_MAX: usize = 64;

unsafe extern "C" fn empty_open(_m: *mut VfsMount, _p: *const c_char, _o: *mut VfsFile) -> i32 { VFS_ERR_OPERATION }
unsafe extern "C" fn empty_close(_m: *mut VfsMount, _f: *mut VfsFile) {}
unsafe extern "C" fn empty_read(_m: *mut VfsMount, _f: *mut VfsFile, _off: u64, _size: u64, _buf: *mut c_void, _got: *mut u64) -> i32 { VFS_ERR_OPERATION }
unsafe extern "C" fn empty_write(_m: *mut VfsMount, _f: *mut VfsFile, _off: u64, _size: u64, _buf: *const c_void, _written: *mut u64) -> i32 { VFS_ERR_OPERATION }
unsafe extern "C" fn empty_truncate(_m: *mut VfsMount, _f: *mut VfsFile, _size: u64) -> i32 { VFS_ERR_OPERATION }
unsafe extern "C" fn empty_readdir(_m: *mut VfsMount, _p: *const c_char, _idx: i32, _name: *mut c_char, _cap: usize, _t: *mut u32) -> i32 { VFS_ERR_OPERATION }
unsafe extern "C" fn empty_stat(_m: *mut VfsMount, _p: *const c_char, _size: *mut u64, _t: *mut u32) -> i32 { VFS_ERR_OPERATION }
unsafe extern "C" fn empty_create(_m: *mut VfsMount, _p: *const c_char) -> i32 { VFS_ERR_OPERATION }

const EMPTY_OPS: VfsFsOps = VfsFsOps {
    open: empty_open,
    close: empty_close,
    read: empty_read,
    write: empty_write,
    truncate: empty_truncate,
    readdir: empty_readdir,
    stat: empty_stat,
    create: empty_create,
    unlink: empty_create,
    mkdir: empty_create,
    rmdir: empty_create,
};

const EMPTY_MOUNT: VfsMount = VfsMount {
    path: core::ptr::null(),
    name: core::ptr::null(),
    dev: core::ptr::null_mut(),
    ops: EMPTY_OPS,
    fs_data: core::ptr::null_mut(),
    in_use: 0,
};

static mut VFS_MOUNTS: [VfsMount; VFS_MAX_MOUNTS] = [EMPTY_MOUNT; VFS_MAX_MOUNTS];
static mut VFS_READY: bool = false;

#[no_mangle]
pub unsafe extern "C" fn vfs_init() -> i32 {
    let mounts = &mut *core::ptr::addr_of_mut!(VFS_MOUNTS);
    let mut i: usize = 0;
    while i < VFS_MAX_MOUNTS {
        mounts[i].in_use = 0;
        mounts[i].path = ptr::null();
        mounts[i].dev = ptr::null_mut();
        mounts[i].fs_data = ptr::null_mut();
        i += 1;
    }
    VFS_READY = true;
    0
}

#[no_mangle]
pub unsafe extern "C" fn vfs_do_mount(
    mount_point: *const c_char,
    fs_name: *const c_char,
    dev: *mut BlockDevice,
    ops: *mut VfsFsOps,
    fs_data: *mut c_void,
) -> i32 {
    if !VFS_READY || mount_point.is_null() || ops.is_null() || dev.is_null() {
        return -1;
    }
    let mounts = &mut *core::ptr::addr_of_mut!(VFS_MOUNTS);
    let mut i: usize = 0;
    while i < VFS_MAX_MOUNTS {
        if mounts[i].in_use != 0 && strcmp(mounts[i].path, mount_point) == 0 {
            return -1;
        }
        i += 1;
    }
    let ops_copy: VfsFsOps = unsafe { ptr::read(ops) };
    i = 0;
    while i < VFS_MAX_MOUNTS {
        if mounts[i].in_use == 0 {
            mounts[i].path = mount_point;
            mounts[i].name = fs_name;
            mounts[i].dev = dev;
            mounts[i].ops = ops_copy;
            mounts[i].fs_data = fs_data;
            mounts[i].in_use = 1;
            return 0;
        }
        i += 1;
    }
    -1
}

#[no_mangle]
pub unsafe extern "C" fn vfs_unmount(mount_point: *const c_char) -> i32 {
    let mounts = &mut *core::ptr::addr_of_mut!(VFS_MOUNTS);
    let mut i: usize = 0;
    while i < VFS_MAX_MOUNTS {
        if mounts[i].in_use != 0 && strcmp(mounts[i].path, mount_point) == 0 {
            mounts[i].in_use = 0;
            mounts[i].path = ptr::null();
            mounts[i].dev = ptr::null_mut();
            mounts[i].fs_data = ptr::null_mut();
            return 0;
        }
        i += 1;
    }
    -1
}

#[no_mangle]
pub unsafe extern "C" fn vfs_find_mount(path: *const c_char) -> *mut VfsMount {
    if path.is_null() {
        return ptr::null_mut();
    }
    let mounts = &mut *core::ptr::addr_of_mut!(VFS_MOUNTS);
    let mut best: *mut VfsMount = ptr::null_mut();
    let mut best_len: usize = 0;
    let mut i: usize = 0;
    while i < VFS_MAX_MOUNTS {
        if mounts[i].in_use != 0 {
            let mlen: usize = strlen(mounts[i].path);
            if strncmp(path, mounts[i].path, mlen) == 0
                && (mlen == 1 || unsafe { *path.add(mlen) } == 0 || unsafe { *path.add(mlen) } == 47)
            {
                if mlen >= best_len {
                    best = &mut mounts[i] as *mut VfsMount;
                    best_len = mlen;
                }
            }
        }
        i += 1;
    }
    best
}

unsafe fn vfs_relative_path(mount: *mut VfsMount, path: *const c_char) -> *const c_char {
    let mount_len: usize = strlen((*mount).path);
    if mount_len == 1 {
        return path;
    }
    unsafe { path.add(mount_len) }
}

#[no_mangle]
pub unsafe extern "C" fn vfs_open(path: *const c_char, out: *mut VfsFile) -> i32 {
    if path.is_null() || out.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.open)(m, vfs_relative_path(m, path), out)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_close(f: *mut VfsFile) {
    if f.is_null() || (*f).mount.is_null() {
        return;
    }
    let m: *mut VfsMount = (*f).mount as *mut VfsMount;
    ((*m).ops.close)(m, f);
    (*f).mount = ptr::null_mut();
    (*f).fs_handle = ptr::null_mut();
    (*f).size = 0;
}

#[no_mangle]
pub unsafe extern "C" fn vfs_read(f: *mut VfsFile, offset: u64, size: u64, buf: *mut c_void, got: *mut u64) -> i32 {
    if f.is_null() || (*f).mount.is_null() || buf.is_null() || got.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = (*f).mount as *mut VfsMount;
    ((*m).ops.read)(m, f, offset, size, buf, got)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_write(f: *mut VfsFile, offset: u64, size: u64, buf: *const c_void, written: *mut u64) -> i32 {
    if f.is_null() || (*f).mount.is_null() || buf.is_null() || written.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = (*f).mount as *mut VfsMount;
    ((*m).ops.write)(m, f, offset, size, buf, written)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_truncate(f: *mut VfsFile, size: u64) -> i32 {
    if f.is_null() || (*f).mount.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = (*f).mount as *mut VfsMount;
    ((*m).ops.truncate)(m, f, size)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_readdir(path: *const c_char, idx: i32, name: *mut c_char, name_cap: usize, file_type: *mut u32) -> i32 {
    if path.is_null() || name.is_null() || name_cap == 0 || file_type.is_null() || idx < 0 {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.readdir)(m, vfs_relative_path(m, path), idx, name, name_cap, file_type)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_stat(path: *const c_char, size: *mut u64, file_type: *mut u32) -> i32 {
    if path.is_null() || size.is_null() || file_type.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.stat)(m, vfs_relative_path(m, path), size, file_type)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_create(path: *const c_char) -> i32 {
    if path.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.create)(m, vfs_relative_path(m, path))
}

#[no_mangle]
pub unsafe extern "C" fn vfs_unlink(path: *const c_char) -> i32 {
    if path.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.unlink)(m, vfs_relative_path(m, path))
}

#[no_mangle]
pub unsafe extern "C" fn vfs_mkdir(path: *const c_char) -> i32 {
    if path.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.mkdir)(m, vfs_relative_path(m, path))
}

#[no_mangle]
pub unsafe extern "C" fn vfs_rmdir(path: *const c_char) -> i32 {
    if path.is_null() {
        return VFS_ERR_INVALID;
    }
    let m: *mut VfsMount = vfs_find_mount(path);
    if m.is_null() {
        return VFS_ERR_OPERATION;
    }
    ((*m).ops.rmdir)(m, vfs_relative_path(m, path))
}

unsafe fn vfs_normalize_absolute(path: *const c_char, out: *mut u8, cap: usize) -> i32 {
    if path.is_null() || out.is_null() || cap < 2 || unsafe { *path } != 47 {
        return VFS_ERR_INVALID;
    }
    let mut starts = [0usize; VFS_MAX_PATH / 2];
    let mut depth: usize = 0;
    let mut pos: usize = 1;
    unsafe { *out = b'/' };

    let mut i: usize = 0;
    while unsafe { *path.add(i) } != 0 {
        while unsafe { *path.add(i) } == 47 {
            i += 1;
        }
        if unsafe { *path.add(i) } == 0 {
            break;
        }
        let start: usize = i;
        while unsafe { *path.add(i) } != 0 && unsafe { *path.add(i) } != 47 {
            i += 1;
        }
        let len: usize = i - start;
        if len == 1 && unsafe { *path.add(start) } == 46 {
            continue;
        }
        if len == 2 && unsafe { *path.add(start) } == 46 && unsafe { *path.add(start + 1) } == 46 {
            if depth > 0 {
                pos = starts[depth - 1];
                depth -= 1;
                while pos > 1 && unsafe { *out.add(pos - 1) } == 47 {
                    pos -= 1;
                }
            }
            continue;
        }
        if len > VFS_NAME_MAX || depth >= VFS_MAX_PATH / 2 {
            return VFS_ERR_LIMIT;
        }
        if pos + if pos > 1 { 1 } else { 0 } + len + 1 > cap {
            return VFS_ERR_LIMIT;
        }
        if pos > 1 {
            unsafe { *out.add(pos) = b'/' };
            pos += 1;
        }
        starts[depth] = pos;
        depth += 1;
        let mut j: usize = 0;
        while j < len {
            unsafe { *out.add(pos) = unsafe { *path.add(start + j) } as u8 };
            pos += 1;
            j += 1;
        }
    }
    unsafe { *out.add(pos) = 0 };
    0
}

#[no_mangle]
pub unsafe extern "C" fn vfs_resolve_path(path: *const c_char, cwd: *const c_char, out: *mut u8, cap: usize) -> i32 {
    if path.is_null() || cwd.is_null() || out.is_null() || cap == 0 || unsafe { *cwd } != 47 {
        return VFS_ERR_INVALID;
    }
    let mut absolute = [0u8; VFS_MAX_PATH];
    if unsafe { *path } == 47 {
        let len: usize = strlen(path);
        if len + 1 > VFS_MAX_PATH {
            return VFS_ERR_LIMIT;
        }
        let mut i: usize = 0;
        while i <= len {
            absolute[i] = unsafe { *path.add(i) } as u8;
            i += 1;
        }
    } else {
        let cwd_len: usize = strlen(cwd);
        let path_len: usize = strlen(path);
        if path_len == 0 || cwd_len + 1 + path_len + 1 > VFS_MAX_PATH {
            return VFS_ERR_LIMIT;
        }
        let mut i: usize = 0;
        while i < cwd_len {
            absolute[i] = unsafe { *cwd.add(i) } as u8;
            i += 1;
        }
        absolute[i] = b'/';
        i += 1;
        let mut j: usize = 0;
        while j <= path_len {
            absolute[i + j] = unsafe { *path.add(j) } as u8;
            j += 1;
        }
    }
    vfs_normalize_absolute(absolute.as_ptr() as *const c_char, out, cap)
}

#[no_mangle]
pub unsafe extern "C" fn vfs_chdir(path: *const c_char, cwd: *const c_char, new_cwd: *mut u8, cap: usize) -> i32 {
    if new_cwd.is_null() || cap == 0 {
        return VFS_ERR_INVALID;
    }
    let mut resolved = [0u8; VFS_MAX_PATH];
    let mut rc: i32 = vfs_resolve_path(path, cwd, resolved.as_mut_ptr(), VFS_MAX_PATH);
    if rc != 0 {
        return rc;
    }
    let mut size: u64 = 0;
    let mut file_type: u32 = 0;
    rc = vfs_stat(resolved.as_ptr() as *const c_char, &mut size, &mut file_type);
    if rc != 0 {
        return rc;
    }
    if file_type != VFS_TYPE_DIR {
        return VFS_ERR_NOT_DIRECTORY;
    }
    let len: usize = strlen(resolved.as_ptr() as *const c_char);
    if len + 1 > cap {
        return VFS_ERR_LIMIT;
    }
    let mut i: usize = 0;
    while i <= len {
        unsafe { *(new_cwd.add(i)) = resolved[i] };
        i += 1;
    }
    0
}
