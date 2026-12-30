//! Physical memory manager.
//!
//! Rust port of `src/kernel/pmm.c`.  A single bitmap tracks one bit per
//! physical page; the bitmap itself is placed in the first usable region
//! that can hold it without overlapping the kernel image.

use core::ffi::c_char;
use core::ptr;

use crate::kpanic::kernel_panic;

const PAGE_SIZE: u64 = 4096;
const MEMMAP_USABLE: u64 = 0;
const CLONK_BOOT_INFO_MAGIC: u32 = 0x434C_4E4B;
const CLONK_BOOT_INFO_PHYS: u64 = 0x6000;

#[repr(C)]
struct ClonkBootInfo {
    magic: u32,
    boot_mode: u32,
    clonkfs_addr: u64,
    clonkfs_size: u64,
}

#[repr(C)]
struct MemmapEntry {
    base: u64,
    length: u64,
    kind: u64,
}

#[repr(C)]
struct MemmapResponse {
    revision: u64,
    entry_count: u64,
    entries: *mut *mut MemmapEntry,
}

#[repr(C)]
struct MemmapRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut MemmapResponse,
}

#[repr(C)]
struct HhdmResponse {
    revision: u64,
    offset: u64,
}

#[repr(C)]
struct HhdmRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut HhdmResponse,
}

#[repr(C)]
struct ExecutableAddressResponse {
    revision: u64,
    physical_base: u64,
    virtual_base: u64,
}

#[repr(C)]
struct ExecutableAddressRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut ExecutableAddressResponse,
}

extern "C" {
    static limine_memmap_request: MemmapRequest;
    static limine_hhdm_request: HhdmRequest;
    static limine_executable_address_request: ExecutableAddressRequest;
    static __kernel_start: u8;
    static __kernel_end: u8;
}

static mut PMM_BITMAP: *mut u8 = ptr::null_mut();
static mut PMM_BITMAP_PAGES: u64 = 0;
static mut PMM_BITMAP_BYTES: u64 = 0;
static mut PMM_TOTAL_PAGES: u64 = 0;
static mut PMM_FREE_PAGES: u64 = 0;
static mut PMM_USED_PAGES: u64 = 0;
static mut PMM_TOTAL_MEMORY: u64 = 0;
static mut PMM_USABLE_MEMORY: u64 = 0;
static mut PMM_RESERVED_MEMORY: u64 = 0;
static mut PMM_INITIALIZED: bool = false;

// Fallback memory map used when no bootloader response is present.
static mut DEF_ENTRY: MemmapEntry = MemmapEntry { base: 0, length: 0, kind: 0 };
static mut DEF_PTRS: [*mut MemmapEntry; 2] = [ptr::null_mut(); 2];

#[inline]
fn align_up(value: u64, alignment: u64) -> u64 {
    (value + alignment - 1) & !(alignment - 1)
}

#[inline]
fn align_down(value: u64, alignment: u64) -> u64 {
    value & !(alignment - 1)
}

unsafe fn hhdm_response() -> *mut HhdmResponse {
    let req = ptr::addr_of!(limine_hhdm_request);
    ptr::read_volatile(ptr::addr_of!((*req).response))
}

unsafe fn executable_response() -> *mut ExecutableAddressResponse {
    let req = ptr::addr_of!(limine_executable_address_request);
    ptr::read_volatile(ptr::addr_of!((*req).response))
}

unsafe fn memmap_response() -> *mut MemmapResponse {
    let req = ptr::addr_of!(limine_memmap_request);
    ptr::read_volatile(ptr::addr_of!((*req).response))
}

unsafe fn virt_to_phys(virtual_address: u64) -> u64 {
    let hhdm = hhdm_response();
    if !hhdm.is_null() {
        return virtual_address - (*hhdm).offset;
    }
    if virtual_address >= 0xFFFF_FFFF_8000_0000 {
        return (virtual_address - 0xFFFF_FFFF_8000_0000) + 0x20_0000;
    }
    if virtual_address >= 0xFFFF_8000_0000_0000 {
        return virtual_address - 0xFFFF_8000_0000_0000;
    }
    virtual_address
}

