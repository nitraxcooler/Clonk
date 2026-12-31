//! FAT32 filesystem implementation.
//! Rust port of `c/fs/fat32.c`.

use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;

use crate::drivers::blockdev::{
    blockdev_read_sectors, blockdev_sector_count, blockdev_sector_size, blockdev_write_sectors,
    BlockDevice,
};
use crate::mm::heap::{kfree, kmalloc};
use crate::mm::mem::{memcpy, memcmp, memset};

pub const VFS_TYPE_FILE: u32 = 0;
pub const VFS_TYPE_DIR: u32 = 1;
pub const VFS_READDIR_EOF: i32 = 1;
pub const VFS_ERR_INVALID: i32 = -1;
pub const VFS_ERR_NOT_FOUND: i32 = -2;
pub const VFS_ERR_NOT_DIRECTORY: i32 = -3;
pub const VFS_ERR_IS_DIRECTORY: i32 = -4;
pub const VFS_ERR_EXISTS: i32 = -5;
pub const VFS_ERR_NO_MEMORY: i32 = -6;
pub const VFS_ERR_NO_SPACE: i32 = -7;
pub const VFS_ERR_READ_ONLY: i32 = -8;
pub const VFS_ERR_IO: i32 = -9;
pub const VFS_ERR_OPERATION: i32 = -10;
pub const VFS_ERR_LIMIT: i32 = -11;
pub const VFS_ERR_NOT_EMPTY: i32 = -12;

const F32_EOC: u32 = 0x0FFF_FFF8;
const ATTR_DIR: u8 = 0x10;

#[repr(C)]
pub struct Fat32Fs {
    pub dev: *mut BlockDevice,
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u16,
    pub fat_count: u8,
    pub fat_size_sectors: u32,
    pub root_cluster: u32,
    pub total_sectors: u32,
    pub data_start_sector: u32,
    pub cluster_bytes: u32,
    pub valid: u8,
    pub next_cluster: u32,
}

#[repr(C)]
struct Fat32FHandle {
    first_cluster: u32,
    parent_cluster: u32,
    entry_offset: u32,
    size: u32,
}

#[repr(C)]
pub struct VfsMount {
    pub path: *const c_char,
    pub name: *const c_char,
    pub dev: *mut BlockDevice,
    pub ops: VfsFsOps,
    pub fs_data: *mut c_void,
    pub in_use: i32,
}

#[repr(C)]
pub struct VfsFile {
    pub mount: *mut c_void,
    pub fs_handle: *mut c_void,
    pub size: u64,
    pub file_type: u32,
}

#[repr(C)]
pub struct VfsFsOps {
    pub open: unsafe extern "C" fn(*mut VfsMount, *const c_char, *mut VfsFile) -> i32,
    pub close: unsafe extern "C" fn(*mut VfsMount, *mut VfsFile),
    pub read: unsafe extern "C" fn(*mut VfsMount, *mut VfsFile, u64, u64, *mut c_void, *mut u64) -> i32,
    pub write: unsafe extern "C" fn(*mut VfsMount, *mut VfsFile, u64, u64, *const c_void, *mut u64) -> i32,
    pub truncate: unsafe extern "C" fn(*mut VfsMount, *mut VfsFile, u64) -> i32,
    pub readdir: unsafe extern "C" fn(*mut VfsMount, *const c_char, i32, *mut c_char, usize, *mut u32) -> i32,
    pub stat: unsafe extern "C" fn(*mut VfsMount, *const c_char, *mut u64, *mut u32) -> i32,
    pub create: unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32,
    pub unlink: unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32,
    pub mkdir: unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32,
    pub rmdir: unsafe extern "C" fn(*mut VfsMount, *const c_char) -> i32,
}

#[no_mangle]
pub static fat32_ops: VfsFsOps = VfsFsOps {
    open: f32_vfs_open,
    close: f32_vfs_close,
    read: f32_vfs_read,
    write: f32_vfs_write,
    truncate: f32_vfs_truncate,
    readdir: f32_vfs_readdir,
    stat: f32_vfs_stat,
    create: f32_vfs_create,
    unlink: f32_vfs_unlink,
    mkdir: f32_vfs_mkdir,
    rmdir: f32_vfs_rmdir,
};

#[no_mangle]
pub unsafe extern "C" fn fat32_mount(dev: *mut BlockDevice, fs: *mut Fat32Fs) -> i32 {
    if dev.is_null() || fs.is_null() {
        return -1;
    }

    let mut bpb = [0u8; 512];
    if blockdev_read_sectors(dev, 0, 1, bpb.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    if bpb[510] != 0x55 || bpb[511] != 0xAA {
        return -1;
    }

    let bps = ((bpb[11] as u16) | ((bpb[12] as u16) << 8)) & 0xFFFF;
    let spc = bpb[13];
    let reserved = ((bpb[14] as u16) | ((bpb[15] as u16) << 8)) & 0xFFFF;
    let fatc = bpb[16];
    let fat_sz = ((bpb[36] as u32) | ((bpb[37] as u32) << 8) | ((bpb[38] as u32) << 16) | ((bpb[39] as u32) << 24)) & 0xFFFF_FFFF;
    let root_cl = ((bpb[44] as u32) | ((bpb[45] as u32) << 8) | ((bpb[46] as u32) << 16) | ((bpb[47] as u32) << 24)) & 0xFFFF_FFFF;
    let tot32 = ((bpb[32] as u32) | ((bpb[33] as u32) << 8) | ((bpb[34] as u32) << 16) | ((bpb[35] as u32) << 24)) & 0xFFFF_FFFF;

    if u32::from(bps) != 512 || u32::from(bps) != blockdev_sector_size(dev) {
        return -1;
    }
    if spc == 0 || (spc & (spc - 1)) != 0 {
        return -1;
    }
    if reserved == 0 || fatc == 0 || fat_sz == 0 || root_cl < 2 {
        return -1;
    }
    if memcmp(bpb.as_ptr().add(82) as *const c_void, b"FAT32   ".as_ptr() as *const c_void, 8) != 0 {
        return -1;
    }

    let data_start = (reserved as u64) + (fatc as u64) * (fat_sz as u64);
    if tot32 == 0 || (tot32 as u64) > blockdev_sector_count(dev) || data_start >= tot32 as u64 {
        return -1;
    }
    let cluster_count = ((tot32 as u64) - data_start) / (spc as u64);
    let fat_entries = (fat_sz as u64) * (bps as u64) / 4;
    if cluster_count == 0 || (root_cl as u64) >= cluster_count + 2 || fat_entries < cluster_count + 2 {
        return -1;
    }

    let fs = &mut *fs;
    fs.dev = dev;
    fs.bytes_per_sector = bps;
    fs.sectors_per_cluster = spc;
    fs.reserved_sectors = reserved;
    fs.fat_count = fatc;
    fs.fat_size_sectors = fat_sz;
    fs.root_cluster = root_cl;
    fs.total_sectors = tot32;
    fs.data_start_sector = data_start as u32;
    fs.cluster_bytes = (spc as u32) * (bps as u32);
    fs.next_cluster = 2;
    fs.valid = 1;
    0
}

unsafe fn f32_cstr_len(p: *const c_char) -> usize {
    let mut n = 0usize;
    while *p.add(n) != 0 {
        n += 1;
    }
    n
}

unsafe fn f32_cstr_eq(a: *const c_char, b: *const c_char) -> bool {
    let mut i = 0usize;
    loop {
        let ca = *a.add(i) as u8;
        let cb = *b.add(i) as u8;
        if ca != cb {
            return false;
        }
        if ca == 0 {
            return true;
        }
        i += 1;
    }
}

fn f32_bstr_eq(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0usize;
    while i < a.len() && i < b.len() && a[i] != 0 && b[i] != 0 && a[i] == b[i] {
        i += 1;
    }
    a.get(i).copied().unwrap_or(0) == 0 && b.get(i).copied().unwrap_or(0) == 0
}

unsafe fn f32_copy_cstr(mut p: *const c_char, buf: &mut [u8]) -> usize {
    let mut n = 0usize;
    while *p != 0 && n < buf.len() - 1 {
        buf[n] = *p as u8;
        n += 1;
        p = p.add(1);
    }
    buf[n] = 0;
    n
}

fn f32_upper_bytes(b: &mut [u8]) {
    let mut i = 0usize;
    while i < b.len() {
        if b[i] >= b'a' && b[i] <= b'z' {
            b[i] = b[i] - 32;
        }
        i += 1;
    }
}

unsafe fn f32_le32(buf: *const u8, off: usize) -> u32 {
    let b0 = *buf.add(off) as u32;
    let b1 = *buf.add(off + 1) as u32;
    let b2 = *buf.add(off + 2) as u32;
    let b3 = *buf.add(off + 3) as u32;
    (b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)) & 0x0FFF_FFFF
}

