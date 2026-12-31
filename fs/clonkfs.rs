//! ClonkFS — custom filesystem.
//! Rust port of `c/fs/clonkfs.c`.

use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;

use crate::drivers::blockdev::{
    blockdev_flush, blockdev_read_sectors, blockdev_write_sectors, BlockDevice,
};
use crate::fs::fat32::{
    VfsFile, VfsFsOps, VfsMount, VFS_ERR_EXISTS, VFS_ERR_INVALID, VFS_ERR_IS_DIRECTORY, VFS_ERR_IO,
    VFS_ERR_LIMIT, VFS_ERR_NO_MEMORY, VFS_ERR_NO_SPACE, VFS_ERR_NOT_EMPTY, VFS_ERR_NOT_FOUND,
    VFS_ERR_NOT_DIRECTORY, VFS_ERR_OPERATION, VFS_ERR_READ_ONLY, VFS_READDIR_EOF, VFS_TYPE_DIR,
    VFS_TYPE_FILE,
};
use crate::mm::heap::{kfree, kmalloc};
use crate::mm::mem::{memcpy, memcmp, memset};
use crate::support::string::{crc32, strlen};

pub const CLONKFS_MAGIC: [u8; 8] = [b'C', b'L', b'O', b'N', b'K', b'F', b'S', 0];
pub const CLONKFS_VERSION: u32 = 1;
pub const CLONKFS_BLOCK_SIZE: u32 = 512;
pub const CLONKFS_NAME_MAX: usize = 31;
pub const CLONKFS_DIRECT_BLOCKS: usize = 12;
pub const CLONKFS_MAX_FILE_SIZE: u64 = 1 << 32;
pub const CLONKFS_TYPE_FILE: u32 = 1;
pub const CLONKFS_TYPE_DIR: u32 = 2;
pub const CLONKFS_FLAG_ALLOCATED: u32 = 1;
pub const CLONKFS_FLAG_DIR: u32 = 2;
pub const CLONKFS_FEATURE_METADATA_CHECKSUM: u32 = 1;
pub const CLONKFS_FEATURE_JOURNAL: u32 = 2;

const CLONKFS_BLOCK_SIZE_512: u32 = 512;
const CLONKFS_INODE_COUNT: u32 = 128;
const CLONKFS_DATA_BLOCK_NOT_USED: u32 = 0;
const CLONKFS_INODE_BYTES: usize = 100;
const CLONKFS_SB_BYTES: usize = 128;
const CLONKFS_DIR_ENTRY_BYTES: usize = 40;
const CLONKFS_DIR_SLOTS: u32 = 12;

const CLONKFS_SB_VERSION: usize = 8;
const CLONKFS_SB_BLOCK_SIZE: usize = 12;
const CLONKFS_SB_TOTAL_BLOCKS: usize = 16;
const CLONKFS_SB_INODE_COUNT: usize = 20;
const CLONKFS_SB_ROOT_INODE: usize = 24;
const CLONKFS_SB_INODE_BITMAP_BLOCK: usize = 28;
const CLONKFS_SB_INODE_BITMAP_BLOCKS: usize = 32;
const CLONKFS_SB_DATA_BITMAP_BLOCK: usize = 36;
const CLONKFS_SB_DATA_BITMAP_BLOCKS: usize = 40;
const CLONKFS_SB_INODE_TABLE_BLOCK: usize = 44;
const CLONKFS_SB_INODE_TABLE_BLOCKS: usize = 48;
const CLONKFS_SB_DATA_REGION_BLOCK: usize = 52;
const CLONKFS_SB_FEATURE_FLAGS: usize = 56;
const CLONKFS_SB_CHECKSUM: usize = 60;
const CLONKFS_SB_JOURNAL_BLOCK: usize = 64;

const CLONKFS_JOURNAL_MAGIC: [u8; 4] = *b"CLJ1";
const CLONKFS_JOURNAL_STATE_EMPTY: u32 = 0;
const CLONKFS_JOURNAL_STATE_PENDING: u32 = 1;

const CLONKFS_INODE_ID: usize = 0;
const CLONKFS_INODE_PARENT: usize = 4;
const CLONKFS_INODE_FLAGS: usize = 8;
const CLONKFS_INODE_TYPE: usize = 12;
const CLONKFS_INODE_SIZE: usize = 16;
const CLONKFS_INODE_DIRECT_0: usize = 24;
const CLONKFS_INODE_INDIRECT: usize = 72;
const CLONKFS_INODE_BLOCK_COUNT: usize = 76;
const CLONKFS_INODE_RESERVED_0: usize = 80;

#[repr(C, packed)]
pub struct ClonkfsSuperblock {
    pub magic: [u8; 8],
    pub version: u32,
    pub block_size: u32,
    pub total_blocks: u32,
    pub inode_count: u32,
    pub root_inode: u32,
    pub inode_bitmap_block: u32,
    pub inode_bitmap_blocks: u32,
    pub data_bitmap_block: u32,
    pub data_bitmap_blocks: u32,
    pub inode_table_block: u32,
    pub inode_table_blocks: u32,
    pub data_region_block: u32,
    pub feature_flags: u32,
    pub checksum: u32,
    pub reserved: [u32; 16],
}

#[repr(C)]
pub struct ClonkfsFs {
    pub dev: *mut BlockDevice,
    pub sb: ClonkfsSuperblock,
    pub inode_bitmap: *mut u8,
    pub data_bitmap: *mut u8,
    pub valid: i32,
    pub checksum_ok: u32,
    pub bitmap_repairs: u32,
}

#[repr(C)]
pub struct ClonkfsHealth {
    pub valid: u32,
    pub checksum_ok: u32,
    pub bitmap_repairs: u32,
    pub total_blocks: u32,
    pub free_blocks: u32,
    pub inode_count: u32,
    pub free_inodes: u32,
}

#[repr(C)]
pub struct ClonkfsHandle {
    pub inode_id: u32,
    pub offset: u64,
    pub dir_index: u32,
    pub ty: u32,
}

#[no_mangle]
pub static clonkfs_ops: VfsFsOps = VfsFsOps {
    open: clonkfs_vfs_open,
    close: clonkfs_vfs_close,
    read: clonkfs_vfs_read,
    write: clonkfs_vfs_write,
    truncate: clonkfs_vfs_truncate,
    readdir: clonkfs_vfs_readdir,
    stat: clonkfs_vfs_stat,
    create: clonkfs_vfs_create,
    unlink: clonkfs_vfs_unlink,
    mkdir: clonkfs_vfs_mkdir,
    rmdir: clonkfs_vfs_rmdir,
};

#[no_mangle]
pub unsafe extern "C" fn clonkfs_format(dev: *mut BlockDevice) -> i32 {
    if dev.is_null() || (*dev).sector_size != CLONKFS_BLOCK_SIZE || (*dev).sector_count < 1024 {
        return -1;
    }

    let inode_count: u32 = CLONKFS_INODE_COUNT;
    let inode_size: u32 = CLONKFS_INODE_BYTES as u32;
    let inode_table_blocks: u32 =
        clonkfs_round_up(inode_count * inode_size, CLONKFS_BLOCK_SIZE_512) / CLONKFS_BLOCK_SIZE_512;
    let inode_bitmap_blocks: u32 = 1;
    let data_bitmap_blocks: u32 = 1;
    let journal_block: u32 = 1 + inode_bitmap_blocks + data_bitmap_blocks + inode_table_blocks;
    let journal_blocks: u32 = 2;
    let data_region_block: u32 = journal_block + journal_blocks;
    let root_data_block: u32 = data_region_block;
    let root_inode_id: u32 = 1;

    unsafe {
        let mut sb_buf: [u8; 512] = [0u8; 512];
        let mut inode_bitmap_buf = [0u8; 512];
        let mut data_bitmap_buf = [0u8; 512];
        let mut root_entry_buf = [0u8; 512];

        let mut mi = 0usize;
        while mi < 8 {
            sb_buf[mi] = CLONKFS_MAGIC[mi];
            mi += 1;
        }
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_VERSION, CLONKFS_VERSION as u32);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_BLOCK_SIZE, CLONKFS_BLOCK_SIZE);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_TOTAL_BLOCKS, (*dev).sector_count as u32);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_INODE_COUNT, inode_count);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_ROOT_INODE, root_inode_id);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_INODE_BITMAP_BLOCK, 1);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_INODE_BITMAP_BLOCKS, inode_bitmap_blocks);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_DATA_BITMAP_BLOCK, 1 + inode_bitmap_blocks);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_DATA_BITMAP_BLOCKS, data_bitmap_blocks);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_INODE_TABLE_BLOCK, 1 + inode_bitmap_blocks + data_bitmap_blocks);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_INODE_TABLE_BLOCKS, inode_table_blocks);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_DATA_REGION_BLOCK, data_region_block);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_FEATURE_FLAGS, CLONKFS_FEATURE_METADATA_CHECKSUM | CLONKFS_FEATURE_JOURNAL);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_CHECKSUM, 0);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_JOURNAL_BLOCK, journal_block);

        let zero_buf: [u8; 512] = [0u8; 512];
        if blockdev_write_sectors(dev, 0, 1, zero_buf.as_ptr() as *const u8) != 0 {
            return -1;
        }
        let mut clr: u32 = 0;
        while clr < inode_bitmap_blocks {
            if blockdev_write_sectors(dev, (1 + clr) as u64, 1, zero_buf.as_ptr() as *const u8) != 0 {
                return -1;
            }
            clr += 1;
        }
        clr = 0;
        while clr < data_bitmap_blocks {
            if blockdev_write_sectors(dev, (1 + inode_bitmap_blocks + clr) as u64, 1, zero_buf.as_ptr() as *const u8) != 0 {
                return -1;
            }
            clr += 1;
        }
        clr = 0;
        while clr < inode_table_blocks {
            if blockdev_write_sectors(dev, (1 + inode_bitmap_blocks + data_bitmap_blocks + clr) as u64, 1, zero_buf.as_ptr() as *const u8) != 0 {
                return -1;
            }
            clr += 1;
        }
        // zero journal blocks and root data block
        clr = 0;
        while clr < journal_blocks {
            if blockdev_write_sectors(dev, (journal_block + clr) as u64, 1, zero_buf.as_ptr() as *const u8) != 0 {
                return -1;
            }
            clr += 1;
        }
        let mut jhdr = [0u8; 512];
        jhdr[0] = CLONKFS_JOURNAL_MAGIC[0];
        jhdr[1] = CLONKFS_JOURNAL_MAGIC[1];
        jhdr[2] = CLONKFS_JOURNAL_MAGIC[2];
        jhdr[3] = CLONKFS_JOURNAL_MAGIC[3];
        clonkfs_write_u32(jhdr.as_mut_ptr(), 4, CLONKFS_JOURNAL_STATE_EMPTY);
        if blockdev_write_sectors(dev, journal_block as u64, 1, jhdr.as_ptr() as *const u8) != 0 {
            return -1;
        }
        if blockdev_write_sectors(dev, data_region_block as u64, 1, zero_buf.as_ptr() as *const u8) != 0 {
            return -1;
        }

        unsafe { memset(inode_bitmap_buf.as_mut_ptr() as *mut c_void, 0, 512) };
        clonkfs_set_bit(inode_bitmap_buf.as_mut_ptr() as *mut u8, 0);
        clonkfs_set_bit(inode_bitmap_buf.as_mut_ptr() as *mut u8, root_inode_id);
        if blockdev_write_sectors(dev, 1, inode_bitmap_blocks, inode_bitmap_buf.as_mut_ptr() as *const u8) != 0 {
            return -1;
        }

        unsafe { memset(data_bitmap_buf.as_mut_ptr() as *mut c_void, 0, 512) };
        let mut di: u32 = 0;
        while di < data_region_block {
            clonkfs_set_bit(data_bitmap_buf.as_mut_ptr() as *mut u8, di);
            di += 1;
        }
        clonkfs_set_bit(data_bitmap_buf.as_mut_ptr() as *mut u8, root_data_block - data_region_block);
        if blockdev_write_sectors(dev, (1 + inode_bitmap_blocks) as u64, data_bitmap_blocks, data_bitmap_buf.as_mut_ptr() as *const u8) != 0 {
            return -1;
        }

        let table_size: usize = (inode_table_blocks * CLONKFS_BLOCK_SIZE_512) as usize;
        let table: *mut u8 = kmalloc(table_size) as *mut u8;
        if table.is_null() {
            return -1;
        }
        unsafe {
            memset(table as *mut c_void, 0, table_size);
            clonkfs_write_u32(table, CLONKFS_INODE_ID, root_inode_id);
            clonkfs_write_u32(table, CLONKFS_INODE_PARENT, 0);
            clonkfs_write_u32(table, CLONKFS_INODE_FLAGS, CLONKFS_FLAG_ALLOCATED | CLONKFS_FLAG_DIR);
            clonkfs_write_u32(table, CLONKFS_INODE_TYPE, CLONKFS_TYPE_DIR);
            clonkfs_write_u64(table, CLONKFS_INODE_SIZE, 80);
            clonkfs_write_u32(table, CLONKFS_INODE_DIRECT_0, root_data_block);
            let table_sum = clonkfs_compute_checksum(table as *const u8, table_size - 4);
            clonkfs_write_u32(table, table_size - 4, table_sum);
        }
        if blockdev_write_sectors(
            dev,
            (1 + inode_bitmap_blocks + data_bitmap_blocks) as u64,
            inode_table_blocks,
            table as *const u8,
        ) != 0 {
            kfree(table as *mut c_void);
            return -1;
        }
        kfree(table as *mut c_void);

        unsafe {
            memset(root_entry_buf.as_mut_ptr() as *mut c_void, 0, 512);
            let dot_entry: *mut u8 = root_entry_buf.as_mut_ptr() as *mut u8;
            clonkfs_fill_directory_entry(dot_entry, clonkfs_cstr(b".\0"), root_inode_id, CLONKFS_TYPE_DIR);
            let dotdot_entry: *mut u8 = root_entry_buf.as_mut_ptr().add(40) as *mut u8;
            clonkfs_fill_directory_entry(dotdot_entry, clonkfs_cstr(b"..\0"), root_inode_id, CLONKFS_TYPE_DIR);
        }
        if blockdev_write_sectors(dev, data_region_block as u64, 1, root_entry_buf.as_mut_ptr() as *const u8) != 0 {
            return -1;
        }

        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_CHECKSUM, 0);
        let sb_sum = clonkfs_compute_checksum(sb_buf.as_ptr() as *const u8, 512);
        clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_CHECKSUM, sb_sum);
        if blockdev_write_sectors(dev, 0, 1, sb_buf.as_mut_ptr() as *const u8) != 0 {
            return -1;
        }
        if blockdev_flush(dev) != 0 {
            return -1;
        }
        return 0;
    }
}

