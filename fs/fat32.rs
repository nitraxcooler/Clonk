//! FAT32 filesystem driver.
//! Rust port of `c/fs/fat32.c`.  Implements the `vfs_fs_ops` table so the
//! VFS layer can boot from and access a FAT32 volume.

use core::ffi::c_char;
use core::ptr;

use crate::fs::vfs::{VfsFile, VfsMount};
use crate::mm::mem::{memcpy, memset};
use crate::mm::heap::kmalloc;
use crate::support::string::{strcmp, strlen};
use crate::task::blockdev::{blockdev_read_sectors, blockdev_write_sectors,
                            blockdev_sector_size, blockdev_sector_count,
                            BlockDevice};

const F32_EOC: u32 = 0x0FFF_FFF8;
const ATTR_DIR: u8 = 0x10;
const F32_CLUSTER_MAX: usize = 4096;

// Re-exported error constants so this module is self-contained.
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

pub const VFS_TYPE_FILE: u32 = 0;
pub const VFS_TYPE_DIR: u32 = 1;
pub const VFS_READDIR_EOF: i32 = 1;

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
pub struct Fat32FHandle {
    pub first_cluster: u32,
    pub parent_cluster: u32,
    pub entry_offset: u32,
    pub size: u32,
}

type DirCb = unsafe extern "C" fn(*const u8, u32, u32, *mut c_void) -> i32;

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
struct Fat32DirEmptyCtx {
    has_entries: i32,
}

// ---- low-level entry helpers ----------------------------------------------

unsafe fn f32_entry_cluster(e: *const u8) -> u32 {
    let lo = *e.add(0x1A) as u32 | ((*e.add(0x1B) as u32) << 8);
    let hi = *e.add(0x14) as u32 | ((*e.add(0x15) as u32) << 8);
    (hi << 16) | lo
}

unsafe fn f32_entry_size(e: *const u8) -> u32 {
    *e.add(0x1C) as u32 | ((*e.add(0x1D) as u32) << 8)
        | ((*e.add(0x1E) as u32) << 16) | ((*e.add(0x1F) as u32) << 24)
}

unsafe fn f32_set_entry_cluster(e: *mut u8, cl: u32) {
    *e.add(0x1A) = (cl & 0xFF) as u8;
    *e.add(0x1B) = ((cl >> 8) & 0xFF) as u8;
    *e.add(0x14) = ((cl >> 16) & 0xFF) as u8;
    *e.add(0x15) = ((cl >> 24) & 0xFF) as u8;
}

unsafe fn f32_set_entry_size(e: *mut u8, sz: u32) {
    *e.add(0x1C) = (sz & 0xFF) as u8;
    *e.add(0x1D) = ((sz >> 8) & 0xFF) as u8;
    *e.add(0x1E) = ((sz >> 16) & 0xFF) as u8;
    *e.add(0x1F) = ((sz >> 24) & 0xFF) as u8;
}

unsafe fn f32_format_name(e: *const u8, out: *mut u8, cap: usize) {
    let mut n = 0usize;
    let mut base_len = 0usize;
    while base_len < 8 && *e.add(base_len) != b' ' && *e.add(base_len) != 0 {
        base_len += 1;
    }
    let mut ext_len = 0usize;
    while ext_len < 3 && *e.add(8 + ext_len) != b' ' && *e.add(8 + ext_len) != 0 {
        ext_len += 1;
    }
    let mut i = 0usize;
    while i < base_len && n + 1 < cap {
        *out.add(n) = *e.add(i);
        n += 1;
        i += 1;
    }
    if ext_len > 0 && n + 1 < cap {
        *out.add(n) = b'.';
        n += 1;
    }
    i = 0;
    while i < ext_len && n + 1 < cap {
        *out.add(n) = *e.add(8 + i);
        n += 1;
        i += 1;
    }
    *out.add(n) = 0;
}

unsafe fn f32_upper(s: *mut u8) {
    let mut i = 0usize;
    while *s.add(i) != 0 {
        let c = *s.add(i);
        if c >= b'a' && c <= b'z' {
            *s.add(i) = c - b'a' + b'A';
        }
        i += 1;
    }
}

unsafe fn f32_to_83(name: *const u8, out: *mut u8) {
    let mut i = 0usize;
    while i < 11 { *out.add(i) = b' '; i += 1; }

    let mut dot: usize = usize::MAX;
    let mut p = 0usize;
    while *name.add(p) != 0 {
        if *name.add(p) == b'.' { dot = p; }
        p += 1;
    }
    let name_len = p;
    let base_len = if dot == usize::MAX { name_len } else { dot };
    let base_len = if base_len > 8 { 8 } else { base_len };
    let ext_len = if dot == usize::MAX { 0 } else { name_len - dot - 1 };
    let ext_len = if ext_len > 3 { 3 } else { ext_len };

    i = 0;
    while i < base_len {
        let mut c = *name.add(i);
        if c >= b'a' && c <= b'z' { c -= 32; }
        *out.add(i) = c;
        i += 1;
    }
    if dot != usize::MAX {
        i = 0;
        while i < ext_len {
            let mut c = *name.add(dot + 1 + i);
            if c >= b'a' && c <= b'z' { c -= 32; }
            *out.add(8 + i) = c;
            i += 1;
        }
    }
}

unsafe fn f32_short_name_valid(name: *const u8) -> bool {
    if name.is_null() || *name == 0 { return false; }
    let mut base_len = 0usize;
    let mut ext_len = 0usize;
    let mut in_extension = false;
    let mut i = 0usize;
    while *name.add(i) != 0 {
        let c = *name.add(i);
        if c == b'.' {
            if in_extension || base_len == 0 { return false; }
            in_extension = true;
            i += 1;
            continue;
        }
        let allowed = (c >= b'a' && c <= b'z') || (c >= b'A' && c <= b'Z')
            || (c >= b'0' && c <= b'9') || c == b'_' || c == b'-' || c == b'~';
        if !allowed { return false; }
        if in_extension {
            ext_len += 1;
            if ext_len > 3 { return false; }
        } else {
            base_len += 1;
            if base_len > 8 { return false; }
        }
        i += 1;
    }
    base_len != 0 && (!in_extension || ext_len != 0)
}

