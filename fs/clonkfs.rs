//! ClonkFS native filesystem driver.
//! Rust port of `c/fs/clonkfs.c`.  Implements the `vfs_fs_ops` table and
//! `clonkfs_format`/`clonkfs_mount` with the same C ABI used by the C boot
//! code in `c/kernel/main.c`.

use core::ffi::c_char;
use core::ptr;

use crate::fs::vfs::{VfsFile, VfsMount};
use crate::mm::mem::{memcpy, memset};
use crate::mm::heap::kmalloc;
use crate::support::string::{strcmp, strlen};
use crate::support::string::crc32;
use crate::task::blockdev::{blockdev_read_sectors, blockdev_write_sectors,
                            blockdev_sector_size, blockdev_sector_count,
                            BlockDevice};

const CLONKFS_MAGIC: &[u8; 8] = b"CLONKFS";
const CLONKFS_VERSION: u32 = 1;
const CLONKFS_BLOCK_SIZE: u32 = 512;
const CLONKFS_NAME_MAX: usize = 31;
const CLONKFS_DIRECT_BLOCKS: usize = 12;
const CLONKFS_MAX_FILE_SIZE: u64 = 1 << 32;
const CLONKFS_INODE_COUNT: u32 = 128;
const CLONKFS_DIR_ENTRY_SIZE: usize = 64;
const CLONKFS_SB_SIZE: usize = 128;
const CLONKFS_INODE_SIZE: usize = 100;

const CLONKFS_TYPE_FILE: u32 = 1;
const CLONKFS_TYPE_DIR: u32 = 2;

const CLONKFS_FLAG_ALLOCATED: u32 = 0x0000_0001;
const CLONKFS_FLAG_DIR: u32 = 0x0000_0002;

const VFS_ERR_INVALID: i32 = -1;
const VFS_ERR_NOT_FOUND: i32 = -2;
const VFS_ERR_NOT_DIRECTORY: i32 = -3;
const VFS_ERR_IS_DIRECTORY: i32 = -4;
const VFS_ERR_EXISTS: i32 = -5;
const VFS_ERR_NO_MEMORY: i32 = -6;
const VFS_ERR_NO_SPACE: i32 = -7;
const VFS_ERR_READ_ONLY: i32 = -8;
const VFS_ERR_IO: i32 = -9;
const VFS_ERR_LIMIT: i32 = -11;
const VFS_ERR_NOT_EMPTY: i32 = -12;
const VFS_ERR_OPERATION: i32 = -10;

const VFS_TYPE_FILE: u32 = 0;
const VFS_TYPE_DIR: u32 = 1;
const VFS_READDIR_EOF: i32 = 1;

// The superblock is C-packed (magic[8] immediately followed by u32 fields), so
// it is stored as raw bytes and accessed through read_unaligned helpers.  This
// keeps `ClonkfsFs` layout-compatible with the C struct allocated in main.c.
#[repr(C)]
pub struct ClonkfsFs {
    pub dev: *mut BlockDevice,
    pub sb: [u8; CLONKFS_SB_SIZE],
    pub inode_bitmap: *mut u8,
    pub data_bitmap: *mut u8,
    pub valid: i32,
}

#[repr(C)]
pub struct ClonkfsHandle {
    pub inode_id: u32,
    pub offset: u64,
    pub dir_index: u32,
    pub ty: u32,
}

// ---- packed superblock field accessors ------------------------------------

unsafe fn sb_field(sb: *const u8, off: usize) -> u32 {
    ptr::read_unaligned(sb.add(off) as *const u32)
}

unsafe fn sb_magic(sb: *const u8) -> bool {
    let mut i = 0;
    while i < 8 {
        if *sb.add(i) != CLONKFS_MAGIC[i] { return false; }
        i += 1;
    }
    true
}

unsafe fn sb_set_magic(sb: *mut u8) {
    let mut i = 0;
    while i < 8 {
        *sb.add(i) = CLONKFS_MAGIC[i];
        i += 1;
    }
}

unsafe fn sb_set_field(sb: *mut u8, off: usize, v: u32) {
    ptr::write_unaligned(sb.add(off) as *mut u32, v);
}

// Superblock field offsets (packed): magic[8] at 0, then u32 fields every 4.
const SB_OFF_VERSION: usize = 8;
const SB_OFF_BLOCK_SIZE: usize = 12;
const SB_OFF_TOTAL_BLOCKS: usize = 16;
const SB_OFF_INODE_COUNT: usize = 20;
const SB_OFF_ROOT_INODE: usize = 24;
const SB_OFF_INODE_BITMAP_BLOCK: usize = 28;
const SB_OFF_INODE_BITMAP_BLOCKS: usize = 32;
const SB_OFF_DATA_BITMAP_BLOCK: usize = 36;
const SB_OFF_DATA_BITMAP_BLOCKS: usize = 40;
const SB_OFF_INODE_TABLE_BLOCK: usize = 44;
const SB_OFF_INODE_TABLE_BLOCKS: usize = 48;
const SB_OFF_DATA_REGION_BLOCK: usize = 52;
const SB_OFF_FEATURE_FLAGS: usize = 56;
const SB_OFF_CHECKSUM: usize = 60;

// ---- inode field accessors (packed in C, naturally aligned here) ----------

#[repr(C)]
struct ClonkfsInode {
    inode_id: u32,
    parent: u32,
    flags: u32,
    ty: u32,
    size: u64,
    direct: [u32; CLONKFS_DIRECT_BLOCKS],
    indirect: u32,
    block_count: u32,
    reserved: [u32; 5],
}

#[repr(C)]
struct ClonkfsDirEntry {
    valid: u8,
    ty: u8,
    _reserved: [u8; 2],
    inode: u32,
    name: [u8; CLONKFS_NAME_MAX + 1],
}

const _: () = {
    assert!(core::mem::size_of::<ClonkfsInode>() == CLONKFS_INODE_SIZE);
    assert!(core::mem::size_of::<ClonkfsDirEntry>() == CLONKFS_DIR_ENTRY_SIZE);
};

unsafe fn read_inode_from_bytes(buf: *const u8) -> ClonkfsInode {
    ptr::read_unaligned(buf as *const ClonkfsInode)
}
unsafe fn write_inode_to_bytes(buf: *mut u8, ino: &ClonkfsInode) {
    ptr::write_unaligned(buf as *mut ClonkfsInode, *ino);
}
unsafe fn read_dir_entry_from_bytes(buf: *const u8) -> ClonkfsDirEntry {
    ptr::read_unaligned(buf as *const ClonkfsDirEntry)
}
unsafe fn write_dir_entry_to_bytes(buf: *mut u8, entry: &ClonkfsDirEntry) {
    ptr::write_unaligned(buf as *mut ClonkfsDirEntry, *entry);
}

// ---- block helpers --------------------------------------------------------

unsafe fn clonkfs_block_read(dev: *mut BlockDevice, block: u32, buf: *mut u8) -> i32 {
    if dev.is_null() || buf.is_null() { return -1; }
    blockdev_read_sectors(dev, block as u64, 1, buf as *mut core::ffi::c_void)
}

unsafe fn clonkfs_block_write(dev: *mut BlockDevice, block: u32, buf: *const u8) -> i32 {
    if dev.is_null() || buf.is_null() { return -1; }
    blockdev_write_sectors(dev, block as u64, 1, buf as *const core::ffi::c_void)
}

unsafe fn clonkfs_read_inode(fs: *mut ClonkfsFs, inode_id: u32, out: *mut ClonkfsInode) -> i32 {
    if fs.is_null() || out.is_null() || inode_id == 0 || inode_id >= sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_COUNT) {
        return -1;
    }
    let table_offset = (inode_id - 1) * CLONKFS_INODE_SIZE as u32;
    let block_index = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_TABLE_BLOCK) + (table_offset / CLONKFS_BLOCK_SIZE);
    let block_offset = table_offset % CLONKFS_BLOCK_SIZE;
    let mut first = CLONKFS_BLOCK_SIZE - block_offset;
    if first > CLONKFS_INODE_SIZE as u32 { first = CLONKFS_INODE_SIZE as u32; }

    let mut scratch = [0u8; CLONKFS_BLOCK_SIZE as usize];
    if clonkfs_block_read((*fs).dev, block_index, scratch.as_mut_ptr()) != 0 { return -1; }
    memcpy(out as *mut core::ffi::c_void, scratch.as_ptr().add(block_offset as usize) as *const core::ffi::c_void, first as usize);
    if first < CLONKFS_INODE_SIZE as u32 {
        let mut next = [0u8; CLONKFS_BLOCK_SIZE as usize];
        if clonkfs_block_read((*fs).dev, block_index + 1, next.as_mut_ptr()) != 0 { return -1; }
        memcpy(out.add(first as usize) as *mut core::ffi::c_void, next.as_ptr() as *const core::ffi::c_void, (CLONKFS_INODE_SIZE - first as usize));
    }
    0
}