unsafe fn pmm_get_kernel_phys_base() -> u64 {
    let exec = executable_response();
    if !exec.is_null() {
        return (*exec).physical_base;
    }
    virt_to_phys(ptr::addr_of!(__kernel_start) as u64)
}

/// Return the default (no-bootloader) usable region and its pointer array.
unsafe fn default_entries() -> (*mut *mut MemmapEntry, u64) {
    if ptr::read_volatile(ptr::addr_of!(DEF_PTRS[0])).is_null() {
        DEF_ENTRY = MemmapEntry {
            base: 0x10_0000,
            length: 0x1FF0_0000,
            kind: MEMMAP_USABLE,
        };
        DEF_PTRS[0] = ptr::addr_of_mut!(DEF_ENTRY);
        DEF_PTRS[1] = ptr::null_mut();
    }
    (ptr::addr_of_mut!(DEF_PTRS) as *mut *mut MemmapEntry, 1)
}

unsafe fn pmm_set_bit(page_index: u64, used: bool) {
    let bitmap = PMM_BITMAP;
    if bitmap.is_null() || page_index >= PMM_TOTAL_PAGES {
        return;
    }
    let byte_index = (page_index / 8) as usize;
    let bit_index = (page_index % 8) as u8;
    let mask = 1u8 << bit_index;
    if used {
        *bitmap.add(byte_index) |= mask;
    } else {
        *bitmap.add(byte_index) &= !mask;
    }
}

unsafe fn pmm_get_bit(page_index: u64) -> bool {
    let bitmap = PMM_BITMAP;
    if bitmap.is_null() || page_index >= PMM_TOTAL_PAGES {
        return true;
    }
    let byte_index = (page_index / 8) as usize;
    let bit_index = (page_index % 8) as u8;
    (*bitmap.add(byte_index) & (1u8 << bit_index)) != 0
}

unsafe fn pmm_mark_range(base: u64, length: u64, used: bool) {
    if length == 0 {
        return;
    }
    let start = align_up(base, PAGE_SIZE);
    let end = align_down(base + length, PAGE_SIZE);
    if end <= start {
        return;
    }
    let mut addr = start;
    while addr < end {
        let page_index = addr / PAGE_SIZE;
        if page_index < PMM_TOTAL_PAGES {
            pmm_set_bit(page_index, used);
        }
        addr += PAGE_SIZE;
    }
}

unsafe fn pmm_mark_region_free(base: u64, length: u64) {
    pmm_mark_range(base, length, false);
}

unsafe fn pmm_mark_region_used(base: u64, length: u64) {
    pmm_mark_range(base, length, true);
}

unsafe fn pmm_find_bitmap_location(kernel_start_phys: u64, kernel_end_phys: u64) -> u64 {
    let response = memmap_response();
    let (entries, entry_count) = if !response.is_null() {
        ((*response).entries, (*response).entry_count)
    } else {
        default_entries()
    };

    let mut i = 0u64;
    while i < entry_count {
        let entry = *entries.add(i as usize);
        i += 1;
        if entry.is_null() {
            continue;
        }
        if (*entry).kind != MEMMAP_USABLE {
            continue;
        }

        let region_start = align_up((*entry).base, PAGE_SIZE);
        let region_end = align_down((*entry).base + (*entry).length, PAGE_SIZE);
        if region_end <= region_start {
            continue;
        }

        let required = PMM_BITMAP_PAGES * PAGE_SIZE;
        let mut candidate = region_start;
        if candidate < kernel_end_phys {
            if candidate < kernel_start_phys && required <= kernel_start_phys - candidate {
                if required <= region_end - candidate {
                    return candidate;
                }
            }
            candidate = align_up(kernel_end_phys, PAGE_SIZE);
        }
        if candidate <= region_end && required <= region_end - candidate {
            return candidate;
        }
    }

    kernel_panic(b"PMM could not find usable bitmap region\0".as_ptr() as *const c_char);
    0
}