unsafe fn clonkfs_repair_bitmaps(fs: *mut ClonkfsFs) {
    let inode_blocks = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCKS);
    let data_blocks = clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCKS);
    let inode_count = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_COUNT);
    let total = clonkfs_sb_u32(fs, CLONKFS_SB_TOTAL_BLOCKS);
    let region = clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK);
    if inode_blocks == 0 || data_blocks == 0 || total <= region {
        return;
    }
    let inode_bytes = (inode_blocks * CLONKFS_BLOCK_SIZE_512) as usize;
    let data_bytes = (data_blocks * CLONKFS_BLOCK_SIZE_512) as usize;
    let exp_i = kmalloc(inode_bytes) as *mut u8;
    let exp_d = kmalloc(data_bytes) as *mut u8;
    if exp_i.is_null() || exp_d.is_null() {
        if !exp_i.is_null() { kfree(exp_i as *mut c_void); }
        if !exp_d.is_null() { kfree(exp_d as *mut c_void); }
        return;
    }
    unsafe { memset(exp_i as *mut c_void, 0, inode_bytes) };
    unsafe { memset(exp_d as *mut c_void, 0, data_bytes) };
    clonkfs_set_bit(exp_i, 0);
    let mut mark = |blk: u32| {
        if blk >= region && blk < total {
            clonkfs_set_bit(exp_d, blk - region);
        }
    };
    let mut id: u32 = 1;
    while id < inode_count {
        let mut ino = [0u8; CLONKFS_INODE_BYTES];
        if clonkfs_read_inode_bytes(fs, id, ino.as_mut_ptr()) == 0
            && (clonkfs_inode_u32(ino.as_mut_ptr(), CLONKFS_INODE_FLAGS) & CLONKFS_FLAG_ALLOCATED) != 0
        {
            clonkfs_set_bit(exp_i, id);
            let mut i = 0;
            while i < CLONKFS_DIRECT_BLOCKS {
                mark(clonkfs_inode_u32(ino.as_mut_ptr(), CLONKFS_INODE_DIRECT_0 + i * 4));
                i += 1;
            }
            let ind = clonkfs_inode_u32(ino.as_mut_ptr(), CLONKFS_INODE_INDIRECT);
            if ind >= region && ind < total {
                mark(ind);
                let mut ib = [0u8; 512];
                if clonkfs_read_block_data(fs, ind, ib.as_mut_ptr()) == 0 {
                    let mut e: u32 = 0;
                    while e < CLONKFS_INDIRECT_ENTRIES {
                        mark(clonkfs_read_u32(ib.as_ptr(), e as usize * 4));
                        e += 1;
                    }
                }
            }
        }
        id += 1;
    }
    let cur_i = (*fs).inode_bitmap;
    let cur_d = (*fs).data_bitmap;
    let mut repairs: u32 = 0;
    let mut k = 0;
    while k < inode_bytes {
        if unsafe { *cur_i.add(k) } != unsafe { *exp_i.add(k) } {
            repairs += 1;
        }
        k += 1;
    }
    k = 0;
    while k < data_bytes {
        if unsafe { *cur_d.add(k) } != unsafe { *exp_d.add(k) } {
            repairs += 1;
        }
        k += 1;
    }
    if repairs > 0 {
        crate::support::serial::serial_puts(b"CLONKFS: bitmap repairs=");
        crate::support::serial::serial_put_dec(repairs as u64);
        crate::support::serial::serial_putc(b'\n');
    }
    if repairs > 0 {
        unsafe { memcpy(cur_i as *mut c_void, exp_i as *const c_void, inode_bytes) };
        unsafe { memcpy(cur_d as *mut c_void, exp_d as *const c_void, data_bytes) };
        clonkfs_bitmap_sync(fs);
    }
    (*fs).bitmap_repairs = repairs;
    kfree(exp_i as *mut c_void);
    kfree(exp_d as *mut c_void);
}

static mut LAST_FS: *mut ClonkfsFs = core::ptr::null_mut();

#[no_mangle]
pub unsafe extern "C" fn clonkfs_mount(dev: *mut BlockDevice, fs: *mut ClonkfsFs) -> i32 {
    if dev.is_null() || fs.is_null() {
        return -1;
    }
    unsafe {
        memset(fs as *mut c_void, 0, core::mem::size_of::<ClonkfsFs>() as usize);
    }
    let f = &mut *fs;
    f.dev = dev;
    let mut sb_buf: [u8; 512] = [0u8; 512];
    if blockdev_read_sectors(dev, 0, 1, sb_buf.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let sbp: *mut u8 = (fs as *mut u8).add(8);
    unsafe { memcpy(sbp as *mut c_void, sb_buf.as_ptr() as *const c_void, CLONKFS_SB_BYTES) };
    if clonkfs_validate_superblock(sbp, dev) != 0 {
        return -1;
    }
    if clonkfs_sb_u32(fs, CLONKFS_SB_FEATURE_FLAGS) & CLONKFS_FEATURE_METADATA_CHECKSUM != 0 {
        f.checksum_ok = if clonkfs_verify_metadata_checksums(fs) == 0 { 1 } else { 0 };
    } else {
        f.checksum_ok = 1;
    }
    // Replay any pending journal before loading bitmaps.
    clonkfs_journal_replay(fs);
    let inode_bitmap_size: usize = (clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCKS) * CLONKFS_BLOCK_SIZE_512) as usize;
    let data_bitmap_size: usize = (clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCKS) * CLONKFS_BLOCK_SIZE_512) as usize;
    f.inode_bitmap = kmalloc(inode_bitmap_size) as *mut u8;
    f.data_bitmap = kmalloc(data_bitmap_size) as *mut u8;
    if f.inode_bitmap.is_null() || f.data_bitmap.is_null() {
        kfree(f.inode_bitmap as *mut c_void);
        kfree(f.data_bitmap as *mut c_void);
        f.inode_bitmap = core::ptr::null_mut();
        f.data_bitmap = core::ptr::null_mut();
        return -1;
    }
    if blockdev_read_sectors(dev, clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCK) as u64, clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCKS), f.inode_bitmap) != 0 {
        return -1;
    }
    if blockdev_read_sectors(dev, clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCK) as u64, clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCKS), f.data_bitmap) != 0 {
        return -1;
    }
    clonkfs_repair_bitmaps(fs);
    f.valid = 1;
    LAST_FS = fs;
    0
}

unsafe fn clonkfs_bitmap_free(bitmap: *const u8, first: u32, end: u32) -> u32 {
    let mut free: u32 = 0;
    let mut bit = first;
    while bit < end {
        let byte = core::ptr::read_volatile(bitmap.add((bit / 8) as usize));
        if byte & (1u8 << (bit % 8)) == 0 {
            free += 1;
        }
        bit += 1;
    }
    free
}

/// Report the state of the most recently mounted ClonkFS instance.
pub unsafe fn clonkfs_health(out: *mut ClonkfsHealth) -> i32 {
    let fs = LAST_FS;
    if fs.is_null() || out.is_null() || (*fs).valid == 0 {
        return -1;
    }
    let total = clonkfs_sb_u32(fs, CLONKFS_SB_TOTAL_BLOCKS);
    let region = clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK);
    let inode_count = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_COUNT);
    let h = &mut *out;
    h.valid = 1;
    h.checksum_ok = (*fs).checksum_ok;
    h.bitmap_repairs = (*fs).bitmap_repairs;
    h.total_blocks = total;
    h.free_blocks = clonkfs_bitmap_free((*fs).data_bitmap, region, total);
    h.inode_count = inode_count;
    h.free_inodes = clonkfs_bitmap_free((*fs).inode_bitmap, 1, inode_count);
    0
}

unsafe fn clonkfs_round_up(value: u32, align: u32) -> u32 {
    if align == 0 {
        return value;
    }
    let remainder = value % align;
    if remainder == 0 {
        value
    } else {
        value + (align - remainder)
    }
}

unsafe fn clonkfs_set_bit(bitmap: *mut u8, bit_index: u32) {
    if bitmap.is_null() {
        return;
    }
    let byte_index = (bit_index / 8) as usize;
    let bit_mask: u8 = 1u8 << (bit_index % 8);
    unsafe { core::ptr::write_volatile(bitmap.add(byte_index), unsafe { core::ptr::read_volatile(bitmap.add(byte_index)) } | bit_mask) };
}

unsafe fn clonkfs_clear_bit(bitmap: *mut u8, bit_index: u32) {
    if bitmap.is_null() {
        return;
    }
    let byte_index = (bit_index / 8) as usize;
    let bit_mask: u8 = !(1u8 << (bit_index % 8));
    unsafe { core::ptr::write_volatile(bitmap.add(byte_index), unsafe { core::ptr::read_volatile(bitmap.add(byte_index)) } & bit_mask) };
}

unsafe fn clonkfs_bit_is_set(bitmap: *const u8, bit_index: u32) -> i32 {
    if bitmap.is_null() {
        return 0;
    }
    let byte_index = (bit_index / 8) as usize;
    let bit_mask: u8 = 1u8 << (bit_index % 8);
    if (unsafe { core::ptr::read_volatile(bitmap.add(byte_index)) } & bit_mask) != 0 {
        return 1;
    }
    0
}

unsafe fn clonkfs_block_read(dev: *mut BlockDevice, block: u32, buf: *mut u8) -> i32 {
    if dev.is_null() || buf.is_null() {
        return -1;
    }
    blockdev_read_sectors(dev, block as u64, 1, buf)
}