unsafe fn clonkfs_write_inode(fs: *mut ClonkfsFs, inode_id: u32, ino: *const ClonkfsInode) -> i32 {
    if fs.is_null() || ino.is_null() || inode_id == 0 || inode_id >= sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_COUNT) {
        return -1;
    }
    let table_offset = (inode_id - 1) * CLONKFS_INODE_SIZE as u32;
    let block_index = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_TABLE_BLOCK) + (table_offset / CLONKFS_BLOCK_SIZE);
    let block_offset = table_offset % CLONKFS_BLOCK_SIZE;
    let mut first = CLONKFS_BLOCK_SIZE - block_offset;
    if first > CLONKFS_INODE_SIZE as u32 { first = CLONKFS_INODE_SIZE as u32; }

    let mut scratch = [0u8; CLONKFS_BLOCK_SIZE as usize];
    if clonkfs_block_read((*fs).dev, block_index, scratch.as_mut_ptr()) != 0 { return -1; }
    memcpy(scratch.as_mut_ptr().add(block_offset as usize) as *mut core::ffi::c_void, ino as *const core::ffi::c_void, first as usize);
    if clonkfs_block_write((*fs).dev, block_index, scratch.as_ptr()) != 0 { return -1; }
    if first < CLONKFS_INODE_SIZE as u32 {
        let mut next = [0u8; CLONKFS_BLOCK_SIZE as usize];
        if clonkfs_block_read((*fs).dev, block_index + 1, next.as_mut_ptr()) != 0 { return -1; }
        memcpy(next.as_mut_ptr() as *mut core::ffi::c_void, ino.add(first as usize) as *const core::ffi::c_void, (CLONKFS_INODE_SIZE - first as usize));
        if clonkfs_block_write((*fs).dev, block_index + 1, next.as_ptr()) != 0 { return -1; }
    }
    let dev = (*fs).dev;
    if !dev.is_null() && (*dev).flush.is_some() {
        let _ = (*dev).flush.unwrap()((*dev).dev_data);
    }
    0
}

unsafe fn clonkfs_read_block_data(fs: *mut ClonkfsFs, block_index: u32, buf: *mut u8) -> i32 {
    if fs.is_null() || buf.is_null() { return -1; }
    clonkfs_block_read((*fs).dev, block_index, buf)
}

unsafe fn clonkfs_write_block_data(fs: *mut ClonkfsFs, block_index: u32, buf: *const u8) -> i32 {
    if fs.is_null() || buf.is_null() { return -1; }
    clonkfs_block_write((*fs).dev, block_index, buf)
}

unsafe fn clonkfs_inode_type(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return -1; }
    ino.ty as i32
}

unsafe fn clonkfs_bit_is_set(bitmap: *const u8, bit_index: u32) -> bool {
    if bitmap.is_null() { return false; }
    let byte_index = bit_index / 8;
    let bit_mask = 1u8 << (bit_index % 8);
    (*bitmap.add(byte_index as usize) & bit_mask) != 0
}

unsafe fn clonkfs_set_bit(bitmap: *mut u8, bit_index: u32) {
    if bitmap.is_null() { return; }
    let byte_index = bit_index / 8;
    let bit_mask = 1u8 << (bit_index % 8);
    *bitmap.add(byte_index as usize) |= bit_mask;
}

unsafe fn clonkfs_clear_bit(bitmap: *mut u8, bit_index: u32) {
    if bitmap.is_null() { return; }
    let byte_index = bit_index / 8;
    let bit_mask = 1u8 << (bit_index % 8);
    *bitmap.add(byte_index as usize) &= !bit_mask;
}

unsafe fn clonkfs_get_free_inode(fs: *mut ClonkfsFs) -> i32 {
    if fs.is_null() || (*fs).inode_bitmap.is_null() { return -1; }
    let total = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_COUNT);
    let mut i = 1u32;
    while i < total {
        if !clonkfs_bit_is_set((*fs).inode_bitmap, i) { return i as i32; }
        i += 1;
    }
    -1
}

unsafe fn clonkfs_get_free_data_block(fs: *mut ClonkfsFs) -> i32 {
    if fs.is_null() || (*fs).data_bitmap.is_null() { return -1; }
    let total_blocks = sb_field((*fs).sb.as_ptr(), SB_OFF_TOTAL_BLOCKS);
    let data_region = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK);
    let bit_count = total_blocks - data_region;
    let mut bit = 0u32;
    while bit < bit_count {
        if !clonkfs_bit_is_set((*fs).data_bitmap, bit) {
            return (data_region + bit) as i32;
        }
        bit += 1;
    }
    -1
}

unsafe fn clonkfs_bitmap_sync(fs: *mut ClonkfsFs) -> i32 {
    if fs.is_null() || (*fs).dev.is_null() { return -1; }
    let inode_bitmap_blocks = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_BITMAP_BLOCKS);
    let inode_bitmap_block = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_BITMAP_BLOCK);
    if !(*fs).inode_bitmap.is_null() && inode_bitmap_blocks != 0 {
        if blockdev_write_sectors((*fs).dev, inode_bitmap_block, inode_bitmap_blocks,
                                  (*fs).inode_bitmap as *mut core::ffi::c_void) != 0 {
            return -1;
        }
    }
    let data_bitmap_blocks = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_BITMAP_BLOCKS);
    let data_bitmap_block = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_BITMAP_BLOCK);
    if !(*fs).data_bitmap.is_null() && data_bitmap_blocks != 0 {
        if blockdev_write_sectors((*fs).dev, data_bitmap_block, data_bitmap_blocks,
                                  (*fs).data_bitmap as *mut core::ffi::c_void) != 0 {
            return -1;
        }
    }
    let dev = (*fs).dev;
    if !dev.is_null() && (*dev).flush.is_some() {
        let _ = (*dev).flush.unwrap()((*dev).dev_data);
    }
    0
}

unsafe fn clonkfs_mark_inode_used(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    if fs.is_null() || (*fs).inode_bitmap.is_null() || inode_id >= sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_COUNT) {
        return -1;
    }
    clonkfs_set_bit((*fs).inode_bitmap, inode_id);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_mark_inode_free(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    if fs.is_null() || (*fs).inode_bitmap.is_null() || inode_id >= sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_COUNT) {
        return -1;
    }
    clonkfs_clear_bit((*fs).inode_bitmap, inode_id);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_mark_data_block_used(fs: *mut ClonkfsFs, block_index: u32) -> i32 {
    if fs.is_null() || (*fs).data_bitmap.is_null() ||
        block_index < sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK) {
        return -1;
    }
    let total_blocks = sb_field((*fs).sb.as_ptr(), SB_OFF_TOTAL_BLOCKS);
    let data_region = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK);
    let relative = block_index - data_region;
    if relative >= total_blocks - data_region { return -1; }
    clonkfs_set_bit((*fs).data_bitmap, relative);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_mark_data_block_free(fs: *mut ClonkfsFs, block_index: u32) -> i32 {
    if fs.is_null() || (*fs).data_bitmap.is_null() ||
        block_index < sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK) {
        return -1;
    }
    let total_blocks = sb_field((*fs).sb.as_ptr(), SB_OFF_TOTAL_BLOCKS);
    let data_region = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK);
    let relative = block_index - data_region;
    if relative >= total_blocks - data_region { return -1; }
    clonkfs_clear_bit((*fs).data_bitmap, relative);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_name_valid(name: *const u8) -> bool {
    if name.is_null() || *name == 0 { return false; }
    if strcmp(name as *const c_char, b".\0".as_ptr() as *const c_char) == 0 { return false; }
    if strcmp(name as *const c_char, b"..\0".as_ptr() as *const c_char) == 0 { return false; }
    let mut i = 0usize;
    while *name.add(i) != 0 {
        if *name.add(i) as u8 == b'/' || *name.add(i) as u8 < 0x20 { return false; }
        if i >= CLONKFS_NAME_MAX { return false; }
        i += 1;
    }
    true
}