unsafe fn f32_put_le32(buf: *mut u8, off: usize, v: u32) {
    unsafe {
        core::ptr::write_volatile(buf.add(off), (v & 0xFF) as u8);
        core::ptr::write_volatile(buf.add(off + 1), ((v >> 8) & 0xFF) as u8);
        core::ptr::write_volatile(buf.add(off + 2), ((v >> 16) & 0xFF) as u8);
        core::ptr::write_volatile(buf.add(off + 3), ((v >> 24) & 0xFF) as u8);
    }
}

unsafe fn f32_read_cluster(fs: *mut Fat32Fs, cluster: u32, buf: *mut u8) -> i32 {
    let f = &mut *fs;
    let first = f.data_start_sector as u64 + (cluster as u64 - 2) * f.sectors_per_cluster as u64;
    blockdev_read_sectors(f.dev, first, f.sectors_per_cluster as u32, buf)
}

unsafe fn f32_write_cluster(fs: *mut Fat32Fs, cluster: u32, buf: *mut u8) -> i32 {
    let f = &mut *fs;
    let first = f.data_start_sector as u64 + (cluster as u64 - 2) * f.sectors_per_cluster as u64;
    blockdev_write_sectors(f.dev, first, f.sectors_per_cluster as u32, buf)
}

unsafe fn f32_fat_entry(fs: *mut Fat32Fs, cluster: u32) -> u32 {
    let f = &mut *fs;
    let fat_byte = (f.reserved_sectors as u64) * (f.bytes_per_sector as u64) + (cluster as u64) * 4;
    let sec = (fat_byte / f.bytes_per_sector as u64) as u32;
    let off = (fat_byte % f.bytes_per_sector as u64) as usize;
    let mut scratch = [0u8; 512];
    if blockdev_read_sectors(f.dev, sec as u64, 1, scratch.as_mut_ptr() as *mut u8) != 0 {
        return 0;
    }
    f32_le32(scratch.as_ptr(), off)
}