unsafe fn clonkfs_block_write(dev: *mut BlockDevice, block: u32, buf: *const u8) -> i32 {
    if dev.is_null() || buf.is_null() {
        return -1;
    }
    blockdev_write_sectors(dev, block as u64, 1, buf)
}

unsafe fn clonkfs_journal_block(fs: *mut ClonkfsFs) -> u32 {
    clonkfs_sb_u32(fs, CLONKFS_SB_JOURNAL_BLOCK)
}

unsafe fn clonkfs_journal_clear(fs: *mut ClonkfsFs) -> i32 {
    let j = clonkfs_journal_block(fs);
    if j == 0 { return 0; }
    let mut hdr = [0u8; 512];
    hdr[0] = CLONKFS_JOURNAL_MAGIC[0];
    hdr[1] = CLONKFS_JOURNAL_MAGIC[1];
    hdr[2] = CLONKFS_JOURNAL_MAGIC[2];
    hdr[3] = CLONKFS_JOURNAL_MAGIC[3];
    clonkfs_write_u32(hdr.as_mut_ptr(), 4, CLONKFS_JOURNAL_STATE_EMPTY);
    if clonkfs_block_write((*fs).dev, j, hdr.as_ptr()) != 0 { return -1; }
    blockdev_flush((*fs).dev)
}

unsafe fn clonkfs_journaled_write_block(fs: *mut ClonkfsFs, block: u32, buf: *const u8) -> i32 {
    let j = clonkfs_journal_block(fs);
    if j == 0 || (clonkfs_sb_u32(fs, CLONKFS_SB_FEATURE_FLAGS) & CLONKFS_FEATURE_JOURNAL) == 0 {
        return clonkfs_block_write((*fs).dev, block, buf);
    }
    let mut hdr = [0u8; 512];
    hdr[0] = CLONKFS_JOURNAL_MAGIC[0];
    hdr[1] = CLONKFS_JOURNAL_MAGIC[1];
    hdr[2] = CLONKFS_JOURNAL_MAGIC[2];
    hdr[3] = CLONKFS_JOURNAL_MAGIC[3];
    clonkfs_write_u32(hdr.as_mut_ptr(), 4, CLONKFS_JOURNAL_STATE_PENDING);
    clonkfs_write_u32(hdr.as_mut_ptr(), 8, block);
    let crc = clonkfs_compute_checksum(buf, 512);
    clonkfs_write_u32(hdr.as_mut_ptr(), 12, crc);
    // write payload then header (pending)
    if clonkfs_block_write((*fs).dev, j + 1, buf) != 0 { return -1; }
    if clonkfs_block_write((*fs).dev, j, hdr.as_ptr()) != 0 { return -1; }
    if blockdev_flush((*fs).dev) != 0 { return -1; }
    // apply target
    if clonkfs_block_write((*fs).dev, block, buf) != 0 { return -1; }
    if blockdev_flush((*fs).dev) != 0 { return -1; }
    // clear journal
    clonkfs_journal_clear(fs)
}

unsafe fn clonkfs_journal_replay(fs: *mut ClonkfsFs) {
    let j = clonkfs_journal_block(fs);
    if j == 0 || (clonkfs_sb_u32(fs, CLONKFS_SB_FEATURE_FLAGS) & CLONKFS_FEATURE_JOURNAL) == 0 {
        return;
    }
    let mut hdr = [0u8; 512];
    let mut payload = [0u8; 512];
    if clonkfs_block_read((*fs).dev, j, hdr.as_mut_ptr()) != 0 { return; }
    if hdr[0] != CLONKFS_JOURNAL_MAGIC[0] || hdr[1] != CLONKFS_JOURNAL_MAGIC[1]
        || hdr[2] != CLONKFS_JOURNAL_MAGIC[2] || hdr[3] != CLONKFS_JOURNAL_MAGIC[3] {
        return;
    }
    let state = clonkfs_read_u32(hdr.as_ptr(), 4);
    if state != CLONKFS_JOURNAL_STATE_PENDING { return; }
    let target = clonkfs_read_u32(hdr.as_ptr(), 8);
    let crc = clonkfs_read_u32(hdr.as_ptr(), 12);
    if clonkfs_block_read((*fs).dev, j + 1, payload.as_mut_ptr()) != 0 { return; }
    if clonkfs_compute_checksum(payload.as_ptr(), 512) != crc { return; }
    let total = clonkfs_sb_u32(fs, CLONKFS_SB_TOTAL_BLOCKS);
    if target == 0 || target >= total { return; }
    if clonkfs_block_write((*fs).dev, target, payload.as_ptr()) == 0 {
        let _ = blockdev_flush((*fs).dev);
        let _ = clonkfs_journal_clear(fs);
        crate::support::serial::serial_puts(b"CLONKFS: replayed journal\n");
    }
}

unsafe fn clonkfs_read_u32(p: *const u8, off: usize) -> u32 {
    let b0: u32 = unsafe { core::ptr::read_volatile(p.add(off)) } as u32;
    let b1: u32 = unsafe { core::ptr::read_volatile(p.add(off + 1)) } as u32;
    let b2: u32 = unsafe { core::ptr::read_volatile(p.add(off + 2)) } as u32;
    let b3: u32 = unsafe { core::ptr::read_volatile(p.add(off + 3)) } as u32;
    b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
}

unsafe fn clonkfs_write_u32(p: *mut u8, off: usize, v: u32) {
    unsafe { core::ptr::write_volatile(p.add(off), (v & 0xFF) as u8) };
    unsafe { core::ptr::write_volatile(p.add(off + 1), ((v >> 8) & 0xFF) as u8) };
    unsafe { core::ptr::write_volatile(p.add(off + 2), ((v >> 16) & 0xFF) as u8) };
    unsafe { core::ptr::write_volatile(p.add(off + 3), ((v >> 24) & 0xFF) as u8) };
}

unsafe fn clonkfs_read_u64(p: *const u8, off: usize) -> u64 {
    let lo: u32 = clonkfs_read_u32(p, off);
    let hi: u32 = clonkfs_read_u32(p, off + 4);
    lo as u64 | (hi as u64) << 32
}

unsafe fn clonkfs_write_u64(p: *mut u8, off: usize, v: u64) {
    clonkfs_write_u32(p, off, (v & 0xFFFF_FFFF) as u32);
    clonkfs_write_u32(p, off + 4, (v >> 32) as u32);
}

unsafe fn clonkfs_magic_eq(sb: *const u8) -> i32 {
    let expected = [b'C', b'L', b'O', b'N', b'K', b'F', b'S', 0];
    let mut i: usize = 0;
    while i < 8 {
        let b: u8 = unsafe { core::ptr::read_volatile(sb.add(i)) };
        if b != expected[i] {
            return 0;
        }
        i += 1;
    }
    1
}

unsafe fn clonkfs_sb_u32(fs: *mut ClonkfsFs, off: usize) -> u32 {
    let sbp: *mut u8 = (fs as *mut u8).add(8);
    clonkfs_read_u32(sbp, off)
}

unsafe fn clonkfs_sb_set_u32(fs: *mut ClonkfsFs, off: usize, v: u32) {
    let sbp: *mut u8 = (fs as *mut u8).add(8);
    clonkfs_write_u32(sbp, off, v);
}

unsafe fn clonkfs_sb_u64(fs: *mut ClonkfsFs, off: usize) -> u64 {
    let sbp: *mut u8 = (fs as *mut u8).add(8);
    clonkfs_read_u64(sbp, off)
}

unsafe fn clonkfs_inode_u32(inode: *mut u8, off: usize) -> u32 {
    clonkfs_read_u32(inode, off)
}

unsafe fn clonkfs_inode_set_u32(inode: *mut u8, off: usize, v: u32) {
    clonkfs_write_u32(inode, off, v);
}

unsafe fn clonkfs_inode_u64(inode: *mut u8, off: usize) -> u64 {
    clonkfs_read_u64(inode, off)
}

unsafe fn clonkfs_inode_set_u64(inode: *mut u8, off: usize, v: u64) {
    clonkfs_write_u64(inode, off, v);
}

const CLONKFS_INDIRECT_ENTRIES: u32 = 128;

unsafe fn clonkfs_inode_get_block(fs: *mut ClonkfsFs, inode_buf: *mut u8, index: u32) -> u32 {
    if (index as usize) < CLONKFS_DIRECT_BLOCKS {
        return clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (index as usize * 4));
    }
    let rel = index as usize - CLONKFS_DIRECT_BLOCKS;
    if rel >= CLONKFS_INDIRECT_ENTRIES as usize {
        return 0;
    }
    let indirect = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_INDIRECT);
    if indirect == 0 {
        return 0;
    }
    let mut buf = [0u8; 512];
    if clonkfs_read_block_data(fs, indirect, buf.as_mut_ptr()) != 0 {
        return 0;
    }
    clonkfs_read_u32(buf.as_ptr(), rel * 4)
}

unsafe fn clonkfs_inode_set_block(fs: *mut ClonkfsFs, inode_buf: *mut u8, index: u32, value: u32) -> i32 {
    if (index as usize) < CLONKFS_DIRECT_BLOCKS {
        clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (index as usize * 4), value);
        return 0;
    }
    let rel = index as usize - CLONKFS_DIRECT_BLOCKS;
    if rel >= CLONKFS_INDIRECT_ENTRIES as usize {
        return -1;
    }
    let mut indirect = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_INDIRECT);
    if indirect == 0 {
        let b = clonkfs_get_free_data_block(fs);
        if b < 0 {
            return -1;
        }
        indirect = b as u32;
        clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_INDIRECT, indirect);
        clonkfs_mark_data_block_used(fs, indirect);
        let zero = [0u8; 512];
        if clonkfs_write_block_data(fs, indirect, zero.as_ptr()) != 0 {
            return -1;
        }
    }
    let mut buf = [0u8; 512];
    if clonkfs_read_block_data(fs, indirect, buf.as_mut_ptr()) != 0 {
        return -1;
    }
    clonkfs_write_u32(buf.as_mut_ptr(), rel * 4, value);
    if clonkfs_write_block_data(fs, indirect, buf.as_ptr()) != 0 {
        return -1;
    }
    0
}

unsafe fn clonkfs_read_inode_bytes(fs: *mut ClonkfsFs, inode_id: u32, out: *mut u8) -> i32 {
    if fs.is_null() || out.is_null() {
        return -1;
    }
    let sbp: *const u8 = (fs as *mut u8).add(8);
    let inode_count: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_INODE_COUNT);
    if inode_id == 0 || inode_id >= inode_count {
        return -1;
    }
    let table_offset: u32 = ((inode_id - 1) * CLONKFS_INODE_BYTES as u32) as u32;
    let inode_table_block: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_INODE_TABLE_BLOCK);
    let block_index: u32 = inode_table_block + (table_offset / 512);
    let block_offset: usize = (table_offset % 512) as usize;
    let first: usize = 512 - block_offset;
    let first: usize = if first > CLONKFS_INODE_BYTES { CLONKFS_INODE_BYTES } else { first };
    let mut scratch = [0u8; 512];
    if clonkfs_block_read((*fs).dev, block_index, scratch.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    unsafe { memcpy(out as *mut c_void, scratch.as_ptr().add(block_offset) as *const c_void, first) };
    if first < CLONKFS_INODE_BYTES {
        let mut next = [0u8; 512];
        if clonkfs_block_read((*fs).dev, block_index + 1, next.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        unsafe { memcpy(out.add(first) as *mut c_void, next.as_ptr() as *const c_void, CLONKFS_INODE_BYTES - first) };
    }
    0
}

unsafe fn clonkfs_update_inode_table_checksum(fs: *mut ClonkfsFs) -> i32 {
    if fs.is_null() {
        return -1;
    }
    let sbp: *const u8 = (fs as *mut u8).add(8);
    let table_blocks: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_INODE_TABLE_BLOCKS);
    if table_blocks < 4 {
        return 0;
    }
    let table_block: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_INODE_TABLE_BLOCK);
    let table_size: usize = (table_blocks * CLONKFS_BLOCK_SIZE_512) as usize;
    let table = kmalloc(table_size) as *mut u8;
    if table.is_null() {
        return -1;
    }
    if blockdev_read_sectors((*fs).dev, table_block as u64, table_blocks, table) != 0 {
        kfree(table as *mut c_void);
        return -1;
    }
    clonkfs_write_u32(table, table_size - 4, 0);
    let checksum = clonkfs_compute_checksum(table, table_size);
    clonkfs_write_u32(table, table_size - 4, checksum);
    let last_block = table.add(table_size - CLONKFS_BLOCK_SIZE_512 as usize);
    let rc = clonkfs_journaled_write_block(fs, table_block + table_blocks - 1, last_block);
    kfree(table as *mut c_void);
    if rc != 0 {
        return -1;
    }
    if blockdev_flush((*fs).dev) != 0 {
        return -1;
    }
    0
}

