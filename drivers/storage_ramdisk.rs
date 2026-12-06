//! RAM disk block device backed by Limine modules / boot info.
//! Rust port of `c/drivers/storage/ramdisk.c`.

use core::ffi::c_char;

use crate::mm::heap::kmalloc;
use crate::task::blockdev::{blockdev_register, BlockDevice};
use crate::task::usermode::limine_module_request;

const BLOCKDEV_SECTOR_SIZE: u64 = 512;
const CLONK_BOOT_INFO_MAGIC: u32 = 0x434C_4E4B;
const CLONK_BOOT_INFO_PHYS: u64 = 0x6000;

#[repr(C)]
struct RamdiskData {
    buffer: *mut u8,
    byte_size: u64,
}

#[repr(C)]
struct ClonkBootInfo {
    magic: u32,
    boot_mode: u32,
    clonkfs_addr: u64,
    clonkfs_size: u64,
}

extern "C" {
    fn outb(port: u16, value: u8);
}

unsafe fn rd_putc(c: u8) {
    outb(0x3F8, c);
}
unsafe fn rd_write(s: *const c_char) {
    let mut p = s as *const u8;
    while *p != 0 {
        rd_putc(*p);
        p = p.add(1);
    }
}
unsafe fn rd_hex64(mut v: u64) {
    const D: &[u8; 16] = b"0123456789ABCDEF";
    rd_write(b"0x\0".as_ptr() as *const c_char);
    for i in (0..16).rev() {
        rd_putc(D[((v >> (i * 4)) & 0xF) as usize]);
    }
}

unsafe fn is_userspace_module(path: *const c_char) -> i32 {
    if path.is_null() { return 0; }
    let mut p = path;
    while *p != 0 {
        let mut a = p as *const u8;
        let b = b"init.elf\0";
        let mut bi = 0usize;
        while *a != 0 && bi < b.len() && *a == b[bi] {
            a = a.add(1);
            bi += 1;
        }
        if bi == b.len() - 1 { return 1; }
        p = p.add(1);
    }
    0
}

unsafe fn is_ahci_root_marker(file: *const core::ffi::c_void) -> i32 {
    // LimineFile layout: { revision, address, size, path, string, ... }
    if file.is_null() { return 0; }
    let string = *(file as *const *const c_char).add(4);
    if !string.is_null() {
        let expected = b"clonk.storage=ahci\0";
        let mut i = 0usize;
        while string.add(i).read() != 0 && i < expected.len() && string.add(i).read() == expected[i] {
            i += 1;
        }
        if i < expected.len() && string.add(i).read() == 0 && expected[i] == 0 {
            return 1;
        }
    }
    let path = *(file as *const *const c_char).add(3);
    if path.is_null() { return 0; }
    // path ends with "ahci-root.flag"
    let suffix = b"ahci-root.flag\0";
    // compute lengths
    let mut plen = 0usize;
    while path.add(plen).read() != 0 { plen += 1; }
    let mut slen = 0usize;
    while slen < suffix.len() && suffix[slen] != 0 { slen += 1; }
    if slen > plen { return 0; }
    let mut offset = plen - slen;
    let mut i = 0usize;
    while i < slen {
        if path.add(offset + i).read() != suffix[i] { return 0; }
        i += 1;
    }
    1
}

#[repr(C)]
struct LimineFile {
    revision: u64,
    address: *mut core::ffi::c_void,
    size: u64,
    path: *mut c_char,
    string: *mut c_char,
    _media_type: u32,
    _unused: u32,
    _tftp_ip: u32,
    _tftp_port: u32,
    _partition_index: u32,
    _mbr_disk_id: u32,
    _gpt_disk_uuid: *mut core::ffi::c_void,
    _gpt_part_uuid: *mut core::ffi::c_void,
    _part_uuid: *mut core::ffi::c_void,
}

#[repr(C)]
struct LimineModuleResponse {
    revision: u64,
    module_count: u64,
    modules: *mut *mut LimineFile,
}

unsafe fn register_ramdisk(name: *const c_char, buf: *mut u8, size: u64) {
    if size == 0 { return; }
    let dev = kmalloc(core::mem::size_of::<BlockDevice>()) as *mut BlockDevice;
    let rd = kmalloc(core::mem::size_of::<RamdiskData>()) as *mut RamdiskData;
    if dev.is_null() || rd.is_null() { return; }
    (*rd).buffer = buf;
    (*rd).byte_size = size;
    (*dev).name = name;
    (*dev).sector_count = (size + BLOCKDEV_SECTOR_SIZE - 1) / BLOCKDEV_SECTOR_SIZE;
    (*dev).sector_size = BLOCKDEV_SECTOR_SIZE as u32;
    (*dev).dev_data = rd as *mut core::ffi::c_void;
    (*dev).read = Some(ramdisk_read);
    (*dev).write = Some(ramdisk_write);
    (*dev).flush = None;
    (*dev).next = ptr::null_mut();
    blockdev_register(dev);
    rd_write(b"RAMDISK: registered \0".as_ptr() as *const c_char);
    rd_write(name);
    rd_write(b"\n\0".as_ptr() as *const c_char);
}