unsafe fn clonkfs_fill_directory_entry(entry: *mut ClonkfsDirEntry, name: *const u8,
                                       inode_id: u32, ty: u8) {
    if entry.is_null() || name.is_null() { return; }
    memset(entry as *mut core::ffi::c_void, 0, core::mem::size_of::<ClonkfsDirEntry>());
    (*entry).valid = 1;
    (*entry).ty = ty;
    (*entry).inode = inode_id;
    let mut i = 0usize;
    while i < CLONKFS_NAME_MAX { (*entry).name.add(i).write(0); i += 1; }
    i = 0;
    while i < CLONKFS_NAME_MAX && *name.add(i) != 0 {
        (*entry).name.add(i).write(*name.add(i));
        i += 1;
    }
}

unsafe fn clonkfs_dir_read_entry(fs: *mut ClonkfsFs, inode_id: u32, idx: i32,
                                 out: *mut ClonkfsDirEntry) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 || ino.ty != CLONKFS_TYPE_DIR {
        return -1;
    }
    if ino.size == 0 { return 1; }
    let mut offset: u64 = 0;
    let mut seen = 0i32;
    let max_blocks = CLONKFS_DIRECT_BLOCKS as u32;
    let mut block_idx = 0u32;
    while block_idx < max_blocks {
        let block = ino.direct[block_idx as usize];
        if block == 0 { break; }
        let mut buf = [0u8; CLONKFS_BLOCK_SIZE as usize];
        if clonkfs_read_block_data(fs, block, buf.as_mut_ptr()) != 0 { return -1; }
        let mut entry_off = 0u32;
        while entry_off + CLONKFS_DIR_ENTRY_SIZE as u32 <= CLONKFS_BLOCK_SIZE {
            let eptr = buf.as_ptr().add(entry_off as usize);
            let entry = read_dir_entry_from_bytes(eptr);
            if entry.valid == 0 { entry_off += CLONKFS_DIR_ENTRY_SIZE as u32; continue; }
            if seen == idx {
                if !out.is_null() { write_dir_entry_to_bytes(out, &entry); }
                return 0;
            }
            seen += 1;
            offset += CLONKFS_DIR_ENTRY_SIZE as u64;
            if offset >= ino.size { return 1; }
            entry_off += CLONKFS_DIR_ENTRY_SIZE as u32;
        }
        block_idx += 1;
    }
    1
}

unsafe fn clonkfs_dir_write_entry(fs: *mut ClonkfsFs, inode_id: u32,
                                  entry: *const ClonkfsDirEntry) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 || ino.ty != CLONKFS_TYPE_DIR {
        return -1;
    }
    if ino.size == 0 || ino.direct[0] == 0 {
        let free_block = clonkfs_get_free_data_block(fs);
        if free_block < 0 { return -1; }
        ino.direct[0] = free_block as u32;
        clonkfs_mark_data_block_used(fs, free_block as u32);
        ino.size = 0;
        memset(ino.direct.add(1).as_mut_ptr() as *mut core::ffi::c_void, 0,
               (CLONKFS_DIRECT_BLOCKS - 1) * core::mem::size_of::<u32>());
        if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return -1; }
    }

    let mut buf = [0u8; CLONKFS_BLOCK_SIZE as usize];
    if clonkfs_read_block_data(fs, ino.direct[0], buf.as_mut_ptr()) != 0 { return -1; }

    let slot_count = (CLONKFS_BLOCK_SIZE / CLONKFS_DIR_ENTRY_SIZE) as u32;
    let mut slot = slot_count;
    let mut i = 0u32;
    while i < slot_count {
        let existing = read_dir_entry_from_bytes(buf.as_ptr().add((i * CLONKFS_DIR_ENTRY_SIZE) as usize));
        if existing.valid == 0 { slot = i; break; }
        i += 1;
    }
    if slot == slot_count { return -1; }

    write_dir_entry_to_bytes(buf.as_mut_ptr().add((slot * CLONKFS_DIR_ENTRY_SIZE) as usize),
                             &read_dir_entry_from_bytes(entry));
    if clonkfs_write_block_data(fs, ino.direct[0], buf.as_ptr()) != 0 { return -1; }

    let new_size = (slot + 1) * CLONKFS_DIR_ENTRY_SIZE as u32;
    if new_size as u64 > ino.size {
        ino.size = new_size as u64;
        if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return -1; }
    }
    0
}

unsafe fn clonkfs_dir_find_entry(fs: *mut ClonkfsFs, inode_id: u32, name: *const u8,
                                 out: *mut ClonkfsDirEntry) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 || ino.ty != CLONKFS_TYPE_DIR {
        return -1;
    }
    let count = (ino.size / CLONKFS_DIR_ENTRY_SIZE as u64) as u32;
    let mut i = 0u32;
    while i < count {
        let mut entry: ClonkfsDirEntry = core::mem::zeroed();
        if clonkfs_dir_read_entry(fs, inode_id, i as i32, &mut entry) != 0 { continue; }
        if strcmp(entry.name.as_ptr() as *const c_char, name as *const c_char) == 0 {
            if !out.is_null() { write_dir_entry_to_bytes(out, &entry); }
            return 0;
        }
        i += 1;
    }
    -1
}

unsafe fn clonkfs_dir_remove_entry(fs: *mut ClonkfsFs, inode_id: u32, name: *const u8) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 || ino.ty != CLONKFS_TYPE_DIR {
        return -1;
    }
    let first_block = ino.direct[0];
    if first_block == 0 { return -1; }
    let mut buf = [0u8; CLONKFS_BLOCK_SIZE as usize];
    if clonkfs_read_block_data(fs, first_block, buf.as_mut_ptr()) != 0 { return -1; }

    let slots = (CLONKFS_BLOCK_SIZE / CLONKFS_DIR_ENTRY_SIZE) as u32;
    let mut i = 0u32;
    while i < slots {
        let mut entry: ClonkfsDirEntry = core::mem::zeroed();
        memcpy(&mut entry as *mut ClonkfsDirEntry as *mut core::ffi::c_void,
               buf.as_ptr().add((i * CLONKFS_DIR_ENTRY_SIZE) as usize) as *const core::ffi::c_void,
               CLONKFS_DIR_ENTRY_SIZE);
        if entry.valid == 0 || strcmp(entry.name.as_ptr() as *const c_char, name as *const c_char) != 0 {
            i += 1; continue;
        }
        memset(buf.as_mut_ptr().add((i * CLONKFS_DIR_ENTRY_SIZE) as usize) as *mut core::ffi::c_void, 0, CLONKFS_DIR_ENTRY_SIZE);
        if clonkfs_write_block_data(fs, first_block, buf.as_ptr()) != 0 { return -1; }

        let mut new_size = (i + 1) * CLONKFS_DIR_ENTRY_SIZE as u32;
        if new_size as u64 >= ino.size {
            while new_size >= CLONKFS_DIR_ENTRY_SIZE as u32 {
                let mut previous: ClonkfsDirEntry = core::mem::zeroed();
                memcpy(&mut previous as *mut ClonkfsDirEntry as *mut core::ffi::c_void,
                       buf.as_ptr().add((new_size - CLONKFS_DIR_ENTRY_SIZE) as usize) as *const core::ffi::c_void,
                       CLONKFS_DIR_ENTRY_SIZE);
                if previous.valid != 0 { break; }
                new_size -= CLONKFS_DIR_ENTRY_SIZE as u32;
            }
            ino.size = new_size as u64;
            if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return -1; }
        }
        return 0;
    }
    -1
}