unsafe fn clonkfs_write_inode_bytes(fs: *mut ClonkfsFs, inode_id: u32, inb: *const u8) -> i32 {
    if fs.is_null() || inb.is_null() {
        return -1;
    }
    let sbp: *const u8 = (fs as *mut u8).add(8);
    let inode_count: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_INODE_COUNT);
    if inode_id == 0 || inode_id >= inode_count {
        return -1;
    }
    let table_offset: u32 = ((inode_id - 1) * CLONKFS_INODE_BYTES as u32) as u32;
    let inode_table_block: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_INODE_TABLE_BLOCK);
    let block_index: u32 = inode_table_block + (table_offset / 512);
    let block_offset: usize = (table_offset % 512) as usize;
    let first: usize = 512 - block_offset;
    let first: usize = if first > CLONKFS_INODE_BYTES { CLONKFS_INODE_BYTES } else { first };
    let mut scratch = [0u8; 512];
    if clonkfs_block_read((*fs).dev, block_index, scratch.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    unsafe { memcpy(scratch.as_mut_ptr().add(block_offset) as *mut c_void, inb as *const c_void, first) };
    if clonkfs_journaled_write_block(fs, block_index, scratch.as_ptr()) != 0 {
        return -1;
    }
    if first < CLONKFS_INODE_BYTES {
        let mut next = [0u8; 512];
        if clonkfs_block_read((*fs).dev, block_index + 1, next.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        unsafe { memcpy(next.as_mut_ptr() as *mut c_void, (inb as *const u8).add(first) as *const c_void, CLONKFS_INODE_BYTES - first) };
        if clonkfs_journaled_write_block(fs, block_index + 1, next.as_ptr()) != 0 {
            return -1;
        }
    }
    clonkfs_update_inode_table_checksum(fs)
}

unsafe fn clonkfs_read_block_data(fs: *mut ClonkfsFs, block_index: u32, buf: *mut u8) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || buf.is_null() {
        return -1;
    }
    clonkfs_block_read(f.dev, block_index, buf)
}

unsafe fn clonkfs_write_block_data(fs: *mut ClonkfsFs, block_index: u32, buf: *const u8) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || buf.is_null() {
        return -1;
    }
    clonkfs_block_write(f.dev, block_index, buf)
}

unsafe fn clonkfs_fs_valid(fs: *mut ClonkfsFs) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.valid != 1 {
        return -1;
    }
    0
}

unsafe fn clonkfs_get_free_inode(fs: *mut ClonkfsFs) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.inode_bitmap.is_null() {
        return -1;
    }
    let total: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_COUNT);
    let mut i: u32 = 1;
    while i < total {
        if clonkfs_bit_is_set(f.inode_bitmap, i) == 0 {
            return i as i32;
        }
        i += 1;
    }
    -1
}

unsafe fn clonkfs_get_free_data_block(fs: *mut ClonkfsFs) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.data_bitmap.is_null() {
        return -1;
    }
    let total_blocks: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_TOTAL_BLOCKS);
    let data_region_block: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK);
    let bit_count: u32 = total_blocks - data_region_block;
    let mut bit: u32 = 0;
    while bit < bit_count {
        if clonkfs_bit_is_set(f.data_bitmap, bit) == 0 {
            return (data_region_block + bit) as i32;
        }
        bit += 1;
    }
    -1
}

unsafe fn clonkfs_bitmap_sync(fs: *mut ClonkfsFs) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() {
        return -1;
    }
    if !f.inode_bitmap.is_null() && clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCKS) != 0 {
        let start = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCK);
        let count = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_BITMAP_BLOCKS);
        let mut i = 0u32;
        while i < count {
            if clonkfs_journaled_write_block(fs, start + i, f.inode_bitmap.add((i as usize) * 512)) != 0 {
                return -1;
            }
            i += 1;
        }
    }
    if !f.data_bitmap.is_null() && clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCKS) != 0 {
        let start = clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCK);
        let count = clonkfs_sb_u32(fs, CLONKFS_SB_DATA_BITMAP_BLOCKS);
        let mut i = 0u32;
        while i < count {
            if clonkfs_journaled_write_block(fs, start + i, f.data_bitmap.add((i as usize) * 512)) != 0 {
                return -1;
            }
            i += 1;
        }
    }
    blockdev_flush(f.dev)
}

unsafe fn clonkfs_mark_inode_used(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.inode_bitmap.is_null() || inode_id >= clonkfs_sb_u32(fs, CLONKFS_SB_INODE_COUNT) {
        return -1;
    }
    clonkfs_set_bit(f.inode_bitmap, inode_id);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_mark_inode_free(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.inode_bitmap.is_null() || inode_id >= clonkfs_sb_u32(fs, CLONKFS_SB_INODE_COUNT) {
        return -1;
    }
    clonkfs_clear_bit(f.inode_bitmap, inode_id);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_mark_data_block_used(fs: *mut ClonkfsFs, block_index: u32) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.data_bitmap.is_null() || block_index < clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK) {
        return -1;
    }
    let relative = block_index - clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK);
    if (relative as u64) >= (clonkfs_sb_u32(fs, CLONKFS_SB_TOTAL_BLOCKS) - clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK)) as u64 {
        return -1;
    }
    clonkfs_set_bit(f.data_bitmap, relative);
    clonkfs_bitmap_sync(fs)
}

unsafe fn clonkfs_mark_data_block_free(fs: *mut ClonkfsFs, block_index: u32) -> i32 {
    let f = &mut *fs;
    if f.dev.is_null() || f.data_bitmap.is_null() || block_index < clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK) {
        return -1;
    }
    let relative = block_index - clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK);
    if (relative as u64) >= (clonkfs_sb_u32(fs, CLONKFS_SB_TOTAL_BLOCKS) - clonkfs_sb_u32(fs, CLONKFS_SB_DATA_REGION_BLOCK)) as u64 {
        return -1;
    }
    clonkfs_clear_bit(f.data_bitmap, relative);
    clonkfs_bitmap_sync(fs)
}

fn clonkfs_cstr(bytes: &[u8]) -> *const c_char {
    bytes.as_ptr() as *const c_char
}

unsafe fn clonkfs_cstr_eq(a: *const c_char, b: *const c_char) -> i32 {
    let mut i: usize = 0;
    loop {
        let ca: i32 = unsafe { *a.add(i) } as i32;
        let cb: i32 = unsafe { *b.add(i) } as i32;
        if ca != cb {
            return 0;
        }
        if ca == 0 {
            return 1;
        }
        i += 1;
    }
}

unsafe fn clonkfs_cstr_len(p: *const c_char) -> usize {
    strlen(p)
}

unsafe fn clonkfs_name_valid(name: *const c_char) -> i32 {
    if name.is_null() {
        return 0;
    }
    let len: usize = clonkfs_cstr_len(name);
    if len == 0 {
        return 0;
    }
    if clonkfs_cstr_eq(name, clonkfs_cstr(b".\0")) == 1 {
        return 0;
    }
    if clonkfs_cstr_eq(name, clonkfs_cstr(b"..\0")) == 1 {
        return 0;
    }
    let mut i: usize = 0;
    while unsafe { *name.add(i) } != 0 {
        let c: u8 = unsafe { *name.add(i) } as u8;
        if c == b'/' || c < 0x20 {
            return 0;
        }
        if i >= CLONKFS_NAME_MAX {
            return 0;
        }
        i += 1;
    }
    return 1;
}

unsafe fn clonkfs_fill_directory_entry(entry: *mut u8, name: *const c_char, inode_id: u32, ty: u32) {
    if entry.is_null() || name.is_null() {
        return;
    }
    unsafe { memset(entry as *mut c_void, 0, CLONKFS_DIR_ENTRY_BYTES) };
    unsafe { core::ptr::write_volatile(entry, 1) };
    unsafe { core::ptr::write_volatile(entry.add(1), ty as u8) };
    clonkfs_write_u32(entry, 4, inode_id);
    let len: usize = clonkfs_cstr_len(name);
    let mut j: usize = 0;
    while j < len && j < CLONKFS_NAME_MAX {
        unsafe { core::ptr::write_volatile(entry.add(8 + j), unsafe { *name.add(j) } as u8) };
        j += 1;
    }
}

unsafe fn clonkfs_dir_valid(e: *const u8) -> u8 {
    unsafe { core::ptr::read_volatile(e) }
}

unsafe fn clonkfs_dir_type(e: *const u8) -> u8 {
    unsafe { core::ptr::read_volatile(e.add(1)) }
}

unsafe fn clonkfs_dir_inode(e: *const u8) -> u32 {
    clonkfs_read_u32(e, 4)
}

unsafe fn clonkfs_dir_name_eq(e: *const u8, name: *const c_char) -> i32 {
    let mut buf = [0u8; 32];
    let mut i: usize = 0;
    while i < 32 {
        buf[i] = unsafe { core::ptr::read_volatile(e.add(8 + i)) };
        i += 1;
    }
    let mut len: usize = 0;
    while len < 32 && buf[len] != 0 {
        len += 1;
    }
    let mut j: usize = 0;
    let mut eq: bool = true;
    while j < len {
        if buf[j] as i32 != unsafe { *name.add(j) } as i32 {
            eq = false;
        }
        j += 1;
    }
    if unsafe { *name.add(len) } != 0 {
        eq = false;
    }
    if eq { 0 } else { 1 }
}

unsafe fn clonkfs_dir_read_entry(fs: *mut ClonkfsFs, inode_id: u32, idx: i32, out: *mut u8) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_DIR {
        return -1;
    }
    let size: u64 = clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE);
    if size == 0 {
        return 1;
    }
    let mut seen: i32 = 0;
    let mut block_idx: u32 = 0;
    while block_idx < CLONKFS_DIR_SLOTS {
        let data_block: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (block_idx as usize * 4));
        if data_block == CLONKFS_DATA_BLOCK_NOT_USED {
            break;
        }
        let mut buf = [0u8; 512];
        if clonkfs_read_block_data(fs, data_block, buf.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        let mut entry_off: u32 = 0;
        while entry_off + 40u32 <= 512u32 {
            let slot_end: u64 = (block_idx as u64) * 512 + (entry_off as u64 + 40);
            if slot_end > size {
                return 1;
            }
            let e = buf.as_ptr().add(entry_off as usize) as *const u8;
            let valid: u8 = clonkfs_dir_valid(e);
            if valid != 0 {
                if seen == idx {
                    if !out.is_null() {
                        unsafe { memcpy(out as *mut c_void, e as *const c_void, 40) };
                    }
                    return 0;
                }
                seen += 1;
            }
            entry_off += 40;
        }
        block_idx += 1;
    }
    return 1;
}