// ---- cluster / FAT helpers ------------------------------------------------

unsafe fn f32_read_cluster(fs: *mut Fat32Fs, cluster: u32, buf: *mut u8) -> i32 {
    let first = (*fs).data_start_sector as u64
        + ((cluster as u64).saturating_sub(2)) * (*fs).sectors_per_cluster as u64;
    blockdev_read_sectors((*fs).dev, first, (*fs).sectors_per_cluster,
                          buf as *mut core::ffi::c_void)
}

unsafe fn f32_write_cluster(fs: *mut Fat32Fs, cluster: u32, buf: *const u8) -> i32 {
    let first = (*fs).data_start_sector as u64
        + ((cluster as u64).saturating_sub(2)) * (*fs).sectors_per_cluster as u64;
    blockdev_write_sectors((*fs).dev, first, (*fs).sectors_per_cluster,
                           buf as *const core::ffi::c_void)
}

unsafe fn f32_fat_entry(fs: *mut Fat32Fs, cluster: u32) -> u32 {
    let mut scratch = [0u8; 512];
    let fat_byte = (*fs).reserved_sectors as u64 * (*fs).bytes_per_sector as u64
        + cluster as u64 * 4;
    let sec = fat_byte / (*fs).bytes_per_sector as u64;
    let off = (fat_byte % (*fs).bytes_per_sector as u64) as u32;
    if blockdev_read_sectors((*fs).dev, sec, 1,
                             scratch.as_mut_ptr() as *mut core::ffi::c_void) != 0 {
        return 0;
    }
    let mut v = 0u32;
    memcpy(&mut v as *mut u32 as *mut core::ffi::c_void,
           scratch.as_ptr().add(off as usize) as *const core::ffi::c_void, 4);
    v & 0x0FFF_FFFF
}

unsafe fn f32_set_fat_entry(fs: *mut Fat32Fs, cluster: u32, value: u32) -> i32 {
    let mut scratch = [0u8; 512];
    let fat_byte = (*fs).reserved_sectors as u64 * (*fs).bytes_per_sector as u64
        + cluster as u64 * 4;
    let sec = fat_byte / (*fs).bytes_per_sector as u64;
    let off = (fat_byte % (*fs).bytes_per_sector as u64) as u32;
    let mut i = 0u32;
    while i < (*fs).fat_count as u32 {
        let fat_sec = sec + i as u64 * (*fs).fat_size_sectors as u64;
        if blockdev_read_sectors((*fs).dev, fat_sec, 1,
                                 scratch.as_mut_ptr() as *mut core::ffi::c_void) != 0 {
            return -1;
        }
        let mut orig = 0u32;
        memcpy(&mut orig as *mut u32 as *mut core::ffi::c_void,
               scratch.as_ptr().add(off as usize) as *const core::ffi::c_void, 4);
        let new_val = (orig & 0xF000_0000) | (value & 0x0FFF_FFFF);
        memcpy(scratch.as_mut_ptr().add(off as usize) as *mut core::ffi::c_void,
               &new_val as *const u32 as *const core::ffi::c_void, 4);
        if blockdev_write_sectors((*fs).dev, fat_sec, 1,
                                  scratch.as_ptr() as *const core::ffi::c_void) != 0 {
            return -1;
        }
        i += 1;
    }
    0
}

unsafe fn f32_alloc_cluster(fs: *mut Fat32Fs) -> u32 {
    let total_clusters = ((*fs).total_sectors as u64 - (*fs).data_start_sector as u64)
        / (*fs).sectors_per_cluster as u64;
    if total_clusters == 0 { return 0; }
    let mut last = (*fs).next_cluster;
    if last < 2 || last >= 2 + total_clusters as u32 { last = 2; }
    let mut cl = last;
    loop {
        if f32_fat_entry(fs, cl) == 0 {
            let mut next = cl + 1;
            if next >= 2 + total_clusters as u32 { next = 2; }
            if f32_set_fat_entry(fs, cl, F32_EOC) != 0 { return 0; }
            (*fs).next_cluster = next;
            return cl;
        }
        cl += 1;
        if cl >= 2 + total_clusters as u32 { cl = 2; }
        if cl == last { break; }
    }
    (*fs).next_cluster = 2;
    0
}

unsafe fn f32_free_chain(fs: *mut Fat32Fs, first_cluster: u32) -> i32 {
    let mut cl = first_cluster;
    let mut guard = 0i32;
    while cl >= 2 && cl < F32_EOC && guard < (1 << 20) {
        let next = f32_fat_entry(fs, cl);
        if next == 0 || f32_set_fat_entry(fs, cl, 0) != 0 { return -1; }
        if next >= 2 && next < F32_EOC {
            cl = next;
        } else {
            break;
        }
        guard += 1;
    }
    if guard >= (1 << 20) { -1 } else { 0 }
}

// ---- directory walking ----------------------------------------------------

unsafe fn f32_walk_dir(fs: *mut Fat32Fs, dir_cluster: u32, cb: DirCb,
                       arg: *mut c_void) -> i32 {
    let mut cbuf = [0u8; F32_CLUSTER_MAX];
    let mut cl = dir_cluster;
    let mut dir_off = 0u32;
    let mut guard = 0i32;
    while cl >= 2 && cl < F32_EOC && guard < 4096 {
        if (*fs).cluster_bytes as usize > cbuf.len() { return -1; }
        if f32_read_cluster(fs, cl, cbuf.as_mut_ptr()) != 0 { return -1; }
        let mut off = 0u32;
        while off + 32 <= (*fs).cluster_bytes {
            let e = cbuf.as_ptr().add(off as usize);
            if *e == 0x00 { return 0; }
            if *e == 0xE5 { off += 32; continue; }
            let attr = *e.add(0x0B);
            if attr == 0x0F { off += 32; continue; }
            if attr & 0x08 != 0 { off += 32; continue; }
            if cb(e, cl, dir_off + off, arg) != 0 { return 0; }
            off += 32;
        }
        cl = f32_fat_entry(fs, cl);
        dir_off += (*fs).cluster_bytes;
        guard += 1;
    }
    0
}