unsafe extern "C" fn ramdisk_read(dev_data: *mut core::ffi::c_void, lba: u64,
                                  count: u32, buffer: *mut core::ffi::c_void) -> i32 {
    let rd = &*(dev_data as *mut RamdiskData);
    let offset = lba * BLOCKDEV_SECTOR_SIZE;
    let length = count as u64 * BLOCKDEV_SECTOR_SIZE;
    if offset + length > rd.byte_size { return -1; }
    core::ptr::copy_nonoverlapping(rd.buffer.add(offset as usize), buffer as *mut u8, length as usize);
    0
}

unsafe extern "C" fn ramdisk_write(dev_data: *mut core::ffi::c_void, lba: u64,
                                   count: u32, buffer: *const core::ffi::c_void) -> i32 {
    let rd = &*(dev_data as *mut RamdiskData);
    let offset = lba * BLOCKDEV_SECTOR_SIZE;
    let length = count as u64 * BLOCKDEV_SECTOR_SIZE;
    if offset + length > rd.byte_size { return -1; }
    core::ptr::copy_nonoverlapping(buffer as *const u8, rd.buffer.add(offset as usize), length as usize);
    0
}

#[no_mangle]
pub unsafe extern "C" fn ramdisk_init() {
    let req = core::ptr::addr_of!(limine_module_request);
    let response = core::ptr::read_volatile(core::ptr::addr_of!((*req).response));
    if response.is_null() {
        let bi = (0xFFFF_8000_0000_0000u64 + CLONK_BOOT_INFO_PHYS) as *const ClonkBootInfo;
        if (*bi).magic == CLONK_BOOT_INFO_MAGIC && (*bi).clonkfs_size > 0 {
            rd_write(b"RAMDISK: using boot info module\0".as_ptr() as *const c_char);
            rd_write(b"\n\0".as_ptr() as *const c_char);
            let buf = (0xFFFF_8000_0000_0000u64 + (*bi).clonkfs_addr) as *mut u8;
            register_ramdisk(b"clonkfs-root\0".as_ptr() as *const c_char, buf, (*bi).clonkfs_size);
        } else {
            rd_write(b"RAMDISK: no Limine modules, skipping\0".as_ptr() as *const c_char);
            rd_write(b"\n\0".as_ptr() as *const c_char);
        }
        return;
    }

    let resp = &*response;
    let count = resp.module_count;
    rd_write(b"RAMDISK: module count \0".as_ptr() as *const c_char);
    rd_hex64(count);
    rd_write(b"\n\0".as_ptr() as *const c_char);

    let max_names = 8u64;
    let count = if count > max_names { max_names } else { count };

    let mut i = 0u64;
    while i < count {
        let file = *(resp.modules.add(i as usize));
        if file.is_null() || (*file).size == 0 {
            rd_write(b"RAMDISK: module NULL or empty\0".as_ptr() as *const c_char);
            rd_write(b"\n\0".as_ptr() as *const c_char);
            i += 1;
            continue;
        }
        if is_userspace_module((*file).path) != 0
            || is_userspace_module((*file).string) != 0
            || is_ahci_root_marker(file as *const core::ffi::c_void) != 0 {
            i += 1;
            continue;
        }
        rd_write(b"RAMDISK: module addr \0".as_ptr() as *const c_char);
        rd_hex64((*file).address as u64);
        rd_write(b" size \0".as_ptr() as *const c_char);
        rd_hex64((*file).size);
        rd_write(b"\n\0".as_ptr() as *const c_char);

        let dev = kmalloc(core::mem::size_of::<BlockDevice>()) as *mut BlockDevice;
        let rd = kmalloc(core::mem::size_of::<RamdiskData>()) as *mut RamdiskData;
        if dev.is_null() || rd.is_null() {
            i += 1;
            continue;
        }
        (*rd).buffer = (*file).address as *mut u8;
        (*rd).byte_size = (*file).size;
        let names = [b"ramdisk0\0", b"ramdisk1\0", b"ramdisk2\0", b"ramdisk3\0",
                     b"ramdisk4\0", b"ramdisk5\0", b"ramdisk6\0", b"ramdisk7\0"];
        (*dev).name = names[i as usize].as_ptr() as *const c_char;
        (*dev).sector_count = ((*file).size + BLOCKDEV_SECTOR_SIZE - 1) / BLOCKDEV_SECTOR_SIZE;
        (*dev).sector_size = BLOCKDEV_SECTOR_SIZE as u32;
        (*dev).dev_data = rd as *mut core::ffi::c_void;
        (*dev).read = Some(ramdisk_read);
        (*dev).write = Some(ramdisk_write);
        (*dev).flush = None;
        (*dev).next = ptr::null_mut();
        blockdev_register(dev);
        i += 1;
    }
}