unsafe fn clonkfs_dir_write_entry(fs: *mut ClonkfsFs, inode_id: u32, entry: *const u8) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_DIR {
        return -1;
    }
    let size: u64 = clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE);

    let mut block_index: u32 = 0;
    while block_index < CLONKFS_DIRECT_BLOCKS as u32 {
        let direct_off = CLONKFS_INODE_DIRECT_0 + (block_index as usize * 4);
        let mut data_block: u32 = clonkfs_inode_u32(inode_buf, direct_off);
        let mut is_new = false;
        if data_block == CLONKFS_DATA_BLOCK_NOT_USED {
            // Only extend contiguously: stop if the previous block is unused.
            if block_index != 0 {
                let prev = clonkfs_inode_u32(inode_buf, direct_off - 4);
                if prev == CLONKFS_DATA_BLOCK_NOT_USED {
                    break;
                }
            }
            let free_block: i32 = clonkfs_get_free_data_block(fs);
            if free_block < 0 {
                break;
            }
            data_block = free_block as u32;
            clonkfs_inode_set_u32(inode_buf, direct_off, data_block);
            clonkfs_mark_data_block_used(fs, data_block);
            is_new = true;
        }

        let mut buf = [0u8; 512];
        if is_new {
            unsafe { memset(buf.as_mut_ptr() as *mut c_void, 0, 512) };
        } else if clonkfs_read_block_data(fs, data_block, buf.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }

        let mut slot: u32 = CLONKFS_DIR_SLOTS;
        let mut di: u32 = 0;
        while di < CLONKFS_DIR_SLOTS {
            let e = buf.as_ptr().add((di * 40) as usize) as *const u8;
            if clonkfs_dir_valid(e) == 0 {
                slot = di;
                break;
            }
            di += 1;
        }
        if slot != CLONKFS_DIR_SLOTS {
            unsafe { memcpy(buf.as_mut_ptr().add(slot as usize * 40) as *mut c_void, entry as *const c_void, 40) };
            if clonkfs_write_block_data(fs, data_block, buf.as_ptr()) != 0 {
                return -1;
            }
            let new_size: u64 = (block_index as u64) * 512 + ((slot + 1) as u64) * 40;
            if new_size > size {
                clonkfs_inode_set_u64(inode_buf, CLONKFS_INODE_SIZE, new_size);
                if clonkfs_write_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *const u8) != 0 {
                    return -1;
                }
            }
            return 0;
        }
        block_index += 1;
    }
    -1
}

unsafe fn clonkfs_dir_find_entry(fs: *mut ClonkfsFs, inode_id: u32, name: *const c_char, out: *mut u8) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_DIR {
        return -1;
    }
    let mut i: u32 = 0;
    let max_entries: u32 = CLONKFS_DIR_SLOTS * CLONKFS_DIR_SLOTS;
    while i < max_entries {
        let mut entry_buf: [u8; 40] = [0u8; 40];
        let rc: i32 = clonkfs_dir_read_entry(fs, inode_id, i as i32, entry_buf.as_mut_ptr() as *mut u8);
        if rc != 0 {
            break;
        }
        if clonkfs_dir_name_eq(entry_buf.as_ptr() as *const u8, name) == 0 {
            if !out.is_null() {
                unsafe { memcpy(out as *mut c_void, entry_buf.as_ptr() as *const c_void, 40) };
            }
            return 0;
        }
        i += 1;
    }
    -1
}

unsafe fn clonkfs_dir_remove_entry(fs: *mut ClonkfsFs, inode_id: u32, name: *const c_char) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_DIR {
        return -1;
    }
    let mut size: u64 = clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE);

    let mut block_index: u32 = 0;
    while block_index < CLONKFS_DIRECT_BLOCKS as u32 {
        let first_block: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (block_index as usize * 4));
        if first_block == CLONKFS_DATA_BLOCK_NOT_USED {
            break;
        }
        let mut buf = [0u8; 512];
        if clonkfs_read_block_data(fs, first_block, buf.as_mut_ptr() as *mut u8) != 0 {
            return -1;
        }
        let mut i: u32 = 0;
        while i < CLONKFS_DIR_SLOTS {
            let e = buf.as_ptr().add((i * 40) as usize) as *const u8;
            let valid: u8 = clonkfs_dir_valid(e);
            if valid != 0 && clonkfs_dir_name_eq(e, name) == 0 {
                unsafe { memset(buf.as_mut_ptr().add(i as usize * 40) as *mut c_void, 0, 40) };
                if clonkfs_write_block_data(fs, first_block, buf.as_ptr()) != 0 {
                    return -1;
                }
                let candidate: u64 = (block_index as u64) * 512 + ((i + 1) as u64) * 40;
                if candidate >= size {
                    let mut ns: u64 = 0;
                    let mut scan_block: u32 = 0;
                    let mut done = false;
                    while scan_block < CLONKFS_DIRECT_BLOCKS as u32 && !done {
                        let scan_data = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (scan_block as usize * 4));
                        if scan_data == CLONKFS_DATA_BLOCK_NOT_USED {
                            break;
                        }
                        let mut scan = [0u8; 512];
                        if clonkfs_read_block_data(fs, scan_data, scan.as_mut_ptr() as *mut u8) != 0 {
                            return -1;
                        }
                        let mut slot = 0u32;
                        while slot < CLONKFS_DIR_SLOTS {
                            let slot_end: u64 = (scan_block as u64) * 512 + ((slot + 1) as u64) * 40;
                            if slot_end > size {
                                done = true;
                                break;
                            }
                            let e2 = scan.as_ptr().add((slot * 40) as usize) as *const u8;
                            if clonkfs_dir_valid(e2) != 0 {
                                ns = slot_end;
                            }
                            slot += 1;
                        }
                        scan_block += 1;
                    }
                    if ns != size {
                        size = ns;
                        clonkfs_inode_set_u64(inode_buf, CLONKFS_INODE_SIZE, size);
                        if clonkfs_write_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *const u8) != 0 {
                            return -1;
                        }
                    }
                }
                return 0;
            }
            i += 1;
        }
        block_index += 1;
    }
    -1
}

unsafe fn clonkfs_allocate_new_inode(fs: *mut ClonkfsFs, parent_inode: u32, ty: u32, name: *const c_char, inode_id_out: *mut u32) -> i32 {
    if fs.is_null() || name.is_null() || clonkfs_name_valid(name) == 0 {
        return -1;
    }
    let new_inode_id: i32 = clonkfs_get_free_inode(fs);
    if new_inode_id < 0 {
        return -1;
    }
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_ID, new_inode_id as u32);
    clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_PARENT, parent_inode);
    clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_FLAGS, CLONKFS_FLAG_ALLOCATED);
    clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_TYPE, ty);
    clonkfs_inode_set_u64(inode_buf, CLONKFS_INODE_SIZE, 0);
    if clonkfs_mark_inode_used(fs, new_inode_id as u32) != 0 {
        return -1;
    }
    if clonkfs_write_inode_bytes(fs, new_inode_id as u32, inode_buf) != 0 {
        clonkfs_mark_inode_free(fs, new_inode_id as u32);
        return -1;
    }
    unsafe { core::ptr::write(inode_id_out, new_inode_id as u32) };
    0
}

unsafe fn clonkfs_write_file_block(fs: *mut ClonkfsFs, inode_id: u32, block_index: u32, buf: *const u8) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if block_index as u64 >= CLONKFS_DIRECT_BLOCKS as u64 + CLONKFS_INDIRECT_ENTRIES as u64 {
        return -1;
    }
    let mut data_block: u32 = clonkfs_inode_get_block(fs, inode_buf, block_index);
    if data_block == CLONKFS_DATA_BLOCK_NOT_USED {
        let block: i32 = clonkfs_get_free_data_block(fs);
        if block < 0 {
            return -1;
        }
        data_block = block as u32;
        if clonkfs_inode_set_block(fs, inode_buf, block_index, data_block) != 0 {
            return -1;
        }
        clonkfs_mark_data_block_used(fs, data_block);
    }
    if clonkfs_write_block_data(fs, data_block, buf) != 0 {
        return -1;
    }
    if clonkfs_write_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *const u8) != 0 {
        return -1;
    }
    0
}

unsafe fn clonkfs_read_file_block(fs: *mut ClonkfsFs, inode_id: u32, block_index: u32, buf: *mut u8) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if block_index as u64 >= CLONKFS_DIRECT_BLOCKS as u64 + CLONKFS_INDIRECT_ENTRIES as u64 {
        return -1;
    }
    let data_block: u32 = clonkfs_inode_get_block(fs, inode_buf, block_index);
    if data_block == CLONKFS_DATA_BLOCK_NOT_USED {
        unsafe { memset(buf as *mut c_void, 0, 512) };
        return 0;
    }
    clonkfs_read_block_data(fs, data_block, buf)
}

unsafe fn clonkfs_compute_checksum(data: *const u8, length: usize) -> u32 {
    crc32(data, length)
}

unsafe fn clonkfs_verify_metadata_checksums(fs: *mut ClonkfsFs) -> i32 {
    let mut sb_buf: [u8; 512] = [0u8; 512];
    if blockdev_read_sectors((*fs).dev, 0, 1, sb_buf.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let sbp: *const u8 = sb_buf.as_ptr() as *const u8;
    let stored: u32 = clonkfs_read_u32(sbp, CLONKFS_SB_CHECKSUM);
    clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_CHECKSUM, 0);
    let computed: u32 = clonkfs_compute_checksum(sbp, 512);
    clonkfs_write_u32(sb_buf.as_mut_ptr() as *mut u8, CLONKFS_SB_CHECKSUM, stored);
    if computed != stored {
        return -1;
    }
    let inode_table_blocks: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_INODE_TABLE_BLOCKS);
    if inode_table_blocks >= 4 {
        let table_size: usize = (inode_table_blocks * CLONKFS_BLOCK_SIZE_512) as usize;
        let table: *mut u8 = kmalloc(table_size) as *mut u8;
        if table.is_null() {
            return -1;
        }
        if blockdev_read_sectors((*fs).dev, clonkfs_sb_u32(fs, CLONKFS_SB_INODE_TABLE_BLOCK) as u64, inode_table_blocks, table) != 0 {
            kfree(table as *mut c_void);
            return -1;
        }
        let table_stored: u32 = clonkfs_read_u32(table, table_size - 4);
        clonkfs_write_u32(table, table_size - 4, 0);
        let table_computed: u32 = clonkfs_compute_checksum(table, table_size);
        clonkfs_write_u32(table, table_size - 4, table_stored);
        kfree(table as *mut c_void);
        if table_stored != table_computed {
            return -1;
        }
    }
    return 0;
}

unsafe fn clonkfs_file_read(fs: *mut ClonkfsFs, inode_id: u32, offset: u64, mut size: u64, buf: *mut c_void, got: *mut u64) -> i32 {
    if fs.is_null() || buf.is_null() || got.is_null() {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(got, 0) };
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    let inode_size: u64 = clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE);
    if offset >= inode_size {
        unsafe { core::ptr::write(got, 0) };
        return 0;
    }
    let available: u64 = inode_size - offset;
    if size > available {
        size = available;
    }
    let mut ind = [0u32; CLONKFS_INDIRECT_ENTRIES as usize];
    let indirect = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_INDIRECT);
    if indirect != 0 {
        let mut ibuf = [0u8; 512];
        if clonkfs_read_block_data(fs, indirect, ibuf.as_mut_ptr()) == 0 {
            let mut e = 0;
            while e < CLONKFS_INDIRECT_ENTRIES {
                ind[e as usize] = clonkfs_read_u32(ibuf.as_ptr(), e as usize * 4);
                e += 1;
            }
        }
    }
    let mut bytes_written: u64 = 0;
    let mut index: u64 = offset / 512;
    let end_index: u64 = (offset + size + 511) / 512;
    while index < end_index && index < CLONKFS_DIRECT_BLOCKS as u64 + CLONKFS_INDIRECT_ENTRIES as u64 {
        let data_block: u32 = if index < CLONKFS_DIRECT_BLOCKS as u64 {
            clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (index as usize * 4))
        } else {
            ind[(index as usize) - CLONKFS_DIRECT_BLOCKS]
        };
        if data_block == CLONKFS_DATA_BLOCK_NOT_USED {
            break;
        }
        let mut chunk = [0u8; 512];
        if clonkfs_read_block_data(fs, data_block, chunk.as_mut_ptr()) != 0 {
            return VFS_ERR_IO;
        }
        let start: u64 = index * 512;
        let chunk_start: u64 = if start < offset { offset - start } else { 0 };
        let chunk_end: u64 = start + 512;
        let read_end: u64 = offset + size;
        let copy_begin: u64 = start + chunk_start;
        let copy_end: u64 = if chunk_end < read_end { chunk_end } else { read_end };
        if copy_end > copy_begin {
            let length: u64 = copy_end - copy_begin;
            let dst = (buf as *mut u8).add(bytes_written as usize) as *mut c_void;
            let src = chunk.as_ptr().add(chunk_start as usize) as *const c_void;
            unsafe { memcpy(dst, src, length as usize) };
            bytes_written += length;
        }
        index += 1;
    }
    unsafe { core::ptr::write(got, bytes_written) };
    0
}