unsafe fn f32_read_dir_entry(fs: *mut Fat32Fs, dir_cluster: u32,
                             entry_off: u32, out: *mut u8) -> i32 {
    let mut cbuf = [0u8; F32_CLUSTER_MAX];
    if (*fs).cluster_bytes as usize > cbuf.len() { return -1; }
    let mut cl = dir_cluster;
    let mut skip = entry_off / (*fs).cluster_bytes;
    let mut i = 0u32;
    while i < skip {
        cl = f32_fat_entry(fs, cl);
        if cl < 2 || cl >= F32_EOC { return -1; }
        i += 1;
    }
    if cl < 2 || cl >= F32_EOC { return -1; }
    if f32_read_cluster(fs, cl, cbuf.as_mut_ptr()) != 0 { return -1; }
    memcpy(out as *mut core::ffi::c_void,
           cbuf.as_ptr().add((entry_off % (*fs).cluster_bytes) as usize)
               as *const core::ffi::c_void, 32);
    0
}

unsafe fn f32_write_dir_entry(fs: *mut Fat32Fs, dir_cluster: u32,
                              entry_off: u32, entry: *const u8) -> i32 {
    let mut cbuf = [0u8; F32_CLUSTER_MAX];
    if (*fs).cluster_bytes as usize > cbuf.len() { return -1; }
    let mut cl = dir_cluster;
    let mut skip = entry_off / (*fs).cluster_bytes;
    let mut i = 0u32;
    while i < skip {
        cl = f32_fat_entry(fs, cl);
        if cl < 2 || cl >= F32_EOC { return -1; }
        i += 1;
    }
    if cl < 2 || cl >= F32_EOC { return -1; }
    if f32_read_cluster(fs, cl, cbuf.as_mut_ptr()) != 0 { return -1; }
    memcpy(cbuf.as_mut_ptr().add((entry_off % (*fs).cluster_bytes) as usize)
               as *mut core::ffi::c_void,
           entry as *const core::ffi::c_void, 32);
    f32_write_cluster(fs, cl, cbuf.as_ptr())
}

// ---- directory entry search callback -------------------------------------

unsafe extern "C" fn f32_find_cb(e: *const u8, _dir_cluster: u32,
                                 entry_off: u32, arg: *mut c_void) -> i32 {
    let c = &mut *(arg as *mut FindCtx);
    let mut ondisk = [0u8; 13];
    f32_format_name(e, ondisk.as_mut_ptr(), ondisk.len());
    if strcmp(c.needle.as_ptr() as *const c_char,
              ondisk.as_ptr() as *const c_char) == 0 {
        memcpy(c.found_entry.as_mut_ptr() as *mut core::ffi::c_void,
               e as *const core::ffi::c_void, 32);
        c.found = 1;
        c.parent_cluster = c.base_cluster;
        c.entry_offset = entry_off;
        return 1;
    }
    0
}

// ---- path resolution ------------------------------------------------------

unsafe fn f32_resolve_parent(fs: *mut Fat32Fs, path: *const c_char,
                             parent_cluster: *mut u32,
                             filename: *mut u8, filename_cap: usize) -> i32 {
    if fs.is_null() || path.is_null() || parent_cluster.is_null()
        || filename.is_null() || filename_cap < 2 {
        return VFS_ERR_INVALID;
    }
    let mut p = path;
    while *p as u8 == b'/' { p = p.add(1); }
    if *p == 0 { return VFS_ERR_INVALID; }

    let mut last_slash: *const c_char = ptr::null();
    let mut q = p;
    while *q != 0 {
        if *q as u8 == b'/' { last_slash = q; }
        q = q.add(1);
    }

    let fn_start = if last_slash.is_null() { p } else { last_slash.add(1) };
    let mut fn_len = 0usize;
    while *fn_start.add(fn_len) != 0 && fn_len < filename_cap - 1 {
        *filename.add(fn_len) = *fn_start.add(fn_len) as u8;
        fn_len += 1;
    }
    *filename.add(fn_len) = 0;
    if *fn_start.add(fn_len) != 0 || fn_len == 0
        || !f32_short_name_valid(filename) {
        return VFS_ERR_INVALID;
    }

    p = path;
    while *p as u8 == b'/' { p = p.add(1); }
    let dir_end = if last_slash.is_null() { p } else { last_slash };

    let mut dir_cluster = (*fs).root_cluster;
    while p < dir_end {
        let mut comp = [0u8; 13];
        let mut n = 0usize;
        while p < dir_end && *p as u8 != b'/' && n < 12 {
            comp[n] = *p as u8;
            n += 1;
            p = p.add(1);
        }
        if p < dir_end && *p as u8 != b'/' { return VFS_ERR_INVALID; }
        comp[n] = 0;
        while p < dir_end && *p as u8 == b'/' { p = p.add(1); }
        if n == 0 || strcmp(comp.as_ptr() as *const c_char,
                            b".\0".as_ptr() as *const c_char) == 0 {
            continue;
        }
        if strcmp(comp.as_ptr() as *const c_char,
                  b"..\0".as_ptr() as *const c_char) == 0
            || !f32_short_name_valid(comp.as_ptr()) {
            return VFS_ERR_INVALID;
        }
        f32_upper(comp.as_mut_ptr());

        let mut fc: FindCtx = core::mem::zeroed();
        memcpy(fc.needle.as_mut_ptr() as *mut core::ffi::c_void,
               comp.as_ptr() as *const core::ffi::c_void, comp.len());
        fc.found = 0;
        fc.base_cluster = dir_cluster;
        if f32_walk_dir(fs, dir_cluster, f32_find_cb,
                        &mut fc as *mut FindCtx as *mut c_void) != 0 {
            return VFS_ERR_IO;
        }
        if !fc.found { return VFS_ERR_NOT_FOUND; }
        let e = fc.found_entry.as_ptr();
        if (*e.add(0x0B) & ATTR_DIR) == 0 { return VFS_ERR_NOT_DIRECTORY; }
        dir_cluster = f32_entry_cluster(e);
    }

    *parent_cluster = dir_cluster;
    0
}