unsafe fn clonkfs_allocate_new_inode(fs: *mut ClonkfsFs, parent_inode: u32, ty: u32,
                                     name: *const u8, inode_id_out: *mut u32) -> i32 {
    if fs.is_null() || name.is_null() || !clonkfs_name_valid(name) { return -1; }
    let new_inode_id = clonkfs_get_free_inode(fs);
    if new_inode_id < 0 { return -1; }
    let mut ino: ClonkfsInode = core::mem::zeroed();
    ino.inode_id = new_inode_id as u32;
    ino.parent = parent_inode;
    ino.flags = CLONKFS_FLAG_ALLOCATED;
    ino.ty = ty;
    ino.size = 0;
    if clonkfs_mark_inode_used(fs, new_inode_id as u32) != 0 { return -1; }
    if clonkfs_write_inode(fs, new_inode_id as u32, &ino) != 0 { return -1; }
    *inode_id_out = new_inode_id as u32;
    0
}

unsafe fn clonkfs_write_file_block(fs: *mut ClonkfsFs, inode_id: u32, block_index: u32,
                                   buf: *const u8) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return -1; }
    if block_index >= CLONKFS_DIRECT_BLOCKS as u32 { return -1; }
    if ino.direct[block_index as usize] == 0 {
        let block = clonkfs_get_free_data_block(fs);
        if block < 0 { return -1; }
        ino.direct[block_index as usize] = block as u32;
        clonkfs_mark_data_block_used(fs, block as u32);
    }
    if clonkfs_write_block_data(fs, ino.direct[block_index as usize], buf) != 0 { return -1; }
    if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return -1; }
    0
}

unsafe fn clonkfs_read_file_block(fs: *mut ClonkfsFs, inode_id: u32, block_index: u32,
                                  buf: *mut u8) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return -1; }
    if block_index >= CLONKFS_DIRECT_BLOCKS as u32 { return -1; }
    if ino.direct[block_index as usize] == 0 {
        memset(buf as *mut core::ffi::c_void, 0, CLONKFS_BLOCK_SIZE as usize);
        return 0;
    }
    clonkfs_read_block_data(fs, ino.direct[block_index as usize], buf)
}

unsafe fn clonkfs_path_split(path: *const u8, parent_path: *mut u8, parent_size: usize,
                             name: *mut u8, name_size: usize) -> i32 {
    if path.is_null() || parent_path.is_null() || name.is_null() { return -1; }
    let mut slash = path as *const u8;
    let mut idx = 0usize;
    while *path.add(idx) != 0 {
        if *path.add(idx) as u8 == b'/' { slash = path.add(idx); }
        idx += 1;
    }
    if slash == path {
        if name_size < 2 { return -1; }
        if *path == 0 || strcmp(path as *const c_char, b"/\0".as_ptr() as *const c_char) == 0 {
            *name = 0;
            *parent_path = b'/';
            *parent_path.add(1) = 0;
            return 0;
        }
        if *path as u8 == b'/' {
            let mut p = path.add(1);
            let mut n = 0usize;
            while *p != 0 && *p as u8 != b'/' {
                if n + 1 >= name_size { return -1; }
                *name.add(n) = *p as u8;
                n += 1;
                p = p.add(1);
            }
            *name.add(n) = 0;
            *parent_path = b'/';
            *parent_path.add(1) = 0;
            return 0;
        }
    }
    let parent_len = slash as usize - path as usize;
    if parent_len == 0 {
        *parent_path = b'/';
        *parent_path.add(1) = 0;
    } else {
        if parent_len + 1 > parent_size { return -1; }
        memcpy(parent_path as *mut core::ffi::c_void, path as *const core::ffi::c_void, parent_len);
        *parent_path.add(parent_len) = 0;
    }
    let begin = slash.add(1);
    let mut n = 0usize;
    while *begin.add(n) != 0 {
        if n + 1 >= name_size { return -1; }
        *name.add(n) = *begin.add(n) as u8;
        n += 1;
    }
    *name.add(n) = 0;
    0
}

unsafe fn clonkfs_resolve_parent(fs: *mut ClonkfsFs, path: *const u8,
                                 parent_inode: *mut u32,
                                 name: *mut u8, name_size: usize) -> i32 {
    let mut parent_path = [0u8; CLONKFS_NAME_MAX * 2];
    if fs.is_null() || path.is_null() || parent_inode.is_null() || name.is_null() || name_size == 0 {
        return VFS_ERR_INVALID;
    }
    if strcmp(path as *const c_char, b"/\0".as_ptr() as *const c_char) == 0 {
        *parent_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
        *name = 0;
        return 0;
    }
    if clonkfs_path_split(path, parent_path.as_mut_ptr(), parent_path.len(), name, name_size) != 0 {
        return VFS_ERR_INVALID;
    }
    let parent = if parent_path[0] == 0 { b"/\0".as_ptr() as *const u8 } else { parent_path.as_ptr() };
    if strcmp(parent as *const c_char, b"/\0".as_ptr() as *const c_char) == 0 {
        *parent_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    } else {
        let mut resolved = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
        let mut p = parent.add(1);
        while *p != 0 {
            let mut comp = [0u8; CLONKFS_NAME_MAX];
            let mut n = 0usize;
            while *p != 0 && *p as u8 != b'/' {
                if n + 1 >= comp.len() { return VFS_ERR_INVALID; }
                comp[n] = *p as u8;
                n += 1;
                p = p.add(1);
            }
            comp[n] = 0;
            if *p as u8 == b'/' { p = p.add(1); }
            let mut entry: ClonkfsDirEntry = core::mem::zeroed();
            if clonkfs_dir_find_entry(fs, resolved, comp.as_ptr(), &mut entry) != 0 {
                return VFS_ERR_NOT_FOUND;
            }
            resolved = entry.inode;
        }
        *parent_inode = resolved;
    }
    0
}

unsafe fn clonkfs_lookup_inode(fs: *mut ClonkfsFs, path: *const u8, out_inode_id: *mut u32) -> i32 {
    if fs.is_null() || path.is_null() || out_inode_id.is_null() { return VFS_ERR_INVALID; }
    if strcmp(path as *const c_char, b"/\0".as_ptr() as *const c_char) == 0
        || strcmp(path as *const c_char, b"\0".as_ptr() as *const c_char) == 0 {
        *out_inode_id = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
        return 0;
    }
    let mut cursor = path;
    let mut current = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    while *cursor != 0 {
        while *cursor as u8 == b'/' { cursor = cursor.add(1); }
        if *cursor == 0 { break; }
        let mut comp = [0u8; CLONKFS_NAME_MAX];
        let mut n = 0usize;
        while *cursor != 0 && *cursor as u8 != b'/' {
            if n + 1 >= comp.len() { return VFS_ERR_INVALID; }
            comp[n] = *cursor as u8;
            n += 1;
            cursor = cursor.add(1);
        }
        comp[n] = 0;
        if !clonkfs_name_valid(comp.as_ptr()) { return VFS_ERR_INVALID; }
        let mut entry: ClonkfsDirEntry = core::mem::zeroed();
        if clonkfs_dir_find_entry(fs, current, comp.as_ptr(), &mut entry) != 0 {
            return VFS_ERR_NOT_FOUND;
        }
        current = entry.inode;
        if clonkfs_inode_type(fs, current) < 0 { return VFS_ERR_IO; }
    }
    *out_inode_id = current;
    0
}