unsafe fn clonkfs_file_write(fs: *mut ClonkfsFs, inode_id: u32, mut offset: u64, size: u64, buf: *const u8, written: *mut u64) -> i32 {
    if fs.is_null() || buf.is_null() || written.is_null() {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(written, 0) };
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    let inode_size: u64 = clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE);
    let end: u64 = offset + size;
    if end > CLONKFS_MAX_FILE_SIZE {
        return VFS_ERR_LIMIT;
    }
    if offset > inode_size {
        offset = inode_size;
    }
    if size == 0 {
        unsafe { core::ptr::write(written, 0) };
        return 0;
    }
    let mut ind = [0u32; CLONKFS_INDIRECT_ENTRIES as usize];
    let mut indirect = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_INDIRECT);
    if indirect != 0 {
        let mut ibuf = [0u8; 512];
        if clonkfs_read_block_data(fs, indirect, ibuf.as_mut_ptr()) == 0 {
            let mut e = 0;
            while e < CLONKFS_INDIRECT_ENTRIES {
                ind[e as usize] = clonkfs_read_u32(ibuf.as_ptr(), e as usize * 4);
                e += 1;
            }
        }
    }
    let mut ind_dirty = false;
    let mut total: u64 = 0;
    let mut block_index: u64 = offset / 512;
    let mut block_offset: u64 = offset % 512;
    while total < size && block_index < CLONKFS_DIRECT_BLOCKS as u64 + CLONKFS_INDIRECT_ENTRIES as u64 {
        let mut chunk = [0u8; 512];
        let mut data_block: u32 = if block_index < CLONKFS_DIRECT_BLOCKS as u64 {
            clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (block_index as usize * 4))
        } else {
            ind[(block_index as usize) - CLONKFS_DIRECT_BLOCKS]
        };
        if data_block == CLONKFS_DATA_BLOCK_NOT_USED {
            let block: i32 = clonkfs_get_free_data_block(fs);
            if block < 0 {
                break;
            }
            data_block = block as u32;
            if block_index < CLONKFS_DIRECT_BLOCKS as u64 {
                clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (block_index as usize * 4), data_block);
            } else {
                ind[(block_index as usize) - CLONKFS_DIRECT_BLOCKS] = data_block;
                ind_dirty = true;
            }
            clonkfs_mark_data_block_used(fs, data_block);
            unsafe { memset(chunk.as_mut_ptr() as *mut c_void, 0, 512) };
            if clonkfs_write_block_data(fs, data_block, chunk.as_ptr()) != 0 {
                return VFS_ERR_IO;
            }
        } else if clonkfs_read_block_data(fs, data_block, chunk.as_mut_ptr()) != 0 {
            return VFS_ERR_IO;
        }
        let room: u64 = 512 - block_offset;
        let mut chunk_to_write: u64 = size - total;
        if chunk_to_write > room {
            chunk_to_write = room;
        }
        unsafe { memcpy(chunk.as_mut_ptr().add(block_offset as usize) as *mut c_void, buf.add(total as usize) as *const c_void, chunk_to_write as usize) };
        if clonkfs_write_block_data(fs, data_block, chunk.as_ptr()) != 0 {
            return VFS_ERR_IO;
        }
        total += chunk_to_write;
        block_index += 1;
        block_offset = 0;
    }
    if ind_dirty {
        if indirect == 0 {
            let b = clonkfs_get_free_data_block(fs);
            if b < 0 {
                return VFS_ERR_NO_SPACE;
            }
            indirect = b as u32;
            clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_INDIRECT, indirect);
            clonkfs_mark_data_block_used(fs, indirect);
        }
        let mut ibuf = [0u8; 512];
        let mut e = 0;
        while e < CLONKFS_INDIRECT_ENTRIES {
            clonkfs_write_u32(ibuf.as_mut_ptr(), e as usize * 4, ind[e as usize]);
            e += 1;
        }
        if clonkfs_write_block_data(fs, indirect, ibuf.as_ptr()) != 0 {
            return VFS_ERR_IO;
        }
    }
    if end > inode_size || ind_dirty {
        if end > inode_size {
            clonkfs_inode_set_u64(inode_buf, CLONKFS_INODE_SIZE, end);
        }
        if clonkfs_write_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *const u8) != 0 {
            return VFS_ERR_IO;
        }
    }
    unsafe { core::ptr::write(written, total) };
    0
}

unsafe fn clonkfs_file_truncate(fs: *mut ClonkfsFs, inode_id: u32, target_size: u64) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    if target_size > CLONKFS_MAX_FILE_SIZE {
        return VFS_ERR_LIMIT;
    }
    let mut i: u32 = 0;
    while i < CLONKFS_DIRECT_BLOCKS as u32 {
        let db: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (i as usize * 4));
        if db != CLONKFS_DATA_BLOCK_NOT_USED && (i as u64 + 1) * 512 > target_size {
            break;
        }
        if db != CLONKFS_DATA_BLOCK_NOT_USED && (i as u64 + 1) * 512 <= target_size {
            i += 1;
            continue;
        }
        if db != CLONKFS_DATA_BLOCK_NOT_USED {
            clonkfs_mark_data_block_free(fs, db);
            clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (i as usize * 4), CLONKFS_DATA_BLOCK_NOT_USED);
        }
        i += 1;
    }
    clonkfs_inode_set_u64(inode_buf, CLONKFS_INODE_SIZE, target_size);
    if clonkfs_write_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *const u8) != 0 {
        return VFS_ERR_IO;
    }
    return 0;
}


unsafe fn clonkfs_discard_new_inode(fs: *mut ClonkfsFs, inode_id: u32, extra_block: u32) {
    if extra_block != 0 {
        clonkfs_mark_data_block_free(fs, extra_block);
    }
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) == 0 {
        let inode_buf = inode.as_mut_ptr() as *mut u8;
        let mut i: u32 = 0;
        while i < CLONKFS_DIRECT_BLOCKS as u32 {
            let db = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (i as usize * 4));
            if db != 0 && db != extra_block {
                clonkfs_mark_data_block_free(fs, db);
            }
            i += 1;
        }
    }
    clonkfs_mark_inode_free(fs, inode_id);
}

unsafe fn clonkfs_allocate_directory(fs: *mut ClonkfsFs, parent_inode_id: u32, name: *const c_char, new_inode_id: *mut u32) -> i32 {
    if fs.is_null() || name.is_null() || clonkfs_name_valid(name) == 0 {
        return VFS_ERR_INVALID;
    }
    if clonkfs_dir_find_entry(fs, parent_inode_id, name, core::ptr::null_mut()) == 0 {
        return VFS_ERR_EXISTS;
    }
    let mut inode_id_local: u32 = 0;
    let inode_id: i32 = clonkfs_allocate_new_inode(fs, parent_inode_id, CLONKFS_TYPE_DIR, name, &mut inode_id_local);
    if inode_id < 0 {
        return VFS_ERR_NO_SPACE;
    }
    let inode_num: u32 = inode_id_local;
    let block: i32 = clonkfs_get_free_data_block(fs);
    if block < 0 {
        clonkfs_discard_new_inode(fs, inode_num, 0);
        return VFS_ERR_NO_SPACE;
    }
    clonkfs_mark_data_block_used(fs, block as u32);
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_num, inode.as_mut_ptr() as *mut u8) != 0 {
        clonkfs_discard_new_inode(fs, inode_num, block as u32);
        return VFS_ERR_IO;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_DIRECT_0, block as u32);
    clonkfs_inode_set_u64(inode_buf, CLONKFS_INODE_SIZE, (2 * 40) as u64);
    if clonkfs_write_inode_bytes(fs, inode_num, inode.as_mut_ptr() as *const u8) != 0 {
        clonkfs_discard_new_inode(fs, inode_num, block as u32);
        return VFS_ERR_IO;
    }
    let mut dirbuf: [u8; 512] = [0u8; 512];
    unsafe { memset(dirbuf.as_mut_ptr() as *mut c_void, 0, 512) };
    let dot_entry: *mut u8 = dirbuf.as_mut_ptr() as *mut u8;
    unsafe { clonkfs_fill_directory_entry(dot_entry, clonkfs_cstr(b".\0"), inode_num, CLONKFS_TYPE_DIR) };
    let dotdot_entry: *mut u8 = dirbuf.as_mut_ptr().add(40) as *mut u8;
    unsafe { clonkfs_fill_directory_entry(dotdot_entry, clonkfs_cstr(b"..\0"), parent_inode_id, CLONKFS_TYPE_DIR) };
    if clonkfs_write_block_data(fs, block as u32, dirbuf.as_ptr()) != 0 {
        clonkfs_discard_new_inode(fs, inode_num, block as u32);
        return VFS_ERR_IO;
    }
    let mut entry = [0u8; 40];
    unsafe { memset(entry.as_mut_ptr() as *mut c_void, 0, 40) };
    unsafe { clonkfs_fill_directory_entry(entry.as_mut_ptr() as *mut u8, name, inode_num, CLONKFS_TYPE_DIR) };
    if clonkfs_dir_write_entry(fs, parent_inode_id, entry.as_ptr() as *const u8) != 0 {
        clonkfs_discard_new_inode(fs, inode_num, block as u32);
        return VFS_ERR_IO;
    }
    if !new_inode_id.is_null() {
        unsafe { core::ptr::write(new_inode_id, inode_num) };
    }
    0
}

unsafe fn clonkfs_create_file(fs: *mut ClonkfsFs, parent_inode_id: u32, name: *const c_char, new_inode_id: *mut u32) -> i32 {
    if fs.is_null() || name.is_null() || clonkfs_name_valid(name) == 0 {
        return VFS_ERR_INVALID;
    }
    if clonkfs_dir_find_entry(fs, parent_inode_id, name, core::ptr::null_mut()) == 0 {
        return VFS_ERR_EXISTS;
    }
    let mut inode_id_local: u32 = 0;
    let inode_id: i32 = clonkfs_allocate_new_inode(fs, parent_inode_id, CLONKFS_TYPE_FILE, name, &mut inode_id_local);
    if inode_id < 0 {
        return VFS_ERR_NO_SPACE;
    }
    let inode_num: u32 = inode_id_local;
    let mut entry = [0u8; 40];
    unsafe { memset(entry.as_mut_ptr() as *mut c_void, 0, 40) };
    unsafe { clonkfs_fill_directory_entry(entry.as_mut_ptr() as *mut u8, name, inode_num, CLONKFS_TYPE_FILE) };
    if clonkfs_dir_write_entry(fs, parent_inode_id, entry.as_ptr() as *const u8) != 0 {
        clonkfs_discard_new_inode(fs, inode_num, 0);
        return VFS_ERR_IO;
    }
    if !new_inode_id.is_null() {
        unsafe { core::ptr::write(new_inode_id, inode_num) };
    }
    0
}