// ---- VFS ops --------------------------------------------------------------

unsafe fn f32_vfs_open(m: *mut VfsMount, path: *const c_char,
                       out: *mut VfsFile) -> i32 {
    if m.is_null() || path.is_null() || out.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut p = path;
    let mut dir_cluster = (*fs).root_cluster;
    let mut comp_cluster: u32 = 0;
    let mut comp_size: u32 = 0;
    let mut comp_is_dir: i32 = 1;
    let mut found_any = 0;
    let mut last_parent = 0u32;
    let mut last_off = 0u32;

    loop {
        while *p as u8 == b'/' { p = p.add(1); }
        if *p == 0 { break; }

        let mut comp = [0u8; 13];
        let mut n = 0usize;
        while *p != 0 && *p as u8 != b'/' {
            if n >= 12 { return VFS_ERR_INVALID; }
            comp[n] = *p as u8;
            n += 1;
            p = p.add(1);
        }
        comp[n] = 0;

        if strcmp(comp.as_ptr() as *const c_char, b".\0".as_ptr() as *const c_char) == 0
            || strcmp(comp.as_ptr() as *const c_char, b"..\0".as_ptr() as *const c_char) == 0 {
            continue;
        }
        if !f32_short_name_valid(comp.as_ptr()) { return VFS_ERR_INVALID; }
        f32_upper(comp.as_mut_ptr());

        let mut ctx: FindCtx = core::mem::zeroed();
        memcpy(ctx.needle.as_mut_ptr() as *mut core::ffi::c_void,
               comp.as_ptr() as *const core::ffi::c_void, comp.len());
        ctx.found = 0;
        ctx.base_cluster = dir_cluster;
        if f32_walk_dir(fs, dir_cluster, f32_find_cb,
                        &mut ctx as *mut FindCtx as *mut c_void) != 0 {
            return VFS_ERR_IO;
        }
        if !ctx.found { return VFS_ERR_NOT_FOUND; }

        let e = ctx.found_entry.as_ptr();
        comp_cluster = f32_entry_cluster(e);
        comp_size = f32_entry_size(e);
        comp_is_dir = if (*e.add(0x0B) & ATTR_DIR) != 0 { 1 } else { 0 };
        found_any = 1;

        last_parent = dir_cluster;
        last_off = ctx.entry_offset;

        let mut next = p;
        while *next as u8 == b'/' { next = next.add(1); }
        if *next != 0 && comp_is_dir == 0 { return VFS_ERR_NOT_DIRECTORY; }
        dir_cluster = comp_cluster;
    }

    if !found_any {
        (*out).mount = m;
        (*out).size = 0;
        (*out).file_type = VFS_TYPE_DIR;
        (*out).fs_handle = ptr::null_mut();
        return 0;
    }

    let fh = kmalloc(core::mem::size_of::<Fat32FHandle>()) as *mut Fat32FHandle;
    if fh.is_null() { return VFS_ERR_NO_MEMORY; }
    (*fh).first_cluster = comp_cluster;
    (*fh).parent_cluster = last_parent;
    (*fh).entry_offset = last_off;
    (*fh).size = if comp_is_dir != 0 { 0 } else { comp_size };

    (*out).mount = m;
    (*out).fs_handle = fh as *mut core::ffi::c_void;
    (*out).size = if comp_is_dir != 0 { 0 } else { comp_size };
    (*out).file_type = if comp_is_dir != 0 { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    0
}

unsafe extern "C" fn f32_vfs_close(_m: *mut VfsMount, f: *mut VfsFile) {
    if f.is_null() { return; }
    if !(*f).fs_handle.is_null() {
        kfree((*f).fs_handle);
        (*f).fs_handle = ptr::null_mut();
    }
}

unsafe extern "C" fn f32_vfs_read(m: *mut VfsMount, f: *mut VfsFile, offset: u64,
                                  size: u64, buf: *mut core::ffi::c_void,
                                  got: *mut u64) -> i32 {
    let fs = (*m).fs_data as *mut Fat32Fs;
    if f.is_null() || buf.is_null() || got.is_null() { return VFS_ERR_INVALID; }
    *got = 0;
    if (*f).file_type != VFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    if (*f).fs_handle.is_null() || fs.is_null() { return VFS_ERR_INVALID; }
    if size == 0 { return 0; }
    if offset >= (*f).size { return 0; }

    let mut avail = (*f).size - offset;
    if size > avail { size = avail; }

    let fh = (*f).fs_handle as *mut Fat32FHandle;
    let mut cl = (*fh).first_cluster;
    let mut remaining = size;
    let mut chain_pos = 0u64;
    let mut cbuf = [0u8; F32_CLUSTER_MAX];
    let mut guard = 0i32;

    while remaining > 0 && cl >= 2 && cl < F32_EOC && guard < (1 << 20) {
        let csize = (*fs).cluster_bytes as u64;
        if csize > cbuf.len() as u64 { return VFS_ERR_OPERATION; }
        if f32_read_cluster(fs, cl, cbuf.as_mut_ptr()) != 0 { break; }
        let want_end = offset + size;
        let cluster_end = chain_pos + csize;
        let mut copy_start = chain_pos;
        if copy_start < offset { copy_start = offset; }
        let mut copy_end = cluster_end;
        if copy_end > want_end { copy_end = want_end; }
        if copy_end > copy_start {
            memcpy(buf.add((copy_start - offset) as usize) as *mut core::ffi::c_void,
                   cbuf.as_ptr().add((copy_start - chain_pos) as usize)
                       as *const core::ffi::c_void,
                   (copy_end - copy_start) as usize);
            remaining -= copy_end - copy_start;
        }
        chain_pos = cluster_end;
        cl = f32_fat_entry(fs, cl);
        guard += 1;
    }
    *got = size - remaining;
    if remaining == 0 { 0 } else { VFS_ERR_IO }
}

unsafe fn f32_sync_dirent(fs: *mut Fat32Fs, fh: *mut Fat32FHandle,
                          orig_first: u32, orig_size: u32) -> i32 {
    if (*fh).first_cluster == orig_first && (*fh).size == orig_size { return 0; }
    let mut entry_buf = [0u8; 32];
    if f32_read_dir_entry(fs, (*fh).parent_cluster, (*fh).entry_offset,
                          entry_buf.as_mut_ptr()) != 0 {
        return VFS_ERR_IO;
    }
    if (*fh).first_cluster != orig_first {
        f32_set_entry_cluster(entry_buf.as_mut_ptr(), (*fh).first_cluster);
    }
    if (*fh).size != orig_size {
        f32_set_entry_size(entry_buf.as_mut_ptr(), (*fh).size);
    }
    if f32_write_dir_entry(fs, (*fh).parent_cluster, (*fh).entry_offset,
                           entry_buf.as_ptr()) == 0 { 0 } else { VFS_ERR_IO }
}

unsafe extern "C" fn f32_vfs_write(m: *mut VfsMount, f: *mut VfsFile, offset: u64,
                                   size: u64, buf: *const core::ffi::c_void,
                                   written: *mut u64) -> i32 {
    let fs = (*m).fs_data as *mut Fat32Fs;
    if f.is_null() || written.is_null() || (size != 0 && buf.is_null()) {
        return VFS_ERR_INVALID;
    }
    *written = 0;
    if (*f).file_type != VFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    if (*f).fs_handle.is_null() || fs.is_null() { return VFS_ERR_INVALID; }
    let dev = (*fs).dev;
    if dev.is_null() || (*dev).read.is_none() { return VFS_ERR_READ_ONLY; }
    if offset > u32::MAX as u64 || size > u32::MAX as u64 - offset {
        return VFS_ERR_LIMIT;
    }
    if size == 0 { return 0; }
    if (*fs).cluster_bytes > 4096 { return VFS_ERR_OPERATION; }

    let fh = (*f).fs_handle as *mut Fat32FHandle;
    let src = buf as *const u8;
    let mut remaining = size;
    let mut pos = 0u64;
    let mut cl = (*fh).first_cluster;
    let mut prev_cl = 0u32;
    let orig_first = (*fh).first_cluster;
    let orig_size = (*fh).size;
    let mut guard = 0i32;

    while cl >= 2 && cl < F32_EOC && pos + (*fs).cluster_bytes as u64 <= offset
        && guard < (1 << 20) {
        prev_cl = cl;
        cl = f32_fat_entry(fs, cl);
        pos += (*fs).cluster_bytes as u64;
        guard += 1;
    }

    let want_end = offset + size;
    while remaining > 0 && guard < (1 << 20) {
        if cl < 2 || cl >= F32_EOC {
            let new_cl = f32_alloc_cluster(fs);
            if new_cl == 0 { break; }
            let mut cbuf = [0u8; F32_CLUSTER_MAX];
            memset(cbuf.as_mut_ptr() as *mut core::ffi::c_void, 0,
                   (*fs).cluster_bytes as usize);
            if f32_write_cluster(fs, new_cl, cbuf.as_ptr()) != 0 {
                f32_set_fat_entry(fs, new_cl, 0);
                break;
            }
            if prev_cl >= 2 && prev_cl < F32_EOC {
                f32_set_fat_entry(fs, prev_cl, new_cl);
            } else {
                (*fh).first_cluster = new_cl;
            }
            cl = new_cl;
        } else {
            let mut cbuf = [0u8; F32_CLUSTER_MAX];
            if f32_read_cluster(fs, cl, cbuf.as_mut_ptr()) != 0 { break; }
            let cluster_end = pos + (*fs).cluster_bytes as u64;
            let copy_start = if pos < offset { offset } else { pos };
            let copy_end = if cluster_end < want_end { cluster_end } else { want_end };
            if copy_end > copy_start {
                memcpy(cbuf.as_mut_ptr().add((copy_start - pos) as usize)
                           as *mut core::ffi::c_void,
                       src.add((copy_start - offset) as usize)
                           as *const core::ffi::c_void,
                       (copy_end - copy_start) as usize);
                let done = copy_end - copy_start;
                remaining -= done;
                *written += done;
                if f32_write_cluster(fs, cl, cbuf.as_ptr()) != 0 { break; }
            }
            prev_cl = cl;
            pos = cluster_end;
            cl = f32_fat_entry(fs, cl);
        }
        guard += 1;
    }

    if *written > 0 {
        let new_size = offset + *written;
        if new_size > (*fh).size as u64 {
            (*fh).size = new_size as u32;
            (*f).size = new_size;
        }
        if f32_sync_dirent(fs, fh, orig_first, orig_size) != 0 {
            return VFS_ERR_IO;
        }
    }
    if *written > 0 { 0 } else { VFS_ERR_IO }
}

unsafe extern "C" fn f32_vfs_truncate(m: *mut VfsMount, f: *mut VfsFile,
                                      size: u64) -> i32 {
    if m.is_null() || f.is_null() || (*f).fs_handle.is_null() {
        return VFS_ERR_INVALID;
    }
    if (*f).file_type != VFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    if size != 0 { return VFS_ERR_LIMIT; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).dev.is_null() { return VFS_ERR_OPERATION; }
    let dev = (*fs).dev;
    if (*dev).write.is_none() { return VFS_ERR_READ_ONLY; }

    let fh = (*f).fs_handle as *mut Fat32FHandle;
    let old_cluster = (*fh).first_cluster;
    if old_cluster < 2 || old_cluster >= F32_EOC {
        (*fh).first_cluster = 0;
        (*fh).size = 0;
        (*f).size = 0;
        return 0;
    }
    let mut entry = [0u8; 32];
    if f32_read_dir_entry(fs, (*fh).parent_cluster, (*fh).entry_offset,
                          entry.as_mut_ptr()) != 0 { return VFS_ERR_IO; }
    f32_set_entry_cluster(entry.as_mut_ptr(), 0);
    f32_set_entry_size(entry.as_mut_ptr(), 0);
    if f32_write_dir_entry(fs, (*fh).parent_cluster, (*fh).entry_offset,
                           entry.as_ptr()) != 0 { return VFS_ERR_IO; }
    (*fh).first_cluster = 0;
    (*fh).size = 0;
    (*f).size = 0;
    if f32_free_chain(fs, old_cluster) == 0 { 0 } else { VFS_ERR_IO }
}

unsafe extern "C" fn f32_vfs_readdir(m: *mut VfsMount, path: *const c_char,
                                     idx: i32, name: *mut c_char,
                                     name_cap: usize, file_type: *mut u32) -> i32 {
    if m.is_null() || path.is_null() || name.is_null() || name_cap == 0
        || file_type.is_null() || idx < 0 { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }

    let mut dir_cluster = (*fs).root_cluster;
    let mut p = path;
    while *p as u8 == b'/' { p = p.add(1); }
    if *p != 0 {
        let mut dr: VfsFile = core::mem::zeroed();
        let rc = f32_vfs_open(m, path, &mut dr);
        if rc != 0 { return rc; }
        if dr.file_type != VFS_TYPE_DIR {
            f32_vfs_close(m, &mut dr);
            return VFS_ERR_NOT_DIRECTORY;
        }
        if !dr.fs_handle.is_null() {
            dir_cluster = (*(dr.fs_handle as *mut Fat32FHandle)).first_cluster;
        } else {
            dir_cluster = (*fs).root_cluster;
        }
        f32_vfs_close(m, &mut dr);
    }

    let mut ctx: ReaddirCtx = core::mem::zeroed();
    ctx.target = idx;
    if f32_walk_dir(fs, dir_cluster, f32_readdir_cb,
                    &mut ctx as *mut ReaddirCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if !ctx.found { return VFS_READDIR_EOF; }
    f32_format_name(ctx.copy.as_ptr(), name as *mut u8, name_cap);
    *file_type = if (ctx.copy[0x0B] & ATTR_DIR) != 0 { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    0
}

unsafe extern "C" fn f32_vfs_stat(m: *mut VfsMount, path: *const c_char,
                                  size: *mut u64, file_type: *mut u32) -> i32 {
    let mut f: VfsFile = core::mem::zeroed();
    let rc = f32_vfs_open(m, path, &mut f);
    if rc != 0 { return rc; }
    *size = f.size;
    *file_type = f.file_type;
    f32_vfs_close(m, &mut f);
    0
}

unsafe extern "C" fn f32_vfs_create(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).dev.is_null() { return VFS_ERR_OPERATION; }
    let dev = (*fs).dev;
    if (*dev).write.is_none() { return VFS_ERR_READ_ONLY; }

    let mut filename = [0u8; 13];
    let mut parent_cluster = 0u32;
    let rc = f32_resolve_parent(fs, path, &mut parent_cluster,
                                filename.as_mut_ptr(), filename.len());
    if rc != 0 { return rc; }

    let mut needle = [0u8; 13];
    memcpy(needle.as_mut_ptr() as *mut core::ffi::c_void,
           filename.as_ptr() as *const core::ffi::c_void, filename.len());
    f32_upper(needle.as_mut_ptr());

    let mut ctx: FindCtx = core::mem::zeroed();
    memcpy(ctx.needle.as_mut_ptr() as *mut core::ffi::c_void,
           needle.as_ptr() as *const core::ffi::c_void, needle.len());
    ctx.found = 0;
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb,
                    &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found != 0 { return VFS_ERR_EXISTS; }

    let mut slot_off = 0u32;
    let mut prev_cl = 0u32;
    let r = f32_find_free_slot(fs, parent_cluster, &mut slot_off, &mut prev_cl);
    if r == 0 {
        let rc = f32_grow_dir(fs, prev_cl, &mut slot_off);
        if rc != 0 { return rc; }
    } else if r < 0 { return VFS_ERR_IO; }

    let mut entry = [0u8; 32];
    memset(entry.as_mut_ptr() as *mut core::ffi::c_void, 0, entry.len());
    f32_to_83(filename.as_ptr(), entry.as_mut_ptr());
    entry[0x0B] = 0x20;
    if f32_write_dir_entry(fs, parent_cluster, slot_off, entry.as_ptr()) == 0 {
        0
    } else { VFS_ERR_IO }
}

unsafe extern "C" fn f32_vfs_unlink(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).dev.is_null() { return VFS_ERR_OPERATION; }
    let dev = (*fs).dev;
    if (*dev).write.is_none() { return VFS_ERR_READ_ONLY; }

    let mut filename = [0u8; 13];
    let mut parent_cluster = 0u32;
    let rc = f32_resolve_parent(fs, path, &mut parent_cluster,
                                filename.as_mut_ptr(), filename.len());
    if rc != 0 { return rc; }

    let mut needle = [0u8; 13];
    memcpy(needle.as_mut_ptr() as *mut core::ffi::c_void,
           filename.as_ptr() as *const core::ffi::c_void, filename.len());
    f32_upper(needle.as_mut_ptr());

    let mut ctx: FindCtx = core::mem::zeroed();
    memcpy(ctx.needle.as_mut_ptr() as *mut core::ffi::c_void,
           needle.as_ptr() as *const core::ffi::c_void, needle.len());
    ctx.found = 0;
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb,
                    &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found == 0 { return VFS_ERR_NOT_FOUND; }
    if (ctx.found_entry[0x0B] & ATTR_DIR) != 0 { return VFS_ERR_IS_DIRECTORY; }

    let first_cl = f32_entry_cluster(ctx.found_entry.as_ptr());
    let mut entry_buf = [0u8; 32];
    memcpy(entry_buf.as_mut_ptr() as *mut core::ffi::c_void,
           ctx.found_entry.as_ptr() as *const core::ffi::c_void, 32);
    entry_buf[0] = 0xE5;
    if f32_write_dir_entry(fs, ctx.parent_cluster, ctx.entry_offset,
                           entry_buf.as_ptr()) != 0 { return VFS_ERR_IO; }
    if first_cl >= 2 && first_cl < F32_EOC
        && f32_free_chain(fs, first_cl) != 0 { return VFS_ERR_IO; }
    0
}

unsafe extern "C" fn f32_check_directory_empty(e: *const u8,
                                                _dir_cluster: u32,
                                                _entry_offset: u32,
                                                arg: *mut c_void) -> i32 {
    let ctx = &mut *(arg as *mut Fat32DirEmptyCtx);
    if *e == 0x2E && (*e.add(1) == b' ' || *e.add(1) == b'.') { return 0; }
    ctx.has_entries = 1;
    1
}

unsafe extern "C" fn f32_vfs_rmdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).dev.is_null() { return VFS_ERR_OPERATION; }
    let dev = (*fs).dev;
    if (*dev).write.is_none() { return VFS_ERR_READ_ONLY; }

    let mut dirname = [0u8; 13];
    let mut parent_cluster = 0u32;
    let rc = f32_resolve_parent(fs, path, &mut parent_cluster,
                                dirname.as_mut_ptr(), dirname.len());
    if rc != 0 { return rc; }

    let mut needle = [0u8; 13];
    memcpy(needle.as_mut_ptr() as *mut core::ffi::c_void,
           dirname.as_ptr() as *const core::ffi::c_void, dirname.len());
    f32_upper(needle.as_mut_ptr());

    let mut ctx: FindCtx = core::mem::zeroed();
    memcpy(ctx.needle.as_mut_ptr() as *mut core::ffi::c_void,
           needle.as_ptr() as *const core::ffi::c_void, needle.len());
    ctx.found = 0;
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb,
                    &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found == 0 { return VFS_ERR_NOT_FOUND; }
    if (ctx.found_entry[0x0B] & ATTR_DIR) == 0 { return VFS_ERR_NOT_DIRECTORY; }

    let first_cluster = f32_entry_cluster(ctx.found_entry.as_ptr());
    if first_cluster < 2 || first_cluster >= F32_EOC { return VFS_ERR_IO; }
    let mut empty: Fat32DirEmptyCtx = core::mem::zeroed();
    if f32_walk_dir(fs, first_cluster, f32_check_directory_empty,
                    &mut empty as *mut Fat32DirEmptyCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if empty.has_entries != 0 { return VFS_ERR_NOT_EMPTY; }

    let mut entry_buf = [0u8; 32];
    memcpy(entry_buf.as_mut_ptr() as *mut core::ffi::c_void,
           ctx.found_entry.as_ptr() as *const core::ffi::c_void, 32);
    entry_buf[0] = 0xE5;
    if f32_write_dir_entry(fs, ctx.parent_cluster, ctx.entry_offset,
                           entry_buf.as_ptr()) != 0 { return VFS_ERR_IO; }
    if f32_free_chain(fs, first_cluster) == 0 { 0 } else { VFS_ERR_IO }
}