unsafe fn clonkfs_validate_superblock(sb: *const u8, dev: *mut BlockDevice) -> i32 {
    if sb.is_null() || dev.is_null() { return -1; }
    if !sb_magic(sb) { return -1; }
    if sb_field(sb, SB_OFF_VERSION) != CLONKFS_VERSION
        || sb_field(sb, SB_OFF_BLOCK_SIZE) != CLONKFS_BLOCK_SIZE { return -1; }
    let inode_count = sb_field(sb, SB_OFF_INODE_COUNT);
    let root_inode = sb_field(sb, SB_OFF_ROOT_INODE);
    if inode_count == 0 || root_inode == 0 || root_inode >= inode_count { return -1; }
    let total_blocks = sb_field(sb, SB_OFF_TOTAL_BLOCKS);
    if total_blocks == 0 || blockdev_sector_count(dev) < total_blocks as u64 { return -1; }
    let data_region = sb_field(sb, SB_OFF_DATA_REGION_BLOCK);
    if data_region >= total_blocks { return -1; }
    let ibb = sb_field(sb, SB_OFF_INODE_BITMAP_BLOCK);
    let ibbc = sb_field(sb, SB_OFF_INODE_BITMAP_BLOCKS);
    let dbb = sb_field(sb, SB_OFF_DATA_BITMAP_BLOCK);
    let dbbc = sb_field(sb, SB_OFF_DATA_BITMAP_BLOCKS);
    let itb = sb_field(sb, SB_OFF_INODE_TABLE_BLOCK);
    let itbc = sb_field(sb, SB_OFF_INODE_TABLE_BLOCKS);
    if ibb == 0 || ibbc == 0 || dbb == 0 || dbbc == 0 || itb == 0 || itbc == 0 { return -1; }

    let inode_bitmap_end = ibb as u64 + ibbc as u64;
    let data_bitmap_end = dbb as u64 + dbbc as u64;
    let inode_table_end = itb as u64 + itbc as u64;
    if dbb < inode_bitmap_end || itb < data_bitmap_end
        || data_region as u64 < inode_table_end
        || inode_table_end > total_blocks as u64 { return -1; }

    let inode_bits = ibbc as u64 * CLONKFS_BLOCK_SIZE as u64 * 8;
    if inode_bits < inode_count as u64 { return -1; }
    let data_bits = dbbc as u64 * CLONKFS_BLOCK_SIZE as u64 * 8;
    if data_bits < (total_blocks as u64 - data_region as u64) { return -1; }
    0
}

unsafe fn clonkfs_compute_checksum(data: *const u8, length: usize) -> u32 {
    crc32(data, length)
}

unsafe fn clonkfs_verify_metadata_checksums(fs: *mut ClonkfsFs) -> i32 {
    let mut sb_buf = [0u8; CLONKFS_BLOCK_SIZE as usize];
    if blockdev_read_sectors((*fs).dev, 0, 1, sb_buf.as_mut_ptr() as *mut u8) != 0 { return -1; }
    let stored_checksum = sb_field(sb_buf.as_ptr(), SB_OFF_CHECKSUM);
    sb_set_field(sb_buf.as_mut_ptr(), SB_OFF_CHECKSUM, 0);
    let computed = clonkfs_compute_checksum(sb_buf.as_ptr(), sb_buf.len());
    if computed != stored_checksum { return -1; }

    let inode_table_blocks = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_TABLE_BLOCKS);
    let inode_table_block = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_TABLE_BLOCK);
    let table_len = CLONKFS_BLOCK_SIZE as usize * inode_table_blocks as usize;
    let inode_table = kmalloc(table_len);
    if inode_table.is_null() { return -1; }
    if blockdev_read_sectors((*fs).dev, inode_table_block, inode_table_blocks,
                             inode_table as *mut core::ffi::c_void) != 0 {
        kfree(inode_table as *mut core::ffi::c_void);
        return -1;
    }
    let table_stored = if inode_table_blocks >= 4 {
        ptr::read_unaligned(inode_table.add((inode_table_blocks as usize - 1) * CLONKFS_BLOCK_SIZE as usize) as *const u32)
    } else { 0 };
    let table_computed = clonkfs_compute_checksum(inode_table as *const u8, table_len);
    kfree(inode_table as *mut core::ffi::c_void);
    if table_stored != table_computed { return -1; }
    0
}

// clonkfs_round_up
unsafe fn clonkfs_round_up(value: u32, align: u32) -> u32 {
    if align == 0 { return value; }
    let remainder = value % align;
    if remainder == 0 { value } else { value + (align - remainder) }
}

#[no_mangle]
pub unsafe extern "C" fn clonkfs_format(dev: *mut BlockDevice) -> i32 {
    if dev.is_null() || (*dev).sector_size != CLONKFS_BLOCK_SIZE || blockdev_sector_count(dev) < 1024 {
        return -1;
    }
    let inode_count = CLONKFS_INODE_COUNT;
    let inode_size = CLONKFS_INODE_SIZE as u32;
    let inode_table_blocks = clonkfs_round_up(inode_count * inode_size, CLONKFS_BLOCK_SIZE) / CLONKFS_BLOCK_SIZE;
    let inode_bitmap_blocks = 1u32;
    let data_bitmap_blocks = 1u32;
    let data_region_block = 1 + inode_bitmap_blocks + data_bitmap_blocks + inode_table_blocks;
    let root_data_block = data_region_block;
    let root_inode_id = 1u32;

    let mut sb: [u8; CLONKFS_SB_SIZE] = [0; CLONKFS_SB_SIZE];
    sb_set_magic(sb.as_mut_ptr());
    sb_set_field(sb.as_mut_ptr(), SB_OFF_VERSION, CLONKFS_VERSION);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_BLOCK_SIZE, CLONKFS_BLOCK_SIZE);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_TOTAL_BLOCKS, blockdev_sector_count(dev) as u32);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_INODE_COUNT, inode_count);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_ROOT_INODE, root_inode_id);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_INODE_BITMAP_BLOCK, 1);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_INODE_BITMAP_BLOCKS, inode_bitmap_blocks);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_DATA_BITMAP_BLOCK, 1 + inode_bitmap_blocks);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_DATA_BITMAP_BLOCKS, data_bitmap_blocks);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_INODE_TABLE_BLOCK, 1 + inode_bitmap_blocks + data_bitmap_blocks);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_INODE_TABLE_BLOCKS, inode_table_blocks);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_DATA_REGION_BLOCK, data_region_block);
    sb_set_field(sb.as_mut_ptr(), SB_OFF_FEATURE_FLAGS, 1); // metadata checksum
    sb_set_field(sb.as_mut_ptr(), SB_OFF_CHECKSUM, 0);

    let mut zero = [0u8; CLONKFS_BLOCK_SIZE as usize];
    memset(zero.as_mut_ptr() as *mut core::ffi::c_void, 0, zero.len());
    if blockdev_write_sectors(dev, 0, 1, zero.as_ptr() as *const u8) != 0 { return -1; }
    if blockdev_write_sectors(dev, 1, inode_bitmap_blocks, zero.as_ptr() as *const u8) != 0 { return -1; }
    let dbb = 1 + inode_bitmap_blocks;
    if blockdev_write_sectors(dev, dbb, data_bitmap_blocks, zero.as_ptr() as *const u8) != 0 { return -1; }
    let itb = dbb + data_bitmap_blocks;
    if blockdev_write_sectors(dev, itb, inode_table_blocks, zero.as_ptr() as *const u8) != 0 { return -1; }
    if blockdev_write_sectors(dev, data_region_block, 1, zero.as_ptr() as *const u8) != 0 { return -1; }

    let mut inode_bitmap = [0u8; CLONKFS_BLOCK_SIZE as usize];
    memset(inode_bitmap.as_mut_ptr() as *mut core::ffi::c_void, 0, inode_bitmap.len());
    clonkfs_set_bit(inode_bitmap.as_mut_ptr(), 0);
    clonkfs_set_bit(inode_bitmap.as_mut_ptr(), root_inode_id);
    if blockdev_write_sectors(dev, 1, inode_bitmap_blocks, inode_bitmap.as_ptr() as *const u8) != 0 { return -1; }

    let mut data_bitmap = [0u8; CLONKFS_BLOCK_SIZE as usize];
    memset(data_bitmap.as_mut_ptr() as *mut core::ffi::c_void, 0, data_bitmap.len());
    let mut i = 0u32;
    while i < sb_field(sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK) {
        clonkfs_set_bit(data_bitmap.as_mut_ptr(), i);
        i += 1;
    }
    clonkfs_set_bit(data_bitmap.as_mut_ptr(), root_data_block - sb_field(sb.as_ptr(), SB_OFF_DATA_REGION_BLOCK));
    if blockdev_write_sectors(dev, dbb, data_bitmap_blocks, data_bitmap.as_ptr() as *const u8) != 0 { return -1; }

    let mut root_inode: ClonkfsInode = core::mem::zeroed();
    root_inode.inode_id = root_inode_id;
    root_inode.parent = 0;
    root_inode.flags = CLONKFS_FLAG_ALLOCATED | CLONKFS_FLAG_DIR;
    root_inode.ty = CLONKFS_TYPE_DIR;
    root_inode.size = 2 * CLONKFS_DIR_ENTRY_SIZE as u64;
    root_inode.direct[0] = root_data_block;

    let mut inode_table = [0u8; CLONKFS_BLOCK_SIZE as usize];
    memset(inode_table.as_mut_ptr() as *mut core::ffi::c_void, 0, inode_table.len());
    write_inode_to_bytes(inode_table.as_mut_ptr(), &root_inode);
    if blockdev_write_sectors(dev, itb, 1, inode_table.as_ptr() as *const u8) != 0 { return -1; }

    let mut root_entry_block = [0u8; CLONKFS_BLOCK_SIZE as usize];
    memset(root_entry_block.as_mut_ptr() as *mut core::ffi::c_void, 0, root_entry_block.len());
    let mut dot_entry: ClonkfsDirEntry = core::mem::zeroed();
    clonkfs_fill_directory_entry(&mut dot_entry, b".\0".as_ptr() as *const u8, root_inode_id, CLONKFS_TYPE_DIR);
    let mut dotdot_entry: ClonkfsDirEntry = core::mem::zeroed();
    clonkfs_fill_directory_entry(&mut dotdot_entry, b"..\0".as_ptr() as *const u8, root_inode_id, CLONKFS_TYPE_DIR);
    write_dir_entry_to_bytes(root_entry_block.as_mut_ptr(), &dot_entry);
    write_dir_entry_to_bytes(root_entry_block.as_mut_ptr().add(CLONKFS_DIR_ENTRY_SIZE), &dotdot_entry);
    if blockdev_write_sectors(dev, root_data_block, 1, root_entry_block.as_ptr() as *const u8) != 0 { return -1; }

    sb_set_field(sb.as_mut_ptr(), SB_OFF_CHECKSUM, 0);
    if blockdev_write_sectors(dev, 0, 1, sb.as_ptr() as *const u8) != 0 { return -1; }
    if (*dev).flush.is_some() { let _ = (*dev).flush.unwrap()((*dev).dev_data); }
    0
}