unsafe fn clonkfs_delete_inode(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    let mut i: u32 = 0;
    while i < CLONKFS_DIRECT_BLOCKS as u32 {
        let db: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (i as usize * 4));
        if db != CLONKFS_DATA_BLOCK_NOT_USED {
            clonkfs_mark_data_block_free(fs, db);
            clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_DIRECT_0 + (i as usize * 4), CLONKFS_DATA_BLOCK_NOT_USED);
        }
        i += 1;
    }
    let indirect: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_INDIRECT);
    if indirect != CLONKFS_DATA_BLOCK_NOT_USED {
        let mut ibuf = [0u8; 512];
        if clonkfs_read_block_data(fs, indirect, ibuf.as_mut_ptr()) == 0 {
            let mut e: u32 = 0;
            while e < CLONKFS_INDIRECT_ENTRIES {
                let db = clonkfs_read_u32(ibuf.as_ptr(), e as usize * 4);
                if db != 0 {
                    clonkfs_mark_data_block_free(fs, db);
                }
                e += 1;
            }
        }
        clonkfs_mark_data_block_free(fs, indirect);
        clonkfs_inode_set_u32(inode_buf, CLONKFS_INODE_INDIRECT, CLONKFS_DATA_BLOCK_NOT_USED);
    }
    clonkfs_mark_inode_free(fs, inode_id);
    unsafe { memset(inode.as_mut_ptr() as *mut c_void, 0, CLONKFS_INODE_BYTES) };
    if clonkfs_write_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *const u8) != 0 {
        return -1;
    }
    return 0;
}

unsafe fn clonkfs_remove_directory_if_empty(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) != CLONKFS_TYPE_DIR {
        return -1;
    }
    let first_block: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_DIRECT_0);
    if first_block == CLONKFS_DATA_BLOCK_NOT_USED {
        return 0;
    }
    let mut buf = [0u8; 512];
    if clonkfs_read_block_data(fs, first_block, buf.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let mut i: u32 = 0;
    while i < CLONKFS_DIR_SLOTS {
        let e = buf.as_ptr().add((i * 40) as usize) as *const u8;
        let valid: u8 = clonkfs_dir_valid(e);
        if valid == 1 {
            if clonkfs_dir_name_eq(e, clonkfs_cstr(b".\0")) == 0 || clonkfs_dir_name_eq(e, clonkfs_cstr(b"..\0")) == 0 {
                i += 1;
                continue;
            }
            return -1;
        }
        i += 1;
    }
    return 0;
}

unsafe fn clonkfs_lookup_inode(fs: *mut ClonkfsFs, path: *const c_char, out_inode_id: *mut u32) -> i32 {
    if fs.is_null() || path.is_null() || out_inode_id.is_null() {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(out_inode_id, clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE)) };
    let pathlen: usize = clonkfs_cstr_len(path);
    if pathlen == 0 || pathlen >= 256 {
        return VFS_ERR_LIMIT;
    }
    let mut pathbuf = [0u8; 256];
    let mut i: usize = 0;
    while i < pathlen {
        pathbuf[i] = unsafe { *path.add(i) } as u8;
        i += 1;
    }
    let mut current: u32 = unsafe { core::ptr::read(out_inode_id) };
    let mut pos: usize = 0;
    loop {
        while pos < pathlen && pathbuf[pos] == b'/' {
            pos += 1;
        }
        if pos >= pathlen {
            break;
        }
        let start: usize = pos;
        while pos < pathlen && pathbuf[pos] != b'/' {
            pos += 1;
        }
        let len: usize = pos - start;
        if len == 0 {
            break;
        }
        if len > CLONKFS_NAME_MAX {
            return VFS_ERR_INVALID;
        }
        let mut comp = [0u8; 32];
        let mut j: usize = 0;
        while j < len {
            comp[j] = pathbuf[start + j];
            j += 1;
        }
        comp[len] = 0;
        if clonkfs_name_valid(comp.as_ptr() as *const c_char) == 0 {
            return VFS_ERR_INVALID;
        }
        let mut entry_buf: [u8; 40] = [0u8; 40];
        let rc: i32 = clonkfs_dir_find_entry(fs, current, comp.as_ptr() as *const c_char, entry_buf.as_mut_ptr() as *mut u8);
        if rc != 0 {
            return VFS_ERR_NOT_FOUND;
        }
        current = clonkfs_dir_inode(entry_buf.as_ptr() as *const u8);
        if clonkfs_inode_type(fs, current) < 0 {
            return VFS_ERR_IO;
        }
    }
    unsafe { core::ptr::write(out_inode_id, current) };
    0
}

unsafe fn clonkfs_inode_type(fs: *mut ClonkfsFs, inode_id: u32) -> i32 {
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return -1;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) as i32
}

unsafe fn clonkfs_resolve_parent(fs: *mut ClonkfsFs, path: *const c_char, parent_inode: *mut u32, name: *mut u8, name_size: usize) -> i32 {
    if fs.is_null() || path.is_null() || parent_inode.is_null() || name.is_null() || name_size == 0 {
        return VFS_ERR_INVALID;
    }
    if clonkfs_cstr_eq(path, clonkfs_cstr(b"/\0")) == 1 {
        unsafe { core::ptr::write(parent_inode, clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE)) };
        unsafe { core::ptr::write(name, 0) };
        return 0;
    }
    let mut parent_path = [0u8; 62];
    let rc: i32 = clonkfs_path_split(path, parent_path.as_mut_ptr() as *mut u8, parent_path.len(), name, name_size);
    if rc != 0 {
        return VFS_ERR_INVALID;
    }
    let parent: *const c_char = if unsafe { *parent_path.as_ptr() } == 0 {
        clonkfs_cstr(b"/\0")
    } else {
        parent_path.as_ptr() as *const c_char
    };
    let mut resolved: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    if clonkfs_cstr_eq(parent, clonkfs_cstr(b"/\0")) == 1 {
        unsafe { core::ptr::write(parent_inode, resolved) };
    } else {
        let mut p: *const c_char = unsafe { parent.add(1) };
        while unsafe { *p } != 0 {
            let mut comp = [0u8; 32];
            let mut n: usize = 0;
            while unsafe { *p } != 0 && unsafe { *p } != 47 {
                if n + 1 >= 32 {
                    return VFS_ERR_INVALID;
                }
                comp[n] = unsafe { *p } as u8;
                n += 1;
                p = p.add(1);
            }
            comp[n] = 0;
            if unsafe { *p } == 47 {
                p = p.add(1);
            }
            let comp_cstr: *const c_char = clonkfs_cstr(&comp[..n]);
            let mut entry_buf: [u8; 40] = [0u8; 40];
            if clonkfs_dir_find_entry(fs, resolved, comp_cstr, entry_buf.as_mut_ptr() as *mut u8) != 0 {
                return VFS_ERR_NOT_FOUND;
            }
            resolved = clonkfs_dir_inode(entry_buf.as_ptr() as *const u8);
        }
        unsafe { core::ptr::write(parent_inode, resolved) };
    }
    return 0;
}

unsafe fn clonkfs_path_split(path: *const c_char, parent_path: *mut u8, parent_size: usize, name: *mut u8, name_size: usize) -> i32 {
    if path.is_null() || parent_path.is_null() || name.is_null() {
        return -1;
    }
    let mut slash: *const c_char = path;
    let mut idx: usize = 0;
    while unsafe { *path.add(idx) } != 0 {
        if unsafe { *path.add(idx) } == 47 {
            slash = path.add(idx);
        }
        idx += 1;
    }
    if slash == path {
        if name_size < 2 {
            return -1;
        }
        if unsafe { *path } == 0 || clonkfs_cstr_eq(path, clonkfs_cstr(b"/\0")) == 1 {
            unsafe { *(name.add(0)) = 0 };
            unsafe { *(parent_path.add(0)) = b'/' };
            unsafe { *(parent_path.add(1)) = 0 };
            return 0;
        }
        if unsafe { *path } == 47 {
            let mut n: usize = 0;
            let mut p: *const c_char = unsafe { path.add(1) };
            while unsafe { *p } != 0 && unsafe { *p } != 47 {
                if n + 1 >= name_size {
                    return -1;
                }
                unsafe { *(name.add(n)) = unsafe { *p } as u8 };
                n += 1;
                p = p.add(1);
            }
            unsafe { *(name.add(n)) = 0 };
            unsafe { *(parent_path.add(0)) = b'/' };
            unsafe { *(parent_path.add(1)) = 0 };
            return 0;
        }
    }
    let parent_len: usize = (slash as usize) - (path as usize);
    if parent_len == 0 {
        unsafe { *(parent_path.add(0)) = b'/' };
        unsafe { *(parent_path.add(1)) = 0 };
    } else {
        if parent_len + 1 > parent_size {
            return -1;
        }
        let mut k: usize = 0;
        while k < parent_len {
            unsafe { *(parent_path.add(k)) = unsafe { *path.add(k) } as u8 };
            k += 1;
        }
        unsafe { *(parent_path.add(parent_len)) = 0 };
    }
    let begin: *const c_char = unsafe { slash.add(1) };
    let mut n: usize = 0;
    while unsafe { *begin.add(n) } != 0 {
        if n + 1 >= name_size {
            return -1;
        }
        unsafe { *(name.add(n)) = unsafe { *begin.add(n) } as u8 };
        n += 1;
    }
    unsafe { *(name.add(n)) = 0 };
    return 0;
}




unsafe extern "C" fn clonkfs_vfs_open(m: *mut VfsMount, path: *const c_char, out: *mut VfsFile) -> i32 {
    if m.is_null() || out.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut inode_id: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    if path != core::ptr::null() && unsafe { *path } != 0 {
        let rc: i32 = clonkfs_lookup_inode(fs, path, &mut inode_id);
        if rc != 0 {
            return rc;
        }
    }
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    let inode_type: u32 = clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE);
    let inode_size: u64 = clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE);
    let handle_ptr: *mut ClonkfsHandle = kmalloc(core::mem::size_of::<ClonkfsHandle>()) as *mut ClonkfsHandle;
    if handle_ptr.is_null() {
        return VFS_ERR_NO_MEMORY;
    }
    let handle: &mut ClonkfsHandle = unsafe { &mut *handle_ptr };
    handle.inode_id = inode_id;
    handle.offset = 0;
    handle.dir_index = 0;
    handle.ty = inode_type;
    let o = &mut *out;
    o.mount = m as *mut c_void;
    o.fs_handle = handle_ptr as *mut c_void;
    o.size = inode_size;
    o.file_type = if inode_type == CLONKFS_TYPE_DIR { VFS_TYPE_DIR } else { VFS_TYPE_FILE };
    return 0;
}



unsafe extern "C" fn clonkfs_vfs_close(m: *mut VfsMount, f: *mut VfsFile) {
    let _ = m;
    if f.is_null() {
        return;
    }
    let fs_handle: *mut c_void = (*f).fs_handle;
    if fs_handle.is_null() {
        return;
    }
    kfree(fs_handle);
    (*f).fs_handle = core::ptr::null_mut();
}



unsafe extern "C" fn clonkfs_vfs_read(m: *mut VfsMount, f: *mut VfsFile, offset: u64, size: u64, buf: *mut c_void, got: *mut u64) -> i32 {
    if m.is_null() || f.is_null() || buf.is_null() || got.is_null() {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(got, 0) };
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let handle_ptr: *mut ClonkfsHandle = (*f).fs_handle as *mut ClonkfsHandle;
    if handle_ptr.is_null() {
        return VFS_ERR_INVALID;
    }
    let handle: &mut ClonkfsHandle = unsafe { &mut *handle_ptr };
    if ((*f).file_type) != VFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    return clonkfs_file_read(fs, handle.inode_id, offset, size, buf, got);
}



unsafe extern "C" fn clonkfs_vfs_write(m: *mut VfsMount, f: *mut VfsFile, offset: u64, size: u64, buf: *const c_void, written: *mut u64) -> i32 {
    if m.is_null() || f.is_null() || buf.is_null() || written.is_null() {
        return VFS_ERR_INVALID;
    }
    unsafe { core::ptr::write(written, 0) };
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let handle_ptr: *mut ClonkfsHandle = (*f).fs_handle as *mut ClonkfsHandle;
    if handle_ptr.is_null() {
        return VFS_ERR_INVALID;
    }
    let handle: &mut ClonkfsHandle = unsafe { &mut *handle_ptr };
    if ((*f).file_type) != VFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    return clonkfs_file_write(fs, handle.inode_id, offset, size, buf as *const u8, written);
}



