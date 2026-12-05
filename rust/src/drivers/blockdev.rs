//! Block device registry.
//! Rust port of `c/kernel/blockdev.c`.

use core::ffi::c_char;
use core::ptr;

#[repr(C)]
pub struct BlockDevice {
    pub name: *const c_char,
    pub sector_count: u64,
    pub sector_size: u32,
    _pad: u32,
    pub dev_data: *mut core::ffi::c_void,
    pub read: Option<unsafe extern "C" fn(*mut core::ffi::c_void, u64, u32, *mut core::ffi::c_void) -> i32>,
    pub write: Option<unsafe extern "C" fn(*mut core::ffi::c_void, u64, u32, *const core::ffi::c_void) -> i32>,
    pub flush: Option<unsafe extern "C" fn(*mut core::ffi::c_void) -> i32>,
    pub next: *mut BlockDevice,
}

static mut HEAD: *mut BlockDevice = ptr::null_mut();
static mut COUNT: u64 = 0;

extern "C" {
    fn ramdisk_init();
    fn ahci_init();
}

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

#[no_mangle]
pub unsafe extern "C" fn blockdev_register(dev: *mut BlockDevice) -> i32 {
    if dev.is_null() || (*dev).name.is_null() || (*dev).read.is_none() { return -1; }
    let mut existing = HEAD;
    while !existing.is_null() {
        if cstr_eq((*existing).name, (*dev).name) { return -1; }
        existing = (*existing).next;
    }
    (*dev).next = HEAD;
    HEAD = dev;
    COUNT += 1;
    0
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_get(name: *const c_char) -> *mut BlockDevice {
    if name.is_null() { return ptr::null_mut(); }
    let mut dev = HEAD;
    while !dev.is_null() {
        if cstr_eq((*dev).name, name) { return dev; }
        dev = (*dev).next;
    }
    ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_get_by_index(mut index: i32) -> *mut BlockDevice {
    if index < 0 { return ptr::null_mut(); }
    let mut dev = HEAD;
    while !dev.is_null() && index > 0 {
        dev = (*dev).next;
        index -= 1;
    }
    dev
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_get_count() -> u64 { COUNT }

#[no_mangle]
pub unsafe extern "C" fn blockdev_read_sectors(dev: *mut BlockDevice, lba: u64, count: u32, buffer: *mut core::ffi::c_void) -> i32 {
    if dev.is_null() || (*dev).read.is_none() || buffer.is_null() { return -1; }
    if count == 0 { return 0; }
    if lba >= (*dev).sector_count || (*dev).sector_count - lba < count as u64 { return -1; }
    (*dev).read.unwrap()((*dev).dev_data, lba, count, buffer)
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_write_sectors(dev: *mut BlockDevice, lba: u64, count: u32, buffer: *const core::ffi::c_void) -> i32 {
    if dev.is_null() || (*dev).write.is_none() || buffer.is_null() { return -1; }
    if count == 0 { return 0; }
    if lba >= (*dev).sector_count || (*dev).sector_count - lba < count as u64 { return -1; }
    (*dev).write.unwrap()((*dev).dev_data, lba, count, buffer)
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_flush(dev: *mut BlockDevice) -> i32 {
    if dev.is_null() { return -1; }
    match (*dev).flush { Some(f) => f((*dev).dev_data), None => 0 }
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_sector_size(dev: *mut BlockDevice) -> u32 {
    if dev.is_null() { return 0; }
    (*dev).sector_size
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_sector_count(dev: *mut BlockDevice) -> u64 {
    if dev.is_null() { return 0; }
    (*dev).sector_count
}

#[no_mangle]
pub unsafe extern "C" fn blockdev_init() {
    ramdisk_init();
    ahci_init();
}