unsafe fn clonkfs_file_read(fs: *mut ClonkfsFs, inode_id: u32, offset: u64,
                            size: u64, buf: *mut u8, got: *mut u64) -> i32 {
    if fs.is_null() || buf.is_null() || got.is_null() { return VFS_ERR_INVALID; }
    *got = 0;
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return VFS_ERR_IO; }
    if ino.ty != CLONKFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    if offset >= ino.size { *got = 0; return 0; }
    let mut available = ino.size - offset;
    if size > available { size = available; }
    let mut bytes_written = 0u64;
    let mut index = offset / CLONKFS_BLOCK_SIZE as u64;
    let end_index = (offset + size + CLONKFS_BLOCK_SIZE as u64 - 1) / CLONKFS_BLOCK_SIZE as u64;
    while index < end_index && index < CLONKFS_DIRECT_BLOCKS as u64 {
        let data_block = ino.direct[index as usize];
        if data_block == 0 { break; }
        let mut chunk = [0u8; CLONKFS_BLOCK_SIZE as usize];
        if clonkfs_read_block_data(fs, data_block, chunk.as_mut_ptr()) != 0 { return VFS_ERR_IO; }
        let start = index * CLONKFS_BLOCK_SIZE as u64;
        let mut chunk_start = if start < offset { offset - start } else { 0 };
        let chunk_end = start + CLONKFS_BLOCK_SIZE as u64;
        let read_end = offset + size;
        let mut copy_begin = start + chunk_start;
        let mut copy_end = if chunk_end < read_end { chunk_end } else { read_end };
        if copy_end > copy_begin {
            let length = copy_end - copy_begin;
            memcpy(buf.add(bytes_written as usize) as *mut core::ffi::c_void,
                   chunk.as_ptr().add(chunk_start as usize) as *const core::ffi::c_void,
                   length as usize);
            bytes_written += length;
        }
        index += 1;
    }
    *got = bytes_written;
    0
}

unsafe fn clonkfs_file_write(fs: *mut ClonkfsFs, inode_id: u32, offset: u64,
                             size: u64, buf: *const u8, written: *mut u64) -> i32 {
    if fs.is_null() || buf.is_null() || written.is_null() { return VFS_ERR_INVALID; }
    *written = 0;
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return VFS_ERR_IO; }
    if ino.ty != CLONKFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    let end = offset + size;
    if end > CLONKFS_MAX_FILE_SIZE { return VFS_ERR_LIMIT; }
    let mut offset = offset;
    if offset > ino.size { offset = ino.size; }
    if size == 0 { *written = 0; return 0; }
    let mut total = 0u64;
    let src = buf as *const u8;
    let mut block_index = offset / CLONKFS_BLOCK_SIZE as u64;
    let mut block_offset = offset % CLONKFS_BLOCK_SIZE as u64;
    while total < size {
        if block_index >= CLONKFS_DIRECT_BLOCKS as u64 { break; }
        let mut chunk = [0u8; CLONKFS_BLOCK_SIZE as usize];
        let mut data_block = ino.direct[block_index as usize];
        if data_block == 0 {
            let new_block = clonkfs_get_free_data_block(fs);
            if new_block < 0 { break; }
            data_block = new_block as u32;
            ino.direct[block_index as usize] = data_block;
            clonkfs_mark_data_block_used(fs, data_block);
            memset(chunk.as_mut_ptr() as *mut core::ffi::c_void, 0, chunk.len());
            if clonkfs_write_block_data(fs, data_block, chunk.as_ptr() as *const u8) != 0 {
                return VFS_ERR_IO;
            }
        } else {
            if clonkfs_read_block_data(fs, data_block, chunk.as_mut_ptr()) != 0 { return VFS_ERR_IO; }
        }
        let room = CLONKFS_BLOCK_SIZE as u64 - block_offset;
        let mut chunk_to_write = size - total;
        if chunk_to_write > room { chunk_to_write = room; }
        memcpy(chunk.as_mut_ptr().add(block_offset as usize) as *mut core::ffi::c_void,
               src.add(total as usize) as *const core::ffi::c_void, chunk_to_write as usize);
        if clonkfs_write_block_data(fs, data_block, chunk.as_ptr() as *const u8) != 0 {
            return VFS_ERR_IO;
        }
        total += chunk_to_write;
        block_index += 1;
        block_offset = 0;
    }
    if end > ino.size {
        ino.size = end;
        if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return VFS_ERR_IO; }
    }
    *written = total;
    0
}

unsafe fn clonkfs_file_truncate(fs: *mut ClonkfsFs, inode_id: u32, target_size: u64) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return VFS_ERR_IO; }
    if ino.ty != CLONKFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    if target_size > CLONKFS_MAX_FILE_SIZE { return VFS_ERR_LIMIT; }
    let mut i = 0u32;
    while i < CLONKFS_DIRECT_BLOCKS as u32 {
        if ino.direct[i as usize] != 0 && (i + 1) * CLONKFS_BLOCK_SIZE > target_size { break; }
        if ino.direct[i as usize] != 0 && (i + 1) * CLONKFS_BLOCK_SIZE <= target_size { i += 1; continue; }
        if ino.direct[i as usize] != 0 {
            clonkfs_mark_data_block_free(fs, ino.direct[i as usize]);
            ino.direct[i as usize] = 0;
        }
        i += 1;
    }
    ino.size = target_size;
    if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return VFS_ERR_IO; }
    0
}