unsafe extern "C" fn f32_vfs_mkdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut Fat32Fs;
    if fs.is_null() || (*fs).dev.is_null() { return VFS_ERR_OPERATION; }
    let dev = (*fs).dev;
    if (*dev).write.is_none() { return VFS_ERR_READ_ONLY; }

    let mut dirname = [0u8; 13];
    let mut parent_cluster = 0u32;
    let rc = f32_resolve_parent(fs, path, &mut parent_cluster,
                                dirname.as_mut_ptr(), dirname.len());
    if rc != 0 { return rc; }

    let mut needle = [0u8; 13];
    memcpy(needle.as_mut_ptr() as *mut core::ffi::c_void,
           dirname.as_ptr() as *const core::ffi::c_void, dirname.len());
    f32_upper(needle.as_mut_ptr());

    let mut ctx: FindCtx = core::mem::zeroed();
    memcpy(ctx.needle.as_mut_ptr() as *mut core::ffi::c_void,
           needle.as_ptr() as *const core::ffi::c_void, needle.len());
    ctx.found = 0;
    ctx.base_cluster = parent_cluster;
    if f32_walk_dir(fs, parent_cluster, f32_find_cb,
                    &mut ctx as *mut FindCtx as *mut c_void) != 0 {
        return VFS_ERR_IO;
    }
    if ctx.found != 0 { return VFS_ERR_EXISTS; }

    let mut slot_off = 0u32;
    let mut prev_cl = 0u32;
    let r = f32_find_free_slot(fs, parent_cluster, &mut slot_off, &mut prev_cl);
    if r == 0 {
        let rc = f32_grow_dir(fs, prev_cl, &mut slot_off);
        if rc != 0 { return rc; }
    } else if r < 0 { return VFS_ERR_IO; }

    let new_cl = f32_alloc_cluster(fs);
    if new_cl == 0 { return VFS_ERR_NO_SPACE; }

    let mut dbuf = kmalloc((*fs).cluster_bytes as usize);
    if dbuf.is_null() {
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_NO_MEMORY;
    }
    memset(dbuf as *mut core::ffi::c_void, 0, (*fs).cluster_bytes as usize);
    memset(dbuf as *mut u8, b' ', 11);
    *dbuf.add(0) = b'.';
    *dbuf.add(0x0B) = ATTR_DIR;
    f32_set_entry_cluster(dbuf, new_cl);

    memset(dbuf.add(32) as *mut u8, b' ', 11);
    *dbuf.add(32) = b'.';
    *dbuf.add(33) = b'.';
    *dbuf.add(32 + 0x0B) = ATTR_DIR;
    f32_set_entry_cluster(dbuf.add(32), parent_cluster);

    if f32_write_cluster(fs, new_cl, dbuf as *const u8) != 0 {
        kfree(dbuf as *mut core::ffi::c_void);
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_IO;
    }
    kfree(dbuf as *mut core::ffi::c_void);

    let mut entry = [0u8; 32];
    memset(entry.as_mut_ptr() as *mut core::ffi::c_void, 0, entry.len());
    f32_to_83(dirname.as_ptr(), entry.as_mut_ptr());
    entry[0x0B] = ATTR_DIR;
    f32_set_entry_cluster(entry.as_mut_ptr(), new_cl);
    if f32_write_dir_entry(fs, parent_cluster, slot_off, entry.as_ptr()) == 0 {
        0
    } else {
        f32_set_fat_entry(fs, new_cl, 0);
        VFS_ERR_IO
    }
}