unsafe fn f32_set_fat_entry(fs: *mut Fat32Fs, cluster: u32, value: u32) -> i32 {
    let f = &mut *fs;
    let fat_byte = (f.reserved_sectors as u64) * (f.bytes_per_sector as u64) + (cluster as u64) * 4;
    let sec = (fat_byte / f.bytes_per_sector as u64) as u32;
    let off = (fat_byte % f.bytes_per_sector as u64) as usize;
    let mut scratch = [0u8; 512];
    let mut i: u32 = 0;
    while i < f.fat_count as u32 {
        let fat_sec = sec + (i * f.fat_size_sectors);
        if blockdev_read_sectors(f.dev, fat_sec as u64, 1, scratch.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        let orig = f32_le32(scratch.as_ptr(), off);
        let new_val = (orig & 0xF000_0000) | (value & 0x0FFF_FFFF);
        f32_put_le32(scratch.as_mut_ptr() as *mut u8, off, new_val);
        if blockdev_write_sectors(f.dev, fat_sec as u64, 1, scratch.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        i += 1;
    }
    0
}

unsafe fn f32_alloc_cluster(fs: *mut Fat32Fs) -> u32 {
    let f = &mut *fs;
    let total_clusters = ((f.total_sectors as u64) - (f.data_start_sector as u64)) / (f.sectors_per_cluster as u64);
    if total_clusters == 0 {
        return 0;
    }
    let limit = 2u64 + total_clusters;
    let mut last = f.next_cluster;
    if last < 2 || (last as u64) >= limit {
        last = 2;
    }
    let mut cl = last;
    let start = cl;
    loop {
        if f32_fat_entry(fs, cl) == 0 {
            let next = cl + 1;
            let next = if (next as u64) >= limit { 2 } else { next };
            if f32_set_fat_entry(fs, cl, F32_EOC) != 0 {
                return 0;
            }
            f.next_cluster = next;
            return cl;
        }
        cl = cl + 1;
        if (cl as u64) >= limit {
            cl = 2;
        }
        if cl == start {
            break;
        }
    }
    f.next_cluster = 2;
    0
}

unsafe fn f32_free_chain(fs: *mut Fat32Fs, first_cluster: u32) -> i32 {
    let mut cl = first_cluster;
    let mut guard: i32 = 0;
    while cl >= 2 && cl < F32_EOC && guard < (1i32 << 20) {
        let next = f32_fat_entry(fs, cl);
        if next == 0 || f32_set_fat_entry(fs, cl, 0) != 0 {
            return -1;
        }
        if next >= 2 && next < F32_EOC {
            cl = next;
        } else {
            break;
        }
        guard += 1;
    }
    if guard >= (1i32 << 20) {
        -1
    } else {
        0
    }
}

unsafe extern "C" fn f32_find_cb(e: *const u8, _dir_cluster: u32, entry_off: u32, arg: *mut c_void) -> i32 {
    let ctx = unsafe { &mut *(arg as *mut FindCtx) };
    let mut ondisk = [0u8; 13];
    f32_format_name(e, ondisk.as_mut_ptr() as *mut u8, ondisk.len());
    let eq = f32_bstr_eq(&ondisk, &ctx.needle);
    if eq {
        unsafe { core::ptr::copy_nonoverlapping(e as *const u8, ctx.found_entry.as_mut_ptr() as *mut u8, 32) };
        ctx.found = 1;
        ctx.parent_cluster = ctx.base_cluster;
        ctx.entry_offset = entry_off;
        return 1;
    }
    0
}

unsafe extern "C" fn f32_readdir_cb(e: *const u8, _dir_cluster: u32, _entry_off: u32, arg: *mut c_void) -> i32 {
    let ctx = unsafe { &mut *(arg as *mut ReaddirCtx) };
    if ctx.count == ctx.target {
        unsafe { core::ptr::copy_nonoverlapping(e as *const u8, ctx.copy.as_mut_ptr() as *mut u8, 32) };
        ctx.found = 1;
        return 1;
    }
    ctx.count += 1;
    0
}

unsafe extern "C" fn f32_check_directory_empty(e: *const u8, _dir_cluster: u32, _entry_off: u32, arg: *mut c_void) -> i32 {
    let ctx = unsafe { &mut *(arg as *mut DirEmptyCtx) };
    if *e == b'.' && (*e.add(1) == b' ' || *e.add(1) == b'.') {
        return 0;
    }
    ctx.has_entries = 1;
    return 1;
}

#[repr(C)]
struct FindCtx {
    needle: [u8; 13],
    found_entry: [u8; 32],
    found: i32,
    base_cluster: u32,
    parent_cluster: u32,
    entry_offset: u32,
}

#[repr(C)]
struct ReaddirCtx {
    target: i32,
    count: i32,
    copy: [u8; 32],
    found: i32,
}

#[repr(C)]
struct DirEmptyCtx {
    has_entries: i32,
}

unsafe extern "C" fn f32_walk_dir(fs: *mut Fat32Fs, dir_cluster: u32, cb: unsafe extern "C" fn(*const u8, u32, u32, *mut c_void) -> i32, arg: *mut c_void) -> i32 {
    let f = &mut *fs;
    let mut cbuf = [0u8; 4096];
    let mut cl = dir_cluster;
    let mut dir_off: u32 = 0;
    let mut guard: i32 = 0;
    while cl >= 2 && cl < F32_EOC && guard < 4096 {
        if f.cluster_bytes > core::mem::size_of::<[u8; 4096]>() as u32 {
            return -1;
        }
        if f32_read_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        let mut off: u32 = 0;
        while off + 32 <= f.cluster_bytes {
            let e = cbuf.as_ptr().add(off as usize);
            if *e == 0 {
                return 0;
            }
            if *e == 0xE5 {
                off += 32;
                continue;
            }
            let attr = *e.add(0x0B);
            if attr == 0x0F {
                off += 32;
                continue;
            }
            if attr & 0x08 != 0 {
                off += 32;
                continue;
            }
            if cb(e, cl, dir_off + off, arg) != 0 {
                return 0;
            }
            off += 32;
        }
        cl = f32_fat_entry(fs, cl);
        dir_off += f.cluster_bytes;
        guard += 1;
    }
    0
}

unsafe fn f32_read_dir_entry(fs: *mut Fat32Fs, dir_cluster: u32, entry_off: u32, out: *mut u8) -> i32 {
    let f = &mut *fs;
    let mut cbuf = [0u8; 4096];
    if f.cluster_bytes > core::mem::size_of::<[u8; 4096]>() as u32 {
        return -1;
    }
    let mut cl = dir_cluster;
    let mut skip = entry_off / f.cluster_bytes;
    for _ in 0..skip {
        cl = f32_fat_entry(fs, cl);
        if cl < 2 || cl >= F32_EOC {
            return -1;
        }
    }
    if cl < 2 || cl >= F32_EOC {
        return -1;
    }
    if f32_read_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let cl_off = (entry_off % f.cluster_bytes) as usize;
    if cl_off + 32 > cbuf.len() {
        return -1;
    }
    unsafe { memcpy(out as *mut c_void, cbuf.as_ptr().add(cl_off) as *const c_void, 32) };
    0
}

unsafe fn f32_write_dir_entry(fs: *mut Fat32Fs, dir_cluster: u32, entry_off: u32, entry: *const u8) -> i32 {
    let f = &mut *fs;
    let mut cbuf = [0u8; 4096];
    if f.cluster_bytes > core::mem::size_of::<[u8; 4096]>() as u32 {
        return -1;
    }
    let mut cl = dir_cluster;
    let mut skip = entry_off / f.cluster_bytes;
    for _ in 0..skip {
        cl = f32_fat_entry(fs, cl);
        if cl < 2 || cl >= F32_EOC {
            return -1;
        }
    }
    if cl < 2 || cl >= F32_EOC {
        return -1;
    }
    if f32_read_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let cl_off = (entry_off % f.cluster_bytes) as usize;
    if cl_off + 32 > cbuf.len() {
        return -1;
    }
    unsafe { memcpy(cbuf.as_mut_ptr().add(cl_off) as *mut c_void, entry as *const c_void, 32) };
    if f32_write_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    0
}

unsafe fn f32_find_free_slot(fs: *mut Fat32Fs, dir_cluster: u32, out_offset: *mut u32, prev_cluster: *mut u32) -> i32 {
    let f = &mut *fs;
    let mut cbuf = [0u8; 4096];
    let mut cl = dir_cluster;
    let mut dir_off: u32 = 0;
    let mut last: u32 = 0;
    while cl >= 2 && cl < F32_EOC {
        if f.cluster_bytes > core::mem::size_of::<[u8; 4096]>() as u32 {
            return -1;
        }
        if f32_read_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        let mut off: u32 = 0;
        while off + 32 <= f.cluster_bytes {
            let e = cbuf.as_ptr().add(off as usize);
            if *e == 0 || *e == 0xE5 {
                unsafe { core::ptr::write(out_offset, dir_off + off) };
                unsafe { core::ptr::write(prev_cluster, last) };
                return 1;
            }
            off += 32;
        }
        last = cl;
        dir_off += f.cluster_bytes;
        cl = f32_fat_entry(fs, cl);
    }
    unsafe { core::ptr::write(prev_cluster, last) };
    0
}

unsafe fn f32_grow_dir(fs: *mut Fat32Fs, prev_cluster: u32, new_offset: *mut u32) -> i32 {
    let f = &mut *fs;
    let new_cl = f32_alloc_cluster(fs);
    if new_cl == 0 {
        return VFS_ERR_NO_SPACE;
    }
    let mut buf: *mut u8 = kmalloc(f.cluster_bytes as usize) as *mut u8;
    if buf.is_null() {
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_NO_MEMORY;
    }
    unsafe { memset(buf as *mut c_void, 0, f.cluster_bytes as usize) };
    if f32_write_cluster(fs, new_cl, buf) != 0 {
        kfree(buf as *mut c_void);
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_IO;
    }
    kfree(buf as *mut c_void);
    if prev_cluster >= 2 && prev_cluster < F32_EOC {
        if f32_set_fat_entry(fs, prev_cluster, new_cl) != 0 {
            f32_set_fat_entry(fs, new_cl, 0);
            return VFS_ERR_IO;
        }
    }
    unsafe { core::ptr::write(new_offset, 0) };
    return 0;
}

unsafe fn f32_resolve_parent(fs: *mut Fat32Fs, path: *const c_char, parent_cluster: *mut u32, filename: *mut u8, filename_cap: usize) -> i32 {
    if fs.is_null() || path.is_null() || parent_cluster.is_null() || filename.is_null() || filename_cap < 2 {
        return VFS_ERR_INVALID;
    }
    let mut pathbuf = [0u8; 256];
    let pathlen = f32_copy_cstr(path, &mut pathbuf);
    let mut p: usize = 0;
    let end = pathlen;
    while p < end && pathbuf[p] == b'/' {
        p += 1;
    }
    if p >= end {
        return VFS_ERR_INVALID;
    }
    let mut last_slash: Option<usize> = None;
    let mut q = p;
    while q < end {
        if pathbuf[q] == b'/' {
            last_slash = Some(q);
        }
        q += 1;
    }
    let dir_end = last_slash.unwrap_or(p);
    let fn_start = last_slash.map(|s| s + 1).unwrap_or(p);
    let mut fn_len = 0usize;
    while fn_start + fn_len < end && fn_len + 1 < filename_cap && pathbuf[fn_start + fn_len] != 0 {
        *filename.add(fn_len) = pathbuf[fn_start + fn_len];
        fn_len += 1;
    }
    *filename.add(fn_len) = 0;
    if fn_start + fn_len < end || fn_len == 0 || f32_short_name_valid(filename as *const c_char) != 1 {
        return VFS_ERR_INVALID;
    }

    let mut dir_cluster = (*fs).root_cluster;
    let mut p = p;
    while p < dir_end {
        let comp_start = p;
        while p < dir_end && pathbuf[p] != b'/' {
            p += 1;
        }
        let n = p - comp_start;
        let mut comp = [0u8; 13];
        if n > 12 {
            return VFS_ERR_INVALID;
        }
        for i in 0..n {
            comp[i] = pathbuf[comp_start + i];
        }
        comp[n] = 0;
        if p < dir_end && pathbuf[p] != b'/' {
            return VFS_ERR_INVALID;
        }
        while p < dir_end && pathbuf[p] == b'/' {
            p += 1;
        }
        if n == 0 || f32_bstr_eq(&comp, b".") {
            continue;
        }
        if f32_bstr_eq(&comp, b"..") || f32_short_name_valid(comp.as_ptr() as *const c_char) != 1 {
            return VFS_ERR_INVALID;
        }
        f32_upper_bytes(&mut comp);
        let mut ctx = FindCtx {
            needle: [0u8; 13],
            found_entry: [0u8; 32],
            found: 0,
            base_cluster: dir_cluster,
            parent_cluster: 0,
            entry_offset: 0,
        };
        for i in 0..13 {
            ctx.needle[i] = comp[i];
        }
        ctx.found = 0;
        if f32_walk_dir(fs, dir_cluster, f32_find_cb, &mut ctx as *mut FindCtx as *mut c_void) != 0 {
            return VFS_ERR_IO;
        }
        if ctx.found == 0 {
            return VFS_ERR_NOT_FOUND;
        }
        let e = ctx.found_entry.as_ptr() as *const u8;
        if (*e.add(0x0B) & ATTR_DIR) == 0 {
            return VFS_ERR_NOT_DIRECTORY;
        }
        dir_cluster = f32_entry_cluster(e);
    }
    unsafe { core::ptr::write(parent_cluster, dir_cluster) };
    0
}

unsafe extern "C" fn f32_vfs_open(m: *mut VfsMount, path: *const c_char, out: *mut VfsFile) -> i32 {
    if m.is_null() || path.is_null() || out.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() || fs.valid != 1 {
        return VFS_ERR_OPERATION;
    }

    let mut pathbuf = [0u8; 256];
    let pathlen = f32_copy_cstr(path, &mut pathbuf);
    let mut end = pathlen;
    let mut p: usize = 0;
    while p < end && pathbuf[p] == b'/' {
        p += 1;
    }
    let mut dir_cluster = fs.root_cluster;
    let mut comp_cluster: u32 = 0;
    let mut comp_size: u32 = 0;
    let mut comp_is_dir: i32 = 1;
    let mut found_any: i32 = 0;
    let mut last_parent: u32 = 0;
    let mut last_off: u32 = 0;

    loop {
        while p < end && pathbuf[p] == b'/' {
            p += 1;
        }
        if p >= end {
            break;
        }
        let comp_start = p;
        while p < end && pathbuf[p] != b'/' {
            p += 1;
        }
        let comp_len = p - comp_start;
        let mut comp = [0u8; 13];
        if comp_len > 12 {
            return VFS_ERR_INVALID;
        }
        for i in 0..comp_len {
            comp[i] = pathbuf[comp_start + i];
        }
        comp[comp_len] = 0;
        if f32_bstr_eq(&comp, b".") || f32_bstr_eq(&comp, b"..") {
            continue;
        }
        if f32_short_name_valid(comp.as_ptr() as *const c_char) != 1 {
            return VFS_ERR_INVALID;
        }
        f32_upper_bytes(&mut comp);
        let mut ctx = FindCtx {
            needle: [0u8; 13],
            found_entry: [0u8; 32],
            found: 0,
            base_cluster: dir_cluster,
            parent_cluster: 0,
            entry_offset: 0,
        };
        for i in 0..13 {
            ctx.needle[i] = comp[i];
        }
        ctx.found = 0;
        if f32_walk_dir(fs, dir_cluster, f32_find_cb, &mut ctx as *mut FindCtx as *mut c_void) != 0 {
            return VFS_ERR_IO;
        }
        if ctx.found == 0 {
            return VFS_ERR_NOT_FOUND;
        }
        let e = ctx.found_entry.as_ptr() as *const u8;
        comp_cluster = f32_entry_cluster(e);
        comp_size = f32_entry_size(e);
        comp_is_dir = if (*e.add(0x0B) & ATTR_DIR) != 0 { 1 } else { 0 };
        found_any = 1;
        last_parent = dir_cluster;
        last_off = ctx.entry_offset;
        let mut next = p;
        while next < end && pathbuf[next] == b'/' {
            next += 1;
        }
        if next < end && comp_is_dir == 0 {
            return VFS_ERR_NOT_DIRECTORY;
        }
        dir_cluster = comp_cluster;
    }

    if found_any == 0 {
        unsafe { core::ptr::write_bytes(out as *mut u8, 0, core::mem::size_of::<VfsFile>()) };
        let o = &mut *out;
        o.mount = vms as *mut VfsMount as *mut c_void;
        o.fs_handle = core::ptr::null_mut();
        o.size = 0;
        o.file_type = VFS_TYPE_DIR;
        return 0;
    }

    let fh = kmalloc(core::mem::size_of::<Fat32FHandle>()) as *mut Fat32FHandle;
    if fh.is_null() {
        return VFS_ERR_NO_MEMORY;
    }
    let handle = &mut *fh;
    handle.first_cluster = comp_cluster;
    handle.parent_cluster = last_parent;
    handle.entry_offset = last_off;
    handle.size = if comp_is_dir == 1 { 0 } else { comp_size };

    let o = &mut *out;
    o.mount = vms as *mut VfsMount as *mut c_void;
    o.fs_handle = fh as *mut c_void;
    o.size = if comp_is_dir == 1 { 0 } else { comp_size as u64 };
    o.file_type = if comp_is_dir == 1 { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    return 0;
}

unsafe extern "C" fn f32_vfs_close(m: *mut VfsMount, f: *mut VfsFile) {
    let _ = m;
    if f.is_null() {
        return;
    }
    let fh = (*f).fs_handle;
    if !fh.is_null() {
        kfree(fh);
        (*f).fs_handle = core::ptr::null_mut();
    }
}

unsafe extern "C" fn f32_vfs_read(m: *mut VfsMount, f: *mut VfsFile, offset: u64, size: u64, buf: *mut c_void, got: *mut u64) -> i32 {
    if f.is_null() || buf.is_null() || got.is_null() {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(got, 0) };
    if (&*f).file_type != VFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() || fs.valid != 1 {
        return VFS_ERR_OPERATION;
    }
    let fh_ptr: *mut Fat32FHandle = (*f).fs_handle as *mut Fat32FHandle;
    let fh: &mut Fat32FHandle = unsafe { &mut *fh_ptr };
    if size == 0 {
        unsafe { core::ptr::write(got, 0) };
        return 0;
    }
    if offset >= fh.size as u64 {
        unsafe { core::ptr::write(got, 0) };
        return 0;
    }
    let avail = fh.size as u64 - offset;
    let mut remaining = size;
    if size > avail {
        remaining = avail;
    }
    let read_end = offset + remaining;
    let mut cl = fh.first_cluster;
    let mut chain_pos: u64 = 0;
    let mut got_total: u64 = 0;
    let mut cbuf = [0u8; 4096];
    let mut guard: i32 = 0;
    while remaining > 0 && cl >= 2 && cl < F32_EOC && guard < (1i32 << 20) {
        let csize = fs.cluster_bytes as u64;
        if csize > core::mem::size_of::<[u8; 4096]>() as u64 {
            return VFS_ERR_OPERATION;
        }
        if f32_read_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
            break;
        }
        let want_end = read_end;
        let cluster_end = chain_pos + csize;
        let copy_start = if chain_pos < offset { offset } else { chain_pos };
        let copy_end = if cluster_end > want_end { want_end } else { cluster_end };
        if copy_end > copy_start {
            let dest = (buf as *mut u8).add((copy_start - offset) as usize);
            let src = cbuf.as_ptr().add((copy_start - chain_pos) as usize);
            unsafe { memcpy(dest as *mut c_void, src as *const c_void, (copy_end - copy_start) as usize) };
            got_total += copy_end - copy_start;
            remaining -= copy_end - copy_start;
        }
        chain_pos = cluster_end;
        cl = f32_fat_entry(fs, cl);
        guard += 1;
    }
    unsafe { core::ptr::write(got, got_total) };
    if remaining == 0 {
        return 0;
    }
    VFS_ERR_IO
}

unsafe extern "C" fn f32_vfs_write(m: *mut VfsMount, f: *mut VfsFile, offset: u64, size: u64, buf: *const c_void, written: *mut u64) -> i32 {
    if f.is_null() || written.is_null() || (size != 0 && buf.is_null()) {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(written, 0) };
    if (&*f).file_type != VFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() {
        return VFS_ERR_OPERATION;
    }
    let blockdev: &BlockDevice = &*fs.dev;
    if blockdev.write.is_none() {
        return VFS_ERR_READ_ONLY;
    }
    if offset > 0xFFFF_FFFF || size > 0xFFFF_FFFF - offset {
        return VFS_ERR_LIMIT;
    }
    if size == 0 {
        return 0;
    }
    if fs.cluster_bytes > 4096 {
        return VFS_ERR_OPERATION;
    }
    let fh_ptr: *mut Fat32FHandle = (*f).fs_handle as *mut Fat32FHandle;
    let fh: &mut Fat32FHandle = unsafe { &mut *fh_ptr };
    let src = buf as *const u8;
    let mut remaining = size;
    let mut pos: u64 = 0;
    let mut cl = fh.first_cluster;
    let mut prev_cl: u32 = 0;
    let orig_first = fh.first_cluster;
    let orig_size = fh.size;
    let mut cbuf = [0u8; 4096];
    let mut want_end = offset + size;
    let mut guard: i32 = 0;

    while cl >= 2 && cl < F32_EOC && pos + fs.cluster_bytes as u64 <= offset && guard < (1i32 << 20) {
        prev_cl = cl;
        cl = f32_fat_entry(fs, cl);
        pos += fs.cluster_bytes as u64;
        guard += 1;
    }

    while remaining > 0 && guard < (1i32 << 20) {
        if cl < 2 || cl >= F32_EOC {
            let new_cl = f32_alloc_cluster(fs);
            if new_cl == 0 {
                break;
            }
            unsafe { memset(cbuf.as_mut_ptr() as *mut c_void, 0, fs.cluster_bytes as usize) };
            if f32_write_cluster(fs, new_cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
                f32_set_fat_entry(fs, new_cl, 0);
                break;
            }
            if prev_cl >= 2 && prev_cl < F32_EOC {
                f32_set_fat_entry(fs, prev_cl, new_cl);
            } else {
                fh.first_cluster = new_cl;
            }
            cl = new_cl;
        } else if f32_read_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
            break;
        }

        let cluster_end = pos + fs.cluster_bytes as u64;
        let copy_start = if pos < offset { offset } else { pos };
        let copy_end = if cluster_end < want_end { cluster_end } else { want_end };

        if copy_end > copy_start {
            let dest = cbuf.as_mut_ptr() as *mut u8;
            let d = (dest as *mut u8).add((copy_start - pos) as usize);
            let s = (src as *const u8).add((copy_start - offset) as usize);
            let n = (copy_end - copy_start) as usize;
            unsafe { memcpy(d as *mut c_void, s as *const c_void, n) };
            let done = copy_end - copy_start;
            remaining -= done;
            unsafe { core::ptr::write(written, (*written as u64).wrapping_add(done)) };
            if f32_write_cluster(fs, cl, cbuf.as_mut_ptr() as *mut u8) != 0 {
                break;
            }
        }

        prev_cl = cl;
        pos += fs.cluster_bytes as u64;
        cl = f32_fat_entry(fs, cl);
        guard += 1;
    }

    if (*written) > 0 {
        let new_size = offset + (*written);
        if new_size > fh.size as u64 {
            fh.size = new_size as u32;
            (&mut *f).size = new_size;
        }
        if f32_sync_dirent(fs, fh, orig_first, orig_size) != 0 {
            return VFS_ERR_IO;
        }
    }
    if (*written) > 0 {
        return 0;
    }
    VFS_ERR_IO
}

unsafe fn f32_sync_dirent(fs: *mut Fat32Fs, fh: *mut Fat32FHandle, orig_first: u32, orig_size: u32) -> i32 {
    if (*fh).first_cluster == orig_first && (*fh).size == orig_size {
        return 0;
    }
    let mut entry_buf = [0u8; 32];
    if f32_read_dir_entry(fs, (*fh).parent_cluster, (*fh).entry_offset, entry_buf.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    if (*fh).first_cluster != orig_first {
        f32_set_entry_cluster(entry_buf.as_mut_ptr() as *mut u8, (*fh).first_cluster);
    }
    if (*fh).size != orig_size {
        f32_set_entry_size(entry_buf.as_mut_ptr() as *mut u8, (*fh).size);
    }
    if f32_write_dir_entry(fs, (*fh).parent_cluster, (*fh).entry_offset, entry_buf.as_ptr()) != 0 {
        return VFS_ERR_IO;
    }
    0
}

unsafe extern "C" fn f32_vfs_truncate(m: *mut VfsMount, f: *mut VfsFile, size: u64) -> i32 {
    if m.is_null() || f.is_null() || (&*f).fs_handle.is_null() {
        return VFS_ERR_INVALID;
    }
    if (&*f).file_type != VFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    if size != 0 {
        return VFS_ERR_LIMIT;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() {
        return VFS_ERR_OPERATION;
    }
    let blockdev: &BlockDevice = &*fs.dev;
    if blockdev.write.is_none() {
        return VFS_ERR_READ_ONLY;
    }
    let fh_ptr: *mut Fat32FHandle = (*f).fs_handle as *mut Fat32FHandle;
    let fh: &mut Fat32FHandle = unsafe { &mut *fh_ptr };
    let old_cluster = fh.first_cluster;
    if old_cluster < 2 || old_cluster >= F32_EOC {
        fh.first_cluster = 0;
        fh.size = 0;
        (&mut *f).size = 0;
        return 0;
    }
    let mut entry = [0u8; 32];
    if f32_read_dir_entry(fs, fh.parent_cluster, fh.entry_offset, entry.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    f32_set_entry_cluster(entry.as_mut_ptr() as *mut u8, 0);
    f32_set_entry_size(entry.as_mut_ptr() as *mut u8, 0);
    if f32_write_dir_entry(fs, fh.parent_cluster, fh.entry_offset, entry.as_ptr()) != 0 {
        return VFS_ERR_IO;
    }
    fh.first_cluster = 0;
    fh.size = 0;
    (&mut *f).size = 0;
    if f32_free_chain(fs, old_cluster) == 0 {
        return 0;
    }
    VFS_ERR_IO
}

unsafe extern "C" fn f32_vfs_readdir(m: *mut VfsMount, path: *const c_char, idx: i32, name: *mut c_char, name_cap: usize, file_type: *mut u32) -> i32 {
    if m.is_null() || path.is_null() || name.is_null() || name_cap == 0 || file_type.is_null() || idx < 0 {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() || fs.valid != 1 {
        return VFS_ERR_OPERATION;
    }
    let mut dir_cluster = fs.root_cluster;
    let mut dr: VfsFile = unsafe { core::mem::zeroed() };
    if *path != 0 {
        let rc = unsafe { f32_vfs_open(m, path, &mut dr as *mut VfsFile) };
        if rc != 0 {
            return rc;
        }
        if dr.file_type != VFS_TYPE_DIR {
            unsafe { f32_vfs_close(m, &mut dr as *mut VfsFile) };
            return VFS_ERR_NOT_DIRECTORY;
        }
        if !dr.fs_handle.is_null() {
            let fh: &mut Fat32FHandle = unsafe { &mut *(dr.fs_handle as *mut Fat32FHandle) };
            dir_cluster = fh.first_cluster;
        } else {
            dir_cluster = fs.root_cluster;
        }
        unsafe { f32_vfs_close(m, &mut dr as *mut VfsFile) };
    }
    let mut ctx = ReaddirCtx { target: idx, count: 0, copy: [0u8; 32], found: 0 };
    if f32_walk_dir(fs, dir_cluster, f32_readdir_cb, &mut ctx as *mut ReaddirCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found == 0 {
        return VFS_READDIR_EOF;
    }
    f32_format_name(ctx.copy.as_ptr() as *const u8, name as *mut u8, name_cap);
    unsafe { core::ptr::write(file_type, if (ctx.copy[0x0B] & ATTR_DIR) != 0 { VFS_TYPE_DIR } else { VFS_TYPE_FILE }) };
    return 0;
}

unsafe extern "C" fn f32_vfs_stat(m: *mut VfsMount, path: *const c_char, size: *mut u64, file_type: *mut u32) -> i32 {
    let mut f: VfsFile = unsafe { core::mem::zeroed() };
    let rc = unsafe { f32_vfs_open(m, path, &mut f as *mut VfsFile) };
    if rc != 0 {
        return rc;
    }
    unsafe { core::ptr::write(size, f.size) };
    unsafe { core::ptr::write(file_type, f.file_type) };
    unsafe { f32_vfs_close(m, &mut f as *mut VfsFile) };
    return 0;
}

unsafe extern "C" fn f32_vfs_create(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() {
        return VFS_ERR_OPERATION;
    }
    let blockdev: &BlockDevice = &*fs.dev;
    if blockdev.write.is_none() {
        return VFS_ERR_READ_ONLY;
    }
    let mut filename = [0u8; 13];
    let mut parent_cluster: u32 = 0;
    let rc = unsafe { f32_resolve_parent(fs, path, &mut parent_cluster as *mut u32, filename.as_mut_ptr() as *mut u8, 13) };
    if rc != 0 {
        return rc;
    }
    let mut needle = [0u8; 13];
    for i in 0..13 {
        needle[i] = filename[i];
    }
    f32_upper_bytes(&mut needle);
    let mut ctx = FindCtx {
        needle: needle,
        found_entry: [0u8; 32],
        found: 0,
        base_cluster: parent_cluster,
        parent_cluster: 0,
        entry_offset: 0,
    };
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb, &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found != 0 {
        return VFS_ERR_EXISTS;
    }
    let mut slot_off: u32 = 0;
    let mut prev_cl: u32 = 0;
    let r = f32_find_free_slot(fs, parent_cluster, &mut slot_off, &mut prev_cl);
    if r == 0 {
        let rc2 = f32_grow_dir(fs, prev_cl, &mut slot_off);
        if rc2 != 0 {
            return rc2;
        }
    } else if r < 0 {
        return VFS_ERR_IO;
    }
    let mut entry = [0u8; 32];
    f32_to_83(filename.as_ptr() as *const c_char, entry.as_mut_ptr() as *mut u8);
    entry[0x0B] = 0x20;
    if f32_write_dir_entry(fs, parent_cluster, slot_off, entry.as_ptr()) == 0 {
        return 0;
    }
    VFS_ERR_IO
}

unsafe extern "C" fn f32_vfs_unlink(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() {
        return VFS_ERR_OPERATION;
    }
    let blockdev: &BlockDevice = &*fs.dev;
    if blockdev.write.is_none() {
        return VFS_ERR_READ_ONLY;
    }
    let mut filename = [0u8; 13];
    let mut parent_cluster: u32 = 0;
    let rc = unsafe { f32_resolve_parent(fs, path, &mut parent_cluster as *mut u32, filename.as_mut_ptr() as *mut u8, 13) };
    if rc != 0 {
        return rc;
    }
    let mut needle = [0u8; 13];
    for i in 0..13 {
        needle[i] = filename[i];
    }
    f32_upper_bytes(&mut needle);
    let mut ctx = FindCtx {
        needle: needle,
        found_entry: [0u8; 32],
        found: 0,
        base_cluster: parent_cluster,
        parent_cluster: 0,
        entry_offset: 0,
    };
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb, &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found == 0 {
        return VFS_ERR_NOT_FOUND;
    }
    if (ctx.found_entry[0x0B] & ATTR_DIR) != 0 {
        return VFS_ERR_IS_DIRECTORY;
    }
    let first_cl = f32_entry_cluster(ctx.found_entry.as_ptr() as *const u8);
    let mut entry_buf = [0u8; 32];
    unsafe { core::ptr::copy_nonoverlapping(ctx.found_entry.as_ptr() as *const u8, entry_buf.as_mut_ptr() as *mut u8, 32) };
    entry_buf[0] = 0xE5;
    if f32_write_dir_entry(fs, ctx.parent_cluster, ctx.entry_offset, entry_buf.as_ptr()) != 0 {
        return VFS_ERR_IO;
    }
    if first_cl >= 2 && first_cl < F32_EOC {
        if f32_free_chain(fs, first_cl) != 0 {
            return VFS_ERR_IO;
        }
    }
    return 0;
}

unsafe extern "C" fn f32_vfs_mkdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() {
        return VFS_ERR_OPERATION;
    }
    let blockdev: &BlockDevice = &*fs.dev;
    if blockdev.write.is_none() {
        return VFS_ERR_READ_ONLY;
    }
    let mut dirname = [0u8; 13];
    let mut parent_cluster: u32 = 0;
    let rc = unsafe { f32_resolve_parent(fs, path, &mut parent_cluster as *mut u32, dirname.as_mut_ptr() as *mut u8, 13) };
    if rc != 0 {
        return rc;
    }
    let mut needle = [0u8; 13];
    for i in 0..13 {
        needle[i] = dirname[i];
    }
    f32_upper_bytes(&mut needle);
    let mut ctx = FindCtx {
        needle: needle,
        found_entry: [0u8; 32],
        found: 0,
        base_cluster: parent_cluster,
        parent_cluster: 0,
        entry_offset: 0,
    };
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb, &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found != 0 {
        return VFS_ERR_EXISTS;
    }
    let mut slot_off: u32 = 0;
    let mut prev_cl: u32 = 0;
    let r = f32_find_free_slot(fs, parent_cluster, &mut slot_off, &mut prev_cl);
    if r == 0 {
        let rc2 = f32_grow_dir(fs, prev_cl, &mut slot_off);
        if rc2 != 0 {
            return rc2;
        }
    } else if r < 0 {
        return VFS_ERR_IO;
    }
    let new_cl = f32_alloc_cluster(fs);
    if new_cl == 0 {
        return VFS_ERR_NO_SPACE;
    }
    let mut dbuf: *mut u8 = kmalloc(fs.cluster_bytes as usize) as *mut u8;
    if dbuf.is_null() {
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_NO_MEMORY;
    }
    unsafe { memset(dbuf as *mut c_void, 0, fs.cluster_bytes as usize) };
    let dref = dbuf as *mut u8;
    unsafe { memset(dref as *mut c_void, b' ' as c_int, 11) };
    *dref = b'.';
    *dref.add(0x0B) = ATTR_DIR;
    f32_set_entry_cluster(dref, new_cl);
    let dref2 = dbuf.add(32);
    unsafe { memset(dref2 as *mut c_void, b' ' as c_int, 11) };
    *dref2 = b'.';
    *dref2.add(1) = b'.';
    *dref2.add(0x0B) = ATTR_DIR;
    f32_set_entry_cluster(dref2, parent_cluster);
    if f32_write_cluster(fs, new_cl, dbuf) != 0 {
        kfree(dbuf as *mut c_void);
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_IO;
    }
    kfree(dbuf as *mut c_void);
    let mut entry = [0u8; 32];
    f32_to_83(dirname.as_ptr() as *const c_char, entry.as_mut_ptr() as *mut u8);
    entry[0x0B] = ATTR_DIR;
    f32_set_entry_cluster(entry.as_mut_ptr() as *mut u8, new_cl);
    if f32_write_dir_entry(fs, parent_cluster, slot_off, entry.as_ptr()) != 0 {
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_IO;
    }
    return 0;
}

unsafe extern "C" fn f32_vfs_rmdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs = &mut *(vms.fs_data as *mut Fat32Fs);
    if fs.dev.is_null() {
        return VFS_ERR_OPERATION;
    }
    let blockdev: &BlockDevice = &*fs.dev;
    if blockdev.write.is_none() {
        return VFS_ERR_READ_ONLY;
    }
    let mut dirname = [0u8; 13];
    let mut parent_cluster: u32 = 0;
    let rc = unsafe { f32_resolve_parent(fs, path, &mut parent_cluster as *mut u32, dirname.as_mut_ptr() as *mut u8, 13) };
    if rc != 0 {
        return rc;
    }
    let mut needle = [0u8; 13];
    for i in 0..13 {
        needle[i] = dirname[i];
    }
    f32_upper_bytes(&mut needle);
    let mut ctx = FindCtx {
        needle: needle,
        found_entry: [0u8; 32],
        found: 0,
        base_cluster: parent_cluster,
        parent_cluster: 0,
        entry_offset: 0,
    };
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb, &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found == 0 {
        return VFS_ERR_NOT_FOUND;
    }
    if (ctx.found_entry[0x0B] & ATTR_DIR) == 0 {
        return VFS_ERR_NOT_DIRECTORY;
    }
    let first_cluster = f32_entry_cluster(ctx.found_entry.as_ptr() as *const u8);
    if first_cluster < 2 || first_cluster >= F32_EOC {
        return VFS_ERR_IO;
    }
    let mut empty = DirEmptyCtx { has_entries: 0 };
    if f32_walk_dir(fs, first_cluster, f32_check_directory_empty, &mut empty as *mut DirEmptyCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if empty.has_entries != 0 {
        return VFS_ERR_NOT_EMPTY;
    }
    let mut entry_buf = [0u8; 32];
    unsafe { core::ptr::copy_nonoverlapping(ctx.found_entry.as_ptr() as *const u8, entry_buf.as_mut_ptr() as *mut u8, 32) };
    entry_buf[0] = 0xE5;
    if f32_write_dir_entry(fs, ctx.parent_cluster, ctx.entry_offset, entry_buf.as_ptr()) != 0 {
        return VFS_ERR_IO;
    }
    if f32_free_chain(fs, first_cluster) == 0 {
        return 0;
    }
    VFS_ERR_IO
}

unsafe fn f32_entry_cluster(e: *const u8) -> u32 {
    let lo = (*e.add(0x1A) as u32) | ((*e.add(0x1B) as u32) << 8);
    let hi = (*e.add(0x14) as u32) | ((*e.add(0x15) as u32) << 8);
    (hi << 16) | lo
}

unsafe fn f32_entry_size(e: *const u8) -> u32 {
    (*e.add(0x1C) as u32) | ((*e.add(0x1D) as u32) << 8) | ((*e.add(0x1E) as u32) << 16) | ((*e.add(0x1F) as u32) << 24)
}

unsafe fn f32_set_entry_cluster(e: *mut u8, cl: u32) {
    unsafe {
        *e.add(0x1A) = (cl & 0xFF) as u8;
        *e.add(0x1B) = ((cl >> 8) & 0xFF) as u8;
        *e.add(0x14) = ((cl >> 16) & 0xFF) as u8;
        *e.add(0x15) = ((cl >> 24) & 0xFF) as u8;
    }
}

unsafe fn f32_set_entry_size(e: *mut u8, sz: u32) {
    unsafe {
        *e.add(0x1C) = (sz & 0xFF) as u8;
        *e.add(0x1D) = ((sz >> 8) & 0xFF) as u8;
        *e.add(0x1E) = ((sz >> 16) & 0xFF) as u8;
        *e.add(0x1F) = ((sz >> 24) & 0xFF) as u8;
    }
}

unsafe fn f32_format_name(e: *const u8, out: *mut u8, cap: usize) {
    let mut n: usize = 0;
    let mut base_len: usize = 0;
    while base_len < 8 && *e.add(base_len) != b' ' && *e.add(base_len) != 0 {
        base_len += 1;
    }
    let mut ext_len: usize = 0;
    while ext_len < 3 && *e.add(8 + ext_len) != b' ' && *e.add(8 + ext_len) != 0 {
        ext_len += 1;
    }
    let mut i: usize = 0;
    while i < base_len && n + 1 < cap {
        unsafe { core::ptr::write_volatile(out.add(n), *e.add(i)) };
        n += 1;
        i += 1;
    }
    if ext_len > 0 {
        if n + 1 < cap {
            unsafe { core::ptr::write_volatile(out.add(n), b'.') };
            n += 1;
        }
        let mut j: usize = 0;
        while j < ext_len && n + 1 < cap {
            unsafe { core::ptr::write_volatile(out.add(n), *e.add(8 + j)) };
            n += 1;
            j += 1;
        }
    }
    unsafe { core::ptr::write_volatile(out.add(n), 0) };
}

unsafe fn f32_to_83(name: *const c_char, out: *mut u8) {
    unsafe {
        let mut i: usize = 0;
        while i < 11 {
            unsafe { core::ptr::write_volatile(out.add(i), b' ') };
            i += 1;
        }
        let mut dot: usize = 0;
        let mut found = false;
        let mut j = 0;
        while j < 255 && *name.add(j) != 0 {
            if *name.add(j) == b'.' as c_char {
                dot = j;
                found = true;
            }
            j += 1;
        }
        let base_len = if found { dot } else { j };
        let base_len = if base_len > 8 { 8 } else { base_len };
        let mut ext_len: usize = 0;
        if found {
            let mut k = dot + 1;
            while k < 255 && *name.add(k) != 0 && ext_len < 3 {
                ext_len += 1;
                k += 1;
            }
        }
        let ext_len = if ext_len > 3 { 3 } else { ext_len };
        let mut n = 0;
        while n < base_len {
            unsafe { core::ptr::write_volatile(out.add(n), *name.add(n) as u8) };
            if *name.add(n) >= b'a' as c_char && *name.add(n) <= b'z' as c_char {
                unsafe { core::ptr::write_volatile(out.add(n), (*name.add(n) - 32) as u8) };
            }
            n += 1;
        }
        if found {
            let mut k = 0;
            while k < ext_len {
                unsafe { core::ptr::write_volatile(out.add(8 + k), *name.add(dot + 1 + k) as u8) };
                if *name.add(dot + 1 + k) >= b'a' as c_char && *name.add(dot + 1 + k) <= b'z' as c_char {
                    unsafe { core::ptr::write_volatile(out.add(8 + k), (*name.add(dot + 1 + k) - 32) as u8) };
                }
                k += 1;
            }
        }
    }
}

unsafe fn f32_short_name_valid(name: *const c_char) -> i32 {
    let len = f32_cstr_len(name);
    if len == 0 {
        return 0;
    }
    let mut base_len: usize = 0;
    let mut ext_len: usize = 0;
    let mut in_extension = false;
    let mut i = 0usize;
    while i < len {
        let c = *name.add(i);
        if c == b'.' as c_char {
            if in_extension || base_len == 0 {
                return 0;
            }
            in_extension = true;
            i += 1;
            continue;
        }
        let ok = (c >= b'a' as c_char && c <= b'z' as c_char) || (c >= b'A' as c_char && c <= b'Z' as c_char) || (c >= b'0' as c_char && c <= b'9' as c_char) || c == b'_' as c_char || c == b'-' as c_char || c == b'~' as c_char;
        if !ok {
            return 0;
        }
        if in_extension {
            ext_len += 1;
            if ext_len > 3 {
                return 0;
            }
        } else {
            base_len += 1;
            if base_len > 8 {
                return 0;
            }
        }
        i += 1;
    }
    if base_len == 0 {
        return 0;
    }
    if in_extension && ext_len == 0 {
        return 0;
    }
    return 1;
}