unsafe fn clonkfs_allocate_directory(fs: *mut ClonkfsFs, parent_inode_id: u32, name: *const u8,
                                     new_inode_id: *mut u32) -> i32 {
    if fs.is_null() || name.is_null() || !clonkfs_name_valid(name) { return VFS_ERR_INVALID; }
    if clonkfs_dir_find_entry(fs, parent_inode_id, name, ptr::null_mut()) == 0 {
        return VFS_ERR_EXISTS;
    }
    let mut inode_id = 0u32;
    if clonkfs_allocate_new_inode(fs, parent_inode_id, CLONKFS_TYPE_DIR, name, &mut inode_id) != 0 {
        return VFS_ERR_NO_SPACE;
    }
    let block = clonkfs_get_free_data_block(fs);
    if block < 0 { return VFS_ERR_NO_SPACE; }
    clonkfs_mark_data_block_used(fs, block as u32);
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return VFS_ERR_IO; }
    ino.direct[0] = block as u32;
    ino.size = 2 * CLONKFS_DIR_ENTRY_SIZE as u64;
    if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return VFS_ERR_IO; }
    let mut dirbuf = [0u8; CLONKFS_BLOCK_SIZE as usize];
    memset(dirbuf.as_mut_ptr() as *mut core::ffi::c_void, 0, dirbuf.len());
    let mut dot_entry: ClonkfsDirEntry = core::mem::zeroed();
    clonkfs_fill_directory_entry(&mut dot_entry, b".\0".as_ptr() as *const u8, inode_id, CLONKFS_TYPE_DIR);
    let mut dotdot_entry: ClonkfsDirEntry = core::mem::zeroed();
    clonkfs_fill_directory_entry(&mut dotdot_entry, b"..\0".as_ptr() as *const u8, parent_inode_id, CLONKFS_TYPE_DIR);
    write_dir_entry_to_bytes(dirbuf.as_mut_ptr(), &dot_entry);
    write_dir_entry_to_bytes(dirbuf.as_mut_ptr().add(CLONKFS_DIR_ENTRY_SIZE), &dotdot_entry);
    if clonkfs_write_block_data(fs, block as u32, dirbuf.as_ptr()) != 0 { return VFS_ERR_IO; }
    let mut entry: ClonkfsDirEntry = core::mem::zeroed();
    clonkfs_fill_directory_entry(&mut entry, name, inode_id, CLONKFS_TYPE_DIR);
    if clonkfs_dir_write_entry(fs, parent_inode_id, &entry) != 0 { return VFS_ERR_IO; }
    *new_inode_id = inode_id;
    0
}

unsafe fn clonkfs_create_file(fs: *mut ClonkfsFs, parent_inode_id: u32, name: *const u8,
                              new_inode_id: *mut u32) -> i32 {
    if fs.is_null() || name.is_null() || !clonkfs_name_valid(name) { return VFS_ERR_INVALID; }
    if clonkfs_dir_find_entry(fs, parent_inode_id, name, ptr::null_mut()) == 0 {
        return VFS_ERR_EXISTS;
    }
    let mut inode_id = 0u32;
    if clonkfs_allocate_new_inode(fs, parent_inode_id, CLONKFS_TYPE_FILE, name, &mut inode_id) != 0 {
        return VFS_ERR_NO_SPACE;
    }
    let mut entry: ClonkfsDirEntry = core::mem::zeroed();
    clonkfs_fill_directory_entry(&mut entry, name, inode_id, CLONKFS_TYPE_FILE);
    if clonkfs_dir_write_entry(fs, parent_inode_id, &entry) != 0 { return VFS_ERR_IO; }
    *new_inode_id = inode_id;
    0
}

unsafe fn clonkfs_delete_inode(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return -1; }
    let mut i = 0u32;
    while i < CLONKFS_DIRECT_BLOCKS as u32 {
        if ino.direct[i as usize] != 0 {
            clonkfs_mark_data_block_free(fs, ino.direct[i as usize]);
            ino.direct[i as usize] = 0;
        }
        i += 1;
    }
    clonkfs_mark_inode_free(fs, inode_id);
    memset(&mut ino as *mut ClonkfsInode as *mut core::ffi::c_void, 0, core::mem::size_of::<ClonkfsInode>());
    if clonkfs_write_inode(fs, inode_id, &ino) != 0 { return -1; }
    0
}

unsafe fn clonkfs_remove_directory_if_empty(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 || ino.ty != CLONKFS_TYPE_DIR { return -1; }
    if ino.direct[0] != 0 {
        let mut buf = [0u8; CLONKFS_BLOCK_SIZE as usize];
        if clonkfs_read_block_data(fs, ino.direct[0], buf.as_mut_ptr()) != 0 { return -1; }
        let mut i = 0u32;
        while i < (CLONKFS_BLOCK_SIZE / CLONKFS_DIR_ENTRY_SIZE) as u32 {
            let mut e: ClonkfsDirEntry = core::mem::zeroed();
            memcpy(&mut e as *mut ClonkfsDirEntry as *mut core::ffi::c_void,
                   buf.as_ptr().add((i * CLONKFS_DIR_ENTRY_SIZE) as usize) as *const core::ffi::c_void,
                   CLONKFS_DIR_ENTRY_SIZE);
            if e.valid == 1 && strcmp(e.name.as_ptr() as *const c_char, b".\0".as_ptr() as *const c_char) != 0
                && strcmp(e.name.as_ptr() as *const c_char, b"..\0".as_ptr() as *const c_char) != 0 {
                return -1;
            }
            i += 1;
        }
    }
    0
}

// ---- VFS ops --------------------------------------------------------------

unsafe extern "C" fn clonkfs_vfs_open(m: *mut VfsMount, path: *const c_char,
                                      out: *mut VfsFile) -> i32 {
    if m.is_null() || out.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut inode_id = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if !path.is_null() && *path != 0 {
        let rc = clonkfs_lookup_inode(fs, path as *const u8, &mut inode_id);
        if rc != 0 { return rc; }
    }
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return VFS_ERR_IO; }
    let handle = kmalloc(core::mem::size_of::<ClonkfsHandle>()) as *mut ClonkfsHandle;
    if handle.is_null() { return VFS_ERR_NO_MEMORY; }
    (*handle).inode_id = inode_id;
    (*handle).offset = 0;
    (*handle).dir_index = 0;
    (*handle).ty = ino.ty;
    (*out).mount = m;
    (*out).fs_handle = handle as *mut core::ffi::c_void;
    (*out).size = ino.size;
    (*out).file_type = if ino.ty == CLONKFS_TYPE_DIR { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    0
}

unsafe extern "C" fn clonkfs_vfs_close(_m: *mut VfsMount, f: *mut VfsFile) {
    if f.is_null() || (*f).fs_handle.is_null() { return; }
    kfree((*f).fs_handle);
    (*f).fs_handle = ptr::null_mut();
}

unsafe extern "C" fn clonkfs_vfs_read(m: *mut VfsMount, f: *mut VfsFile, offset: u64,
                                      size: u64, buf: *mut core::ffi::c_void, got: *mut u64) -> i32 {
    if m.is_null() || f.is_null() || buf.is_null() || got.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let handle = (*f).fs_handle as *mut ClonkfsHandle;
    if handle.is_null() { return VFS_ERR_INVALID; }
    if (*f).file_type != VFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    clonkfs_file_read(fs, (*handle).inode_id, offset, size, buf as *mut u8, got)
}

unsafe extern "C" fn clonkfs_vfs_write(m: *mut VfsMount, f: *mut VfsFile, offset: u64,
                                       size: u64, buf: *const core::ffi::c_void,
                                       written: *mut u64) -> i32 {
    if m.is_null() || f.is_null() || written.is_null() || (size != 0 && buf.is_null()) {
        return VFS_ERR_INVALID;
    }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let handle = (*f).fs_handle as *mut ClonkfsHandle;
    if handle.is_null() { return VFS_ERR_INVALID; }
    if (*f).file_type != VFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    clonkfs_file_write(fs, (*handle).inode_id, offset, size, buf as *const u8, written)
}

unsafe extern "C" fn clonkfs_vfs_truncate(m: *mut VfsMount, f: *mut VfsFile, size: u64) -> i32 {
    if m.is_null() || f.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let handle = (*f).fs_handle as *mut ClonkfsHandle;
    if handle.is_null() { return VFS_ERR_INVALID; }
    if (*f).file_type != VFS_TYPE_FILE { return VFS_ERR_IS_DIRECTORY; }
    clonkfs_file_truncate(fs, (*handle).inode_id, size)
}