#[no_mangle]
pub unsafe extern "C" fn pmm_init() {
    if PMM_INITIALIZED {
        return;
    }

    let kernel_start_phys = pmm_get_kernel_phys_base();
    let kernel_size = ptr::addr_of!(__kernel_end) as u64 - ptr::addr_of!(__kernel_start) as u64;
    let kernel_end_phys = kernel_start_phys + kernel_size;
    let mut kernel_length = kernel_end_phys - kernel_start_phys;
    if kernel_length == 0 {
        kernel_length = PAGE_SIZE;
    }

    let response = memmap_response();
    let (entries, entry_count) = if !response.is_null() {
        ((*response).entries, (*response).entry_count)
    } else {
        default_entries()
    };

    let mut total_physical = 0u64;
    let mut usable_memory = 0u64;
    let mut i = 0u64;
    while i < entry_count {
        let entry = *entries.add(i as usize);
        i += 1;
        if entry.is_null() {
            continue;
        }
        total_physical += (*entry).length;
        if (*entry).kind == MEMMAP_USABLE {
            usable_memory += (*entry).length;
        }
    }

    PMM_TOTAL_MEMORY = total_physical;
    PMM_USABLE_MEMORY = usable_memory;
    PMM_RESERVED_MEMORY = total_physical - usable_memory;

    PMM_TOTAL_PAGES = PMM_USABLE_MEMORY / PAGE_SIZE;
    if PMM_TOTAL_PAGES == 0 {
        kernel_panic(b"PMM found no usable pages\0".as_ptr() as *const c_char);
    }

    PMM_BITMAP_BYTES = (PMM_TOTAL_PAGES + 7) / 8;
    PMM_BITMAP_PAGES = align_up(PMM_BITMAP_BYTES, PAGE_SIZE) / PAGE_SIZE;

    let bitmap_base = pmm_find_bitmap_location(kernel_start_phys, kernel_end_phys);
    let bitmap_size_bytes = PMM_BITMAP_PAGES * PAGE_SIZE;
    let hhdm_off = {
        let hhdm = hhdm_response();
        if !hhdm.is_null() {
            (*hhdm).offset
        } else {
            0xFFFF_8000_0000_0000
        }
    };
    PMM_BITMAP = (bitmap_base + hhdm_off) as *mut u8;

    PMM_FREE_PAGES = 0;
    PMM_USED_PAGES = 0;

    let mut page_index = 0u64;
    while page_index < PMM_TOTAL_PAGES {
        pmm_set_bit(page_index, true);
        page_index += 1;
    }

    let mut i = 0u64;
    while i < entry_count {
        let entry = *entries.add(i as usize);
        i += 1;
        if entry.is_null() {
            continue;
        }
        if (*entry).kind == MEMMAP_USABLE {
            pmm_mark_region_free((*entry).base, (*entry).length);
        }
    }

    pmm_mark_region_used(0, PAGE_SIZE);
    pmm_mark_region_used(kernel_start_phys, kernel_length);
    pmm_mark_region_used(bitmap_base, bitmap_size_bytes);
    // Reserve the boot stack gap and the ClonkFS RAM disk reported by stage2.
    let mut reserved_end = kernel_start_phys + kernel_length;
    let boot_info = (0xFFFF_8000_0000_0000u64 + CLONK_BOOT_INFO_PHYS) as *const ClonkBootInfo;
    if (*boot_info).magic == CLONK_BOOT_INFO_MAGIC && (*boot_info).clonkfs_size > 0 {
        let clonkfs_end = (*boot_info).clonkfs_addr + (*boot_info).clonkfs_size;
        if clonkfs_end > reserved_end {
            reserved_end = clonkfs_end;
        }
    }
    if reserved_end > kernel_start_phys {
        pmm_mark_region_used(kernel_start_phys, reserved_end - kernel_start_phys);
    }

    let mut index = 0u64;
    while index < PMM_TOTAL_PAGES {
        if pmm_get_bit(index) {
            PMM_USED_PAGES += 1;
        } else {
            PMM_FREE_PAGES += 1;
        }
        index += 1;
    }

    PMM_INITIALIZED = true;
}