// ---- directory free slot / grow -------------------------------------------

unsafe fn f32_find_free_slot(fs: *mut Fat32Fs, dir_cluster: u32,
                             out_offset: *mut u32, prev_cluster: *mut u32) -> i32 {
    let mut cbuf = [0u8; F32_CLUSTER_MAX];
    let mut cl = dir_cluster;
    let mut dir_off = 0u32;
    let mut last = 0u32;
    while cl >= 2 && cl < F32_EOC {
        if (*fs).cluster_bytes as usize > cbuf.len() { return -1; }
        if f32_read_cluster(fs, cl, cbuf.as_mut_ptr()) != 0 { return -1; }
        let mut off = 0u32;
        while off + 32 <= (*fs).cluster_bytes {
            let e = cbuf.as_ptr().add(off as usize);
            if *e == 0x00 || *e == 0xE5 {
                *out_offset = dir_off + off;
                *prev_cluster = last;
                return 1;
            }
        }
        last = cl;
        dir_off += (*fs).cluster_bytes;
        cl = f32_fat_entry(fs, cl);
    }
    *prev_cluster = last;
    0
}

unsafe fn f32_grow_dir(fs: *mut Fat32Fs, prev_cluster: u32,
                       new_offset: *mut u32) -> i32 {
    let new_cl = f32_alloc_cluster(fs);
    if new_cl == 0 { return VFS_ERR_NO_SPACE; }
    let buf = kmalloc((*fs).cluster_bytes as usize);
    if buf.is_null() {
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_NO_MEMORY;
    }
    memset(buf as *mut core::ffi::c_void, 0, (*fs).cluster_bytes as usize);
    if f32_write_cluster(fs, new_cl, buf as *const u8) != 0 {
        kfree(buf as *mut core::ffi::c_void);
        f32_set_fat_entry(fs, new_cl, 0);
        return VFS_ERR_IO;
    }
    kfree(buf as *mut core::ffi::c_void);
    if prev_cluster >= 2 && prev_cluster < F32_EOC {
        if f32_set_fat_entry(fs, prev_cluster, new_cl) != 0 {
            f32_set_fat_entry(fs, new_cl, 0);
            return VFS_ERR_IO;
        }
    }
    *new_offset = 0;
    0
}