unsafe extern "C" fn clonkfs_vfs_readdir(m: *mut VfsMount, path: *const c_char, idx: i32,
                                         name: *mut c_char, name_cap: usize, file_type: *mut u32) -> i32 {
    if m.is_null() || path.is_null() || name.is_null() || name_cap == 0 || file_type.is_null() || idx < 0 {
        return VFS_ERR_INVALID;
    }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut dir_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if *path as u8 != 0 {
        if clonkfs_lookup_inode(fs, path as *const u8, &mut dir_inode) != 0 {
            return VFS_ERR_NOT_FOUND;
        }
    }
    let mut entry: ClonkfsDirEntry = core::mem::zeroed();
    if clonkfs_dir_read_entry(fs, dir_inode, idx, &mut entry) != 0 {
        return VFS_READDIR_EOF;
    }
    let len = strlen(entry.name.as_ptr() as *const c_char);
    if len + 1 > name_cap { return VFS_ERR_LIMIT; }
    memcpy(name as *mut core::ffi::c_void, entry.name.as_ptr() as *const core::ffi::c_void, len + 1);
    *file_type = if entry.ty == CLONKFS_TYPE_DIR { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    0
}

unsafe extern "C" fn clonkfs_vfs_stat(m: *mut VfsMount, path: *const c_char,
                                      size: *mut u64, file_type: *mut u32) -> i32 {
    if m.is_null() || path.is_null() || size.is_null() || file_type.is_null() { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut inode_id = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if *path as u8 != 0 {
        let rc = clonkfs_lookup_inode(fs, path as *const u8, &mut inode_id);
        if rc != 0 { return rc; }
    }
    let mut ino: ClonkfsInode = core::mem::zeroed();
    if clonkfs_read_inode(fs, inode_id, &mut ino) != 0 { return VFS_ERR_IO; }
    *size = ino.size;
    *file_type = if ino.ty == CLONKFS_TYPE_DIR { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    0
}

unsafe extern "C" fn clonkfs_vfs_create(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || *path as u8 == 0 { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut name = [0u8; CLONKFS_NAME_MAX];
    let mut parent_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if clonkfs_resolve_parent(fs, path as *const u8, &mut parent_inode,
                              name.as_mut_ptr(), name.len()) != 0 { return VFS_ERR_INVALID; }
    if name[0] == 0 { return VFS_ERR_INVALID; }
    clonkfs_create_file(fs, parent_inode, name.as_mut_ptr(), &mut parent_inode)
}

unsafe extern "C" fn clonkfs_vfs_unlink(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || *path as u8 == 0 { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut name = [0u8; CLONKFS_NAME_MAX];
    let mut parent_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if clonkfs_resolve_parent(fs, path as *const u8, &mut parent_inode,
                              name.as_mut_ptr(), name.len()) != 0 { return VFS_ERR_INVALID; }
    if name[0] == 0 { return VFS_ERR_INVALID; }
    let mut entry: ClonkfsDirEntry = core::mem::zeroed();
    if clonkfs_dir_find_entry(fs, parent_inode, name.as_ptr(), &mut entry) != 0 {
        return VFS_ERR_NOT_FOUND;
    }
    if entry.ty == CLONKFS_TYPE_DIR { return VFS_ERR_IS_DIRECTORY; }
    if clonkfs_dir_remove_entry(fs, parent_inode, name.as_ptr()) != 0 { return VFS_ERR_IO; }
    if clonkfs_delete_inode(fs, entry.inode) == 0 { 0 } else { VFS_ERR_IO }
}

unsafe extern "C" fn clonkfs_vfs_mkdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || *path as u8 == 0 { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut name = [0u8; CLONKFS_NAME_MAX];
    let mut parent_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if clonkfs_resolve_parent(fs, path as *const u8, &mut parent_inode,
                              name.as_mut_ptr(), name.len()) != 0 { return VFS_ERR_INVALID; }
    if name[0] == 0 { return VFS_ERR_INVALID; }
    let mut inode_id = 0u32;
    clonkfs_allocate_directory(fs, parent_inode, name.as_mut_ptr(), &mut inode_id)
}

unsafe extern "C" fn clonkfs_vfs_rmdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || *path as u8 == 0 { return VFS_ERR_INVALID; }
    let fs = (*m).fs_data as *mut ClonkfsFs;
    if fs.is_null() || (*fs).valid == 0 { return VFS_ERR_OPERATION; }
    let mut name = [0u8; CLONKFS_NAME_MAX];
    let mut parent_inode = sb_field((*fs).sb.as_ptr(), SB_OFF_ROOT_INODE);
    if clonkfs_resolve_parent(fs, path as *const u8, &mut parent_inode,
                              name.as_mut_ptr(), name.len()) != 0 { return VFS_ERR_INVALID; }
    if name[0] == 0 { return VFS_ERR_INVALID; }
    let mut entry: ClonkfsDirEntry = core::mem::zeroed();
    if clonkfs_dir_find_entry(fs, parent_inode, name.as_ptr(), &mut entry) != 0 {
        return VFS_ERR_NOT_FOUND;
    }
    if entry.ty != CLONKFS_TYPE_DIR { return VFS_ERR_NOT_DIRECTORY; }
    if clonkfs_remove_directory_if_empty(fs, entry.inode) != 0 { return VFS_ERR_NOT_EMPTY; }
    if clonkfs_dir_remove_entry(fs, parent_inode, name.as_ptr()) != 0 { return VFS_ERR_IO; }
    if clonkfs_delete_inode(fs, entry.inode) == 0 { 0 } else { VFS_ERR_IO }
}

#[no_mangle]
pub unsafe extern "C" fn clonkfs_mount(dev: *mut BlockDevice, fs: *mut ClonkfsFs) -> i32 {
    if dev.is_null() || fs.is_null() { return -1; }
    memset(fs as *mut core::ffi::c_void, 0, core::mem::size_of::<ClonkfsFs>());
    (*fs).dev = dev;
    let mut sb_buf = [0u8; CLONKFS_BLOCK_SIZE as usize];
    if blockdev_read_sectors(dev, 0, 1, sb_buf.as_mut_ptr() as *mut u8) != 0 { return -1; }
    memcpy((*fs).sb.as_mut_ptr() as *mut core::ffi::c_void, sb_buf.as_ptr() as *const core::ffi::c_void, core::mem::size_of::<[u8; CLONKFS_SB_SIZE]>());
    if clonkfs_validate_superblock((*fs).sb.as_ptr(), dev) != 0 { return -1; }

    if sb_field((*fs).sb.as_ptr(), SB_OFF_FEATURE_FLAGS) & 1 != 0 {
        let _ = clonkfs_verify_metadata_checksums(fs);
    }

    let inode_bitmap_size = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_BITMAP_BLOCKS) as usize * CLONKFS_BLOCK_SIZE as usize;
    let data_bitmap_size = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_BITMAP_BLOCKS) as usize * CLONKFS_BLOCK_SIZE as usize;
    (*fs).inode_bitmap = kmalloc(inode_bitmap_size);
    (*fs).data_bitmap = kmalloc(data_bitmap_size);
    if (*fs).inode_bitmap.is_null() || (*fs).data_bitmap.is_null() {
        kfree((*fs).inode_bitmap);
        (*fs).inode_bitmap = ptr::null_mut();
        kfree((*fs).data_bitmap);
        (*fs).data_bitmap = ptr::null_mut();
        return -1;
    }
    let ibb = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_BITMAP_BLOCK);
    let ibbc = sb_field((*fs).sb.as_ptr(), SB_OFF_INODE_BITMAP_BLOCKS);
    if blockdev_read_sectors(dev, ibb, ibbc, (*fs).inode_bitmap as *mut core::ffi::c_void) != 0 { return -1; }
    let dbb = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_BITMAP_BLOCK);
    let dbbc = sb_field((*fs).sb.as_ptr(), SB_OFF_DATA_BITMAP_BLOCKS);
    if blockdev_read_sectors(dev, dbb, dbbc, (*fs).data_bitmap as *mut core::ffi::c_void) != 0 { return -1; }
    (*fs).valid = 1;
    0
}

#[no_mangle]
pub static mut clonkfs_ops: crate::fs::vfs::VfsFsOps = crate::fs::vfs::VfsFsOps {
    open: Some(clonkfs_vfs_open),
    close: Some(clonkfs_vfs_close),
    read: Some(clonkfs_vfs_read),
    write: Some(clonkfs_vfs_write),
    truncate: Some(clonkfs_vfs_truncate),
    readdir: Some(clonkfs_vfs_readdir),
    stat: Some(clonkfs_vfs_stat),
    create: Some(clonkfs_vfs_create),
    unlink: Some(clonkfs_vfs_unlink),
    mkdir: Some(clonkfs_vfs_mkdir),
    rmdir: Some(clonkfs_vfs_rmdir),
};