#[no_mangle]
pub unsafe extern "C" fn pmm_alloc_page() -> u64 {
    if !PMM_INITIALIZED {
        kernel_panic(b"PMM used before initialization\0".as_ptr() as *const c_char);
    }

    let mut page_index = 1u64;
    while page_index < PMM_TOTAL_PAGES {
        if !pmm_get_bit(page_index) {
            pmm_set_bit(page_index, true);
            PMM_FREE_PAGES -= 1;
            PMM_USED_PAGES += 1;
            return page_index * PAGE_SIZE;
        }
        page_index += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn pmm_free_page(physical_address: u64) {
    if physical_address == 0 {
        return;
    }
    if !PMM_INITIALIZED {
        kernel_panic(b"PMM free before initialization\0".as_ptr() as *const c_char);
    }
    if physical_address < PAGE_SIZE {
        return;
    }

    let page_index = physical_address / PAGE_SIZE;
    if page_index >= PMM_TOTAL_PAGES {
        return;
    }
    if !pmm_get_bit(page_index) {
        return;
    }

    pmm_set_bit(page_index, false);
    PMM_USED_PAGES -= 1;
    PMM_FREE_PAGES += 1;
}

#[no_mangle]
pub unsafe extern "C" fn pmm_get_total_memory() -> u64 {
    PMM_TOTAL_MEMORY
}

#[no_mangle]
pub unsafe extern "C" fn pmm_get_usable_memory() -> u64 {
    PMM_USABLE_MEMORY
}

#[no_mangle]
pub unsafe extern "C" fn pmm_get_reserved_memory() -> u64 {
    PMM_RESERVED_MEMORY
}

#[no_mangle]
pub unsafe extern "C" fn pmm_get_total_pages() -> u64 {
    PMM_TOTAL_PAGES
}

#[no_mangle]
pub unsafe extern "C" fn pmm_get_free_pages() -> u64 {
    PMM_FREE_PAGES
}

#[no_mangle]
pub unsafe extern "C" fn pmm_get_used_pages() -> u64 {
    PMM_USED_PAGES
}

#[no_mangle]
pub unsafe extern "C" fn pmm_is_initialized() -> bool {
    PMM_INITIALIZED
}

#[no_mangle]
pub unsafe extern "C" fn pmm_self_test() {
    if !PMM_INITIALIZED {
        kernel_panic(b"PMM self-test failed: PMM not initialized\0".as_ptr() as *const c_char);
    }

    let first = pmm_alloc_page();
    if first == 0 || (first % PAGE_SIZE) != 0 {
        kernel_panic(b"PMM self-test failed: bad page allocation\0".as_ptr() as *const c_char);
    }

    let second = pmm_alloc_page();
    if second == 0 || second == first {
        kernel_panic(b"PMM self-test failed: duplicate page allocation\0".as_ptr() as *const c_char);
    }

    let free_before = pmm_get_free_pages();
    pmm_free_page(first);
    if pmm_get_free_pages() != free_before + 1 {
        kernel_panic(b"PMM self-test failed: free count mismatch\0".as_ptr() as *const c_char);
    }

    let reallocated = pmm_alloc_page();
    if reallocated != first {
        kernel_panic(b"PMM self-test failed: reallocation mismatch\0".as_ptr() as *const c_char);
    }

    pmm_free_page(first);
    pmm_free_page(second);
}