// ---- mount / ops table ----------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn fat32_mount(dev: *mut BlockDevice, fs: *mut Fat32Fs) -> i32 {
    if dev.is_null() || fs.is_null() { return -1; }
    let mut bpb = [0u8; 512];
    if blockdev_read_sectors(dev, 0, 1, bpb.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    if bpb[510] != 0x55 || bpb[511] != 0xAA { return -1; }

    let bps = (bpb[11] as u16) | ((bpb[12] as u16) << 8);
    let spc = bpb[13];
    let reserved = (bpb[14] as u16) | ((bpb[15] as u16) << 8);
    let fatc = bpb[16];
    let tot32 = (bpb[32] as u32) | ((bpb[33] as u32) << 8)
        | ((bpb[34] as u32) << 16) | ((bpb[35] as u32) << 24);
    let fat_sz = (bpb[36] as u32) | ((bpb[37] as u32) << 8)
        | ((bpb[38] as u32) << 16) | ((bpb[39] as u32) << 24);
    let root_cl = (bpb[44] as u32) | ((bpb[45] as u32) << 8)
        | ((bpb[46] as u32) << 16) | ((bpb[47] as u32) << 24);

    if bps != 512 || bps != blockdev_sector_size(dev) { return -1; }
    if spc == 0 || (spc & (spc - 1)) != 0 { return -1; }
    if reserved == 0 || fatc == 0 || fat_sz == 0 || root_cl < 2 { return -1; }
    let fat32_sig = &bpb[82..90];
    if fat32_sig != b"FAT32   " { return -1; }

    let data_start = reserved as u64 + fatc as u64 * fat_sz as u64;
    if tot32 == 0 || tot32 as u64 > blockdev_sector_count(dev) || data_start >= tot32 as u64 {
        return -1;
    }
    let cluster_count = (tot32 as u64 - data_start) / spc as u64;
    let fat_entries = (fat_sz as u64 * bps as u64) / 4;
    if cluster_count == 0 || root_cl >= cluster_count + 2 || fat_entries < cluster_count + 2 {
        return -1;
    }

    (*fs).dev = dev;
    (*fs).bytes_per_sector = bps;
    (*fs).sectors_per_cluster = spc;
    (*fs).reserved_sectors = reserved;
    (*fs).fat_count = fatc;
    (*fs).fat_size_sectors = fat_sz;
    (*fs).root_cluster = root_cl;
    (*fs).total_sectors = tot32;
    (*fs).data_start_sector = data_start as u32;
    (*fs).cluster_bytes = spc as u32 * bps as u32;
    (*fs).next_cluster = 2;
    (*fs).valid = 1;
    0
}

#[no_mangle]
pub static mut fat32_ops: crate::fs::vfs::VfsFsOps = crate::fs::vfs::VfsFsOps {
    open: Some(f32_vfs_open),
    close: Some(f32_vfs_close),
    read: Some(f32_vfs_read),
    write: Some(f32_vfs_write),
    truncate: Some(f32_vfs_truncate),
    readdir: Some(f32_vfs_readdir),
    stat: Some(f32_vfs_stat),
    create: Some(f32_vfs_create),
    unlink: Some(f32_vfs_unlink),
    mkdir: Some(f32_vfs_mkdir),
    rmdir: Some(f32_vfs_rmdir),
};