unsafe extern "C" fn clonkfs_vfs_truncate(m: *mut VfsMount, f: *mut VfsFile, size: u64) -> i32 {
    if m.is_null() || f.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let handle_ptr: *mut ClonkfsHandle = (*f).fs_handle as *mut ClonkfsHandle;
    if handle_ptr.is_null() {
        return VFS_ERR_INVALID;
    }
    let handle: &mut ClonkfsHandle = unsafe { &mut *handle_ptr };
    if ((*f).file_type) != VFS_TYPE_FILE {
        return VFS_ERR_IS_DIRECTORY;
    }
    return clonkfs_file_truncate(fs, handle.inode_id, size);
}



unsafe extern "C" fn clonkfs_vfs_readdir(m: *mut VfsMount, path: *const c_char, idx: i32, name: *mut c_char, name_cap: usize, type_: *mut u32) -> i32 {
    if m.is_null() || path.is_null() || name.is_null() || name_cap == 0 || type_.is_null() || idx < 0 {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut dir_inode: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    if unsafe { *path } != 0 {
        let rc: i32 = clonkfs_lookup_inode(fs, path, &mut dir_inode);
        if rc != 0 {
            return rc;
        }
    }
    let mut entry_buf: [u8; 40] = [0u8; 40];
    let rc: i32 = clonkfs_dir_read_entry(fs, dir_inode, idx, entry_buf.as_mut_ptr() as *mut u8);
    if rc != 0 {
        return VFS_READDIR_EOF;
    }
    let mut name_len: usize = 0;
    while name_len < 32 && entry_buf[8 + name_len] != 0 {
        name_len += 1;
    }
    if name_len + 1 > name_cap {
        return VFS_ERR_LIMIT;
    }
    let mut j: usize = 0;
    while j < name_len {
        unsafe { core::ptr::write_volatile(name.add(j), entry_buf[8 + j] as c_char) };
        j += 1;
    }
    unsafe { core::ptr::write_volatile(name.add(name_len), 0 as c_char) };
    let entry_type: u8 = clonkfs_dir_type(entry_buf.as_ptr() as *const u8);
    unsafe { core::ptr::write(type_, if entry_type == CLONKFS_TYPE_DIR as u8 { VFS_TYPE_DIR } else { VFS_TYPE_FILE }) };
    return 0;
}



unsafe extern "C" fn clonkfs_vfs_stat(m: *mut VfsMount, path: *const c_char, size: *mut u64, type_: *mut u32) -> i32 {
    if m.is_null() || path.is_null() || size.is_null() || type_.is_null() {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut inode_id: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    if unsafe { *path } != 0 {
        let rc: i32 = clonkfs_lookup_inode(fs, path, &mut inode_id);
        if rc != 0 {
            return rc;
        }
    }
    let mut inode: [u8; CLONKFS_INODE_BYTES] = [0u8; CLONKFS_INODE_BYTES];
    if clonkfs_read_inode_bytes(fs, inode_id, inode.as_mut_ptr() as *mut u8) != 0 {
        return VFS_ERR_IO;
    }
    let inode_buf = inode.as_mut_ptr() as *mut u8;
    unsafe { core::ptr::write(size, clonkfs_inode_u64(inode_buf, CLONKFS_INODE_SIZE)) };
    unsafe { core::ptr::write(type_, if clonkfs_inode_u32(inode_buf, CLONKFS_INODE_TYPE) == CLONKFS_TYPE_DIR { VFS_TYPE_DIR } else { VFS_TYPE_FILE }) };
    return 0;
}



unsafe extern "C" fn clonkfs_vfs_create(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || unsafe { *path } == 0 {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut parent_inode: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    let mut name_buf = [0u8; 31];
    let rc: i32 = clonkfs_resolve_parent(fs, path, &mut parent_inode, name_buf.as_mut_ptr() as *mut u8, name_buf.len());
    if rc != 0 {
        return VFS_ERR_INVALID;
    }
    if unsafe { name_buf[0] } == 0 {
        return VFS_ERR_INVALID;
    }
    return clonkfs_create_file(fs, parent_inode, name_buf.as_ptr() as *const c_char, &mut parent_inode);
}



unsafe extern "C" fn clonkfs_vfs_unlink(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || unsafe { *path } == 0 {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut parent_inode: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    let mut name_buf = [0u8; 31];
    let rc: i32 = clonkfs_resolve_parent(fs, path, &mut parent_inode, name_buf.as_mut_ptr() as *mut u8, name_buf.len());
    if rc != 0 {
        return VFS_ERR_INVALID;
    }
    if unsafe { name_buf[0] } == 0 {
        return VFS_ERR_INVALID;
    }
    let mut entry_buf: [u8; 40] = [0u8; 40];
    let rc2: i32 = clonkfs_dir_find_entry(fs, parent_inode, name_buf.as_ptr() as *const c_char, entry_buf.as_mut_ptr() as *mut u8);
    if rc2 != 0 {
        return VFS_ERR_NOT_FOUND;
    }
    if clonkfs_dir_type(entry_buf.as_ptr() as *const u8) == CLONKFS_TYPE_DIR as u8 {
        return VFS_ERR_IS_DIRECTORY;
    }
    let first_cluster: u32 = clonkfs_dir_inode(entry_buf.as_ptr() as *const u8);
    let rc3: i32 = clonkfs_dir_remove_entry(fs, parent_inode, name_buf.as_ptr() as *const c_char);
    if rc3 != 0 {
        return VFS_ERR_IO;
    }
    let rc4: i32 = clonkfs_delete_inode(fs, first_cluster);
    if rc4 != 0 {
        return VFS_ERR_IO;
    }
    return 0;
}



unsafe extern "C" fn clonkfs_vfs_mkdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || unsafe { *path } == 0 {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut parent_inode: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    let mut name_buf = [0u8; 31];
    let rc: i32 = clonkfs_resolve_parent(fs, path, &mut parent_inode, name_buf.as_mut_ptr() as *mut u8, name_buf.len());
    if rc != 0 {
        return VFS_ERR_INVALID;
    }
    if unsafe { name_buf[0] } == 0 {
        return VFS_ERR_INVALID;
    }
    let mut inode_id: u32 = 0;
    return clonkfs_allocate_directory(fs, parent_inode, name_buf.as_ptr() as *const c_char, &mut inode_id);
}



unsafe extern "C" fn clonkfs_vfs_rmdir(m: *mut VfsMount, path: *const c_char) -> i32 {
    if m.is_null() || path.is_null() || unsafe { *path } == 0 {
        return VFS_ERR_INVALID;
    }
    let vms = &mut *m;
    if vms.fs_data.is_null() {
        return VFS_ERR_INVALID;
    }
    let fs: *mut ClonkfsFs = vms.fs_data as *mut ClonkfsFs;
    if fs.is_null() {
        return VFS_ERR_INVALID;
    }
    if clonkfs_fs_valid(fs) != 0 {
        return VFS_ERR_OPERATION;
    }
    let mut parent_inode: u32 = clonkfs_sb_u32(fs, CLONKFS_SB_ROOT_INODE);
    let mut name_buf = [0u8; 31];
    let rc: i32 = clonkfs_resolve_parent(fs, path, &mut parent_inode, name_buf.as_mut_ptr() as *mut u8, name_buf.len());
    if rc != 0 {
        return VFS_ERR_INVALID;
    }
    if unsafe { name_buf[0] } == 0 {
        return VFS_ERR_INVALID;
    }
    let mut entry_buf: [u8; 40] = [0u8; 40];
    let rc2: i32 = clonkfs_dir_find_entry(fs, parent_inode, name_buf.as_ptr() as *const c_char, entry_buf.as_mut_ptr() as *mut u8);
    if rc2 != 0 {
        return VFS_ERR_NOT_FOUND;
    }
    if clonkfs_dir_type(entry_buf.as_ptr() as *const u8) != CLONKFS_TYPE_DIR as u8 {
        return VFS_ERR_NOT_DIRECTORY;
    }
    let dir_inode: u32 = clonkfs_dir_inode(entry_buf.as_ptr() as *const u8);
    let rc3: i32 = clonkfs_remove_directory_if_empty(fs, dir_inode);
    if rc3 != 0 {
        return VFS_ERR_NOT_EMPTY;
    }
    let rc4: i32 = clonkfs_dir_remove_entry(fs, parent_inode, name_buf.as_ptr() as *const c_char);
    if rc4 != 0 {
        return VFS_ERR_IO;
    }
    let rc5: i32 = clonkfs_delete_inode(fs, dir_inode);
    if rc5 != 0 {
        return VFS_ERR_IO;
    }
    return 0;
}



unsafe fn clonkfs_validate_superblock(sb: *const u8, dev: *mut BlockDevice) -> i32 {
    if sb.is_null() || dev.is_null() {
        return -1;
    }
    if clonkfs_magic_eq(sb) == 0 {
        return -1;
    }
    let version: u32 = clonkfs_read_u32(sb, CLONKFS_SB_VERSION);
    if version != CLONKFS_VERSION || clonkfs_read_u32(sb, CLONKFS_SB_BLOCK_SIZE) != CLONKFS_BLOCK_SIZE {
        return -1;
    }
    let inode_count: u32 = clonkfs_read_u32(sb, CLONKFS_SB_INODE_COUNT);
    let root_inode: u32 = clonkfs_read_u32(sb, CLONKFS_SB_ROOT_INODE);
    if inode_count == 0 || root_inode == 0 || root_inode >= inode_count {
        return -1;
    }
    let total_blocks: u32 = clonkfs_read_u32(sb, CLONKFS_SB_TOTAL_BLOCKS);
    if total_blocks == 0 || unsafe { (*dev).sector_count } < total_blocks as u64 {
        return -1;
    }
    let data_region_block: u32 = clonkfs_read_u32(sb, CLONKFS_SB_DATA_REGION_BLOCK);
    if data_region_block >= total_blocks {
        return -1;
    }
    if clonkfs_read_u32(sb, CLONKFS_SB_INODE_BITMAP_BLOCK) == 0 || clonkfs_read_u32(sb, CLONKFS_SB_INODE_BITMAP_BLOCKS) == 0
        || clonkfs_read_u32(sb, CLONKFS_SB_DATA_BITMAP_BLOCK) == 0 || clonkfs_read_u32(sb, CLONKFS_SB_DATA_BITMAP_BLOCKS) == 0
        || clonkfs_read_u32(sb, CLONKFS_SB_INODE_TABLE_BLOCK) == 0 || clonkfs_read_u32(sb, CLONKFS_SB_INODE_TABLE_BLOCKS) == 0 {
        return -1;
    }
    let inode_bitmap_end: u64 = clonkfs_read_u32(sb, CLONKFS_SB_INODE_BITMAP_BLOCK) as u64 + clonkfs_read_u32(sb, CLONKFS_SB_INODE_BITMAP_BLOCKS) as u64;
    let data_bitmap_end: u64 = clonkfs_read_u32(sb, CLONKFS_SB_DATA_BITMAP_BLOCK) as u64 + clonkfs_read_u32(sb, CLONKFS_SB_DATA_BITMAP_BLOCKS) as u64;
    let inode_table_end: u64 = clonkfs_read_u32(sb, CLONKFS_SB_INODE_TABLE_BLOCK) as u64 + clonkfs_read_u32(sb, CLONKFS_SB_INODE_TABLE_BLOCKS) as u64;
    if (clonkfs_read_u32(sb, CLONKFS_SB_DATA_BITMAP_BLOCK) as u64) < inode_bitmap_end {
        return -1;
    }
    if (clonkfs_read_u32(sb, CLONKFS_SB_INODE_TABLE_BLOCK) as u64) < data_bitmap_end {
        return -1;
    }
    if (data_region_block as u64) < inode_table_end {
        return -1;
    }
    if inode_table_end > total_blocks as u64 {
        return -1;
    }
    let inode_bits: u64 = clonkfs_read_u32(sb, CLONKFS_SB_INODE_BITMAP_BLOCKS) as u64 * 512 * 8;
    if inode_bits < inode_count as u64 {
        return -1;
    }
    let data_bits: u64 = clonkfs_read_u32(sb, CLONKFS_SB_DATA_BITMAP_BLOCKS) as u64 * 512 * 8;
    if data_bits < (total_blocks as u64) - (data_region_block as u64) {
        return -1;
    }
    return 0;
}
