//! Virtual memory manager.
//!
//! Rust port of `src/kernel/vmm.c`.  Walks and edits x86-64 four-level page
//! tables through the higher-half direct map.  Every helper that may allocate
//! a page table rolls back partial work so a failed map does not leak pages.

use core::ffi::c_char;
use core::ptr;

use crate::gdt::arch_enable_nx;
use crate::kpanic::kernel_panic;
use crate::pmm::{pmm_alloc_page, pmm_free_page};

pub const PAGE_SIZE: u64 = 4096;
pub const PAGE_TABLE_ENTRIES: u64 = 512;

pub const PAGE_PRESENT: u64 = 0x001;
pub const PAGE_WRITABLE: u64 = 0x002;
pub const PAGE_USER: u64 = 0x004;
pub const PAGE_LARGE: u64 = 0x080;
pub const PAGE_NX: u64 = 0x8000_0000_0000_0000;
pub const PAGE_ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;
pub const PAGE_CACHE_DISABLE: u64 = 0x008;
pub const PAGE_WRITE_THROUGH: u64 = 0x010;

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

extern "C" {
    static limine_hhdm_request: HhdmRequest;

    static __kernel_start: u8;
    static __kernel_text_start: u8;
    static __kernel_text_end: u8;
}

static mut VMM_HHDM_OFFSET: u64 = 0xFFFF_8000_0000_0000;
static mut VMM_ACTIVE_PML4: u64 = 0;
static mut VMM_MAPPED_PAGES: u64 = 0;
static mut VMM_PAGE_TABLE_COUNT: u64 = 0;
static mut VMM_INITIALIZED: bool = false;

#[inline]
unsafe fn serial_putc(c: u8) {
    core::arch::asm!("out dx, al", in("dx") 0x3F8u16, in("al") c,
                     options(nomem, nostack, preserves_flags));
}

unsafe fn serial_write(s: *const c_char) {
    let mut p = s as *const u8;
    while ptr::read_volatile(p) != 0 {
        serial_putc(ptr::read_volatile(p));
        p = p.add(1);
    }
}

unsafe fn serial_hex64(v: u64) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    serial_write(b"0x\0".as_ptr() as *const c_char);
    for i in (0..16).rev() {
        serial_putc(DIGITS[((v >> (i * 4)) & 0xF) as usize]);
    }
    serial_putc(b'\n');
}

#[inline]
fn phys_to_virt(physical_address: u64) -> u64 {
    // SAFETY: VMM_HHDM_OFFSET is set once during vm_init.
    unsafe { physical_address + ptr::read_volatile(ptr::addr_of!(VMM_HHDM_OFFSET)) }
}

#[inline]
unsafe fn zero_memory(address: *mut u8, length: usize) {
    let mut i = 0usize;
    while i < length {
        ptr::write_volatile(address.add(i), 0);
        i += 1;
    }
}

#[inline]
fn is_canonical(address: u64) -> bool {
    let upper = address & 0xFFFF_0000_0000_0000;
    let sign = address & 0x0000_8000_0000_0000;
    if upper == 0 {
        sign == 0
    } else if upper == 0xFFFF_0000_0000_0000 {
        sign != 0
    } else {
        false
    }
}

#[inline]
fn is_page_aligned(address: u64) -> bool {
    (address & (PAGE_SIZE - 1)) == 0
}

#[inline]
fn table_ptr(physical_address: u64) -> *mut u64 {
    phys_to_virt(physical_address) as *mut u64
}

unsafe fn get_or_create_table(parent_table: *mut u64, index: u64,
                              created_physical: *mut u64) -> *mut u64 {
    *created_physical = 0;
    let entry = *parent_table.add(index as usize);

    if (entry & PAGE_PRESENT) != 0 {
        if (entry & PAGE_LARGE) != 0 {
            return ptr::null_mut();
        }
        return table_ptr(entry & PAGE_ADDRESS_MASK);
    }

    let physical_address = pmm_alloc_page();
    if physical_address == 0 {
        return ptr::null_mut();
    }

    let table = table_ptr(physical_address);
    zero_memory(table as *mut u8, PAGE_SIZE as usize);
    *parent_table.add(index as usize) = physical_address | PAGE_PRESENT | PAGE_WRITABLE;
    VMM_PAGE_TABLE_COUNT += 1;
    *created_physical = physical_address;
    table
}

unsafe fn get_or_split_pd_table(pd: *mut u64, index: u64,
                                created_physical: *mut u64) -> *mut u64 {
    *created_physical = 0;
    let entry = *pd.add(index as usize);

    if (entry & PAGE_PRESENT) != 0 {
        if (entry & PAGE_LARGE) == 0 {
            return table_ptr(entry & PAGE_ADDRESS_MASK);
        }
        // Split a 2MB large page into 4KB PT entries.
        let physical_address = pmm_alloc_page();
        if physical_address == 0 {
            return ptr::null_mut();
        }
        let pt = table_ptr(physical_address);
        let base = entry & PAGE_ADDRESS_MASK;
        let flags = (entry & 0xFFF) & !PAGE_LARGE;
        let mut i = 0u64;
        while i < PAGE_TABLE_ENTRIES {
            *pt.add(i as usize) = (base + i * PAGE_SIZE) | flags;
            i += 1;
        }
        let mut new_entry = physical_address | PAGE_PRESENT | PAGE_WRITABLE
            | (flags & PAGE_USER);
        if (flags & PAGE_WRITABLE) != 0 {
            new_entry |= PAGE_WRITABLE;
        }
        *pd.add(index as usize) = new_entry;
        VMM_PAGE_TABLE_COUNT += 1;
        *created_physical = physical_address;
        return pt;
    }

    let physical_address = pmm_alloc_page();
    if physical_address == 0 {
        return ptr::null_mut();
    }
    let table = table_ptr(physical_address);
    zero_memory(table as *mut u8, PAGE_SIZE as usize);
    *pd.add(index as usize) = physical_address | PAGE_PRESENT | PAGE_WRITABLE;
    VMM_PAGE_TABLE_COUNT += 1;
    *created_physical = physical_address;
    table
}

unsafe fn rollback_tables(entries: *const *mut u64, physical_pages: *const u64,
                          mut count: usize) {
    while count > 0 {
        count -= 1;
        **entries.add(count) = 0;
        pmm_free_page(*physical_pages.add(count));
        VMM_PAGE_TABLE_COUNT -= 1;
    }
}

unsafe fn recount() {
    VMM_MAPPED_PAGES = 0;
    VMM_PAGE_TABLE_COUNT = 0;

    if VMM_ACTIVE_PML4 == 0 {
        return;
    }

    let pml4 = table_ptr(VMM_ACTIVE_PML4);
    VMM_PAGE_TABLE_COUNT += 1;

    let mut i = 0u64;
    while i < PAGE_TABLE_ENTRIES {
        let pml4_entry = *pml4.add(i as usize);
        i += 1;
        if (pml4_entry & PAGE_PRESENT) == 0 {
            continue;
        }

        let pdpt = table_ptr(pml4_entry & PAGE_ADDRESS_MASK);
        VMM_PAGE_TABLE_COUNT += 1;

        let mut j = 0u64;
        while j < PAGE_TABLE_ENTRIES {
            let pdpt_entry = *pdpt.add(j as usize);
            j += 1;
            if (pdpt_entry & PAGE_PRESENT) == 0 {
                continue;
            }
            if (pdpt_entry & PAGE_LARGE) != 0 {
                VMM_MAPPED_PAGES += 512 * 512;
                continue;
            }

            let pd = table_ptr(pdpt_entry & PAGE_ADDRESS_MASK);
            VMM_PAGE_TABLE_COUNT += 1;

            let mut k = 0u64;
            while k < PAGE_TABLE_ENTRIES {
                let pd_entry = *pd.add(k as usize);
                k += 1;
                if (pd_entry & PAGE_PRESENT) == 0 {
                    continue;
                }
                if (pd_entry & PAGE_LARGE) != 0 {
                    VMM_MAPPED_PAGES += 512;
                    continue;
                }

                let pt = table_ptr(pd_entry & PAGE_ADDRESS_MASK);
                VMM_PAGE_TABLE_COUNT += 1;

                let mut l = 0u64;
                while l < PAGE_TABLE_ENTRIES {
                    if (*pt.add(l as usize) & PAGE_PRESENT) != 0 {
                        VMM_MAPPED_PAGES += 1;
                    }
                    l += 1;
                }
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn vm_create_address_space() -> u64 {
    let pml4_physical = pmm_alloc_page();
    if pml4_physical == 0 {
        return 0;
    }

    let pml4 = table_ptr(pml4_physical);
    zero_memory(pml4 as *mut u8, PAGE_SIZE as usize);
    if VMM_ACTIVE_PML4 != 0 {
        let kernel_pml4 = table_ptr(VMM_ACTIVE_PML4);
        let mut i = 256u64;
        while i < PAGE_TABLE_ENTRIES {
            *pml4.add(i as usize) = *kernel_pml4.add(i as usize) & !PAGE_USER;
            i += 1;
        }
    }
    pml4_physical
}

#[no_mangle]
pub unsafe extern "C" fn vm_switch_address_space(pml4_physical_address: u64) {
    if pml4_physical_address == 0 || !is_page_aligned(pml4_physical_address) {
        kernel_panic(b"INVALID_PAGE_TABLE\0".as_ptr() as *const c_char);
    }

    VMM_ACTIVE_PML4 = pml4_physical_address;

    core::arch::asm!("mov cr3, {}", in(reg) pml4_physical_address, options(nostack));
    core::arch::asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack));
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_active_pml4() -> u64 {
    VMM_ACTIVE_PML4
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_cr3() -> u64 {
    let cr3: u64;
    core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
    cr3
}

#[no_mangle]
pub unsafe extern "C" fn vm_is_initialized() -> bool {
    VMM_INITIALIZED
}

unsafe fn make_kernel_text_executable(pml4_physical_address: u64) {
    let start = (ptr::addr_of!(__kernel_text_start) as u64) & !0xFFF;
    let end = ((ptr::addr_of!(__kernel_text_end) as u64) + 0xFFF) & !0xFFF;
    let mut address = start;
    while address < end {
        let pml4 = table_ptr(pml4_physical_address);
        let pml4_entry = pml4.add(((address >> 39) & 0x1FF) as usize);
        if (*pml4_entry & PAGE_PRESENT) == 0 {
            kernel_panic(b"KERNEL_TEXT_UNMAPPED\0".as_ptr() as *const c_char);
        }
        *pml4_entry &= !PAGE_NX;
        let pdpt = table_ptr(*pml4_entry & PAGE_ADDRESS_MASK);
        let pdpt_entry = pdpt.add(((address >> 30) & 0x1FF) as usize);
        if (*pdpt_entry & PAGE_PRESENT) == 0 {
            kernel_panic(b"KERNEL_TEXT_UNMAPPED\0".as_ptr() as *const c_char);
        }
        *pdpt_entry &= !PAGE_NX;
        if (*pdpt_entry & PAGE_LARGE) != 0 {
            address += PAGE_SIZE;
            continue;
        }
        let pd = table_ptr(*pdpt_entry & PAGE_ADDRESS_MASK);
        let pd_entry = pd.add(((address >> 21) & 0x1FF) as usize);
        if (*pd_entry & PAGE_PRESENT) == 0 {
            kernel_panic(b"KERNEL_TEXT_UNMAPPED\0".as_ptr() as *const c_char);
        }
        *pd_entry &= !PAGE_NX;
        if (*pd_entry & PAGE_LARGE) != 0 {
            address += PAGE_SIZE;
            continue;
        }
        let pt = table_ptr(*pd_entry & PAGE_ADDRESS_MASK);
        let pt_entry = pt.add(((address >> 12) & 0x1FF) as usize);
        if (*pt_entry & PAGE_PRESENT) == 0 {
            kernel_panic(b"KERNEL_TEXT_UNMAPPED\0".as_ptr() as *const c_char);
        }
        *pt_entry &= !PAGE_NX;
        address += PAGE_SIZE;
    }
}

#[no_mangle]
pub unsafe extern "C" fn vm_map_page(virtual_address: u64, physical_address: u64,
                                     flags: u64) -> bool {
    vm_map_page_in(VMM_ACTIVE_PML4, virtual_address, physical_address, flags)
}

#[no_mangle]
pub unsafe extern "C" fn vm_map_page_in(pml4_physical_address: u64, virtual_address: u64,
                                        physical_address: u64, flags: u64) -> bool {
    if pml4_physical_address == 0 {
        return false;
    }
    if !is_page_aligned(virtual_address) || !is_page_aligned(physical_address) {
        return false;
    }
    if !is_canonical(virtual_address) {
        return false;
    }
    let user = (flags & PAGE_USER) != 0;
    if user && (virtual_address >= 0x0000_8000_0000_0000
        || ((virtual_address >> 39) & 0x1FF) >= 256)
    {
        return false;
    }

    let pml4 = table_ptr(pml4_physical_address);
    let pml4_index = (virtual_address >> 39) & 0x1FF;
    let pdpt_index = (virtual_address >> 30) & 0x1FF;
    let pd_index = (virtual_address >> 21) & 0x1FF;
    let pt_index = (virtual_address >> 12) & 0x1FF;

    let mut created_entries: [*mut u64; 3] = [ptr::null_mut(); 3];
    let mut created_pages: [u64; 3] = [0; 3];
    let mut created_count = 0usize;
    let mut created_page = 0u64;

    let pdpt = get_or_create_table(pml4, pml4_index, &mut created_page);
    if pdpt.is_null() {
        return false;
    }
    if created_page != 0 {
        created_entries[created_count] = pml4.add(pml4_index as usize);
        created_pages[created_count] = created_page;
        created_count += 1;
    }

    let pd = get_or_create_table(pdpt, pdpt_index, &mut created_page);
    if pd.is_null() {
        rollback_tables(created_entries.as_ptr(), created_pages.as_ptr(), created_count);
        return false;
    }
    if created_page != 0 {
        created_entries[created_count] = pdpt.add(pdpt_index as usize);
        created_pages[created_count] = created_page;
        created_count += 1;
    }

    let mut split_large = false;
    let pt = get_or_split_pd_table(pd, pd_index, &mut created_page);
    if pt.is_null() {
        rollback_tables(created_entries.as_ptr(), created_pages.as_ptr(), created_count);
        return false;
    }
    if created_page != 0 {
        // Detect split: a freshly split PT has all 512 entries present.
        split_large = (*pt & PAGE_PRESENT) != 0;
        created_entries[created_count] = pd.add(pd_index as usize);
        created_pages[created_count] = created_page;
        created_count += 1;
    }

    if (*pt.add(pt_index as usize) & PAGE_PRESENT) != 0 {
        if !split_large {
            rollback_tables(created_entries.as_ptr(), created_pages.as_ptr(), created_count);
            return false;
        }
        // Replacing a page inside a just-split 2MB mapping.
    }

    if user {
        *pml4.add(pml4_index as usize) |= PAGE_USER | PAGE_WRITABLE;
        *pdpt.add(pdpt_index as usize) |= PAGE_USER | PAGE_WRITABLE;
        *pd.add(pd_index as usize) |= PAGE_USER | PAGE_WRITABLE;
    }
    *pt.add(pt_index as usize) = (physical_address & PAGE_ADDRESS_MASK) | flags | PAGE_PRESENT;
    if !split_large {
        VMM_MAPPED_PAGES += 1;
    }
    if pml4_physical_address == VMM_ACTIVE_PML4 {
        core::arch::asm!("invlpg [{}]", in(reg) virtual_address, options(nostack));
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn vm_unmap_page(virtual_address: u64) -> bool {
    if VMM_ACTIVE_PML4 == 0 {
        return false;
    }
    if !is_page_aligned(virtual_address) || !is_canonical(virtual_address) {
        return false;
    }

    let pml4 = table_ptr(VMM_ACTIVE_PML4);
    let pml4_index = (virtual_address >> 39) & 0x1FF;
    let pdpt_index = (virtual_address >> 30) & 0x1FF;
    let pd_index = (virtual_address >> 21) & 0x1FF;
    let pt_index = (virtual_address >> 12) & 0x1FF;

    if (*pml4.add(pml4_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }

    let pdpt = table_ptr(*pml4.add(pml4_index as usize) & PAGE_ADDRESS_MASK);
    if (*pdpt.add(pdpt_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }
    if (*pdpt.add(pdpt_index as usize) & PAGE_LARGE) != 0 {
        return false;
    }

    let pd = table_ptr(*pdpt.add(pdpt_index as usize) & PAGE_ADDRESS_MASK);
    if (*pd.add(pd_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }
    if (*pd.add(pd_index as usize) & PAGE_LARGE) != 0 {
        return false;
    }

    let pt = table_ptr(*pd.add(pd_index as usize) & PAGE_ADDRESS_MASK);
    if (*pt.add(pt_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }

    *pt.add(pt_index as usize) = 0;
    core::arch::asm!("invlpg [{}]", in(reg) virtual_address, options(nostack));
    VMM_MAPPED_PAGES -= 1;
    true
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_physical(virtual_address: u64,
                                         physical_address: *mut u64) -> bool {
    vm_get_physical_in(VMM_ACTIVE_PML4, virtual_address, physical_address)
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_physical_in(pml4_physical_address: u64, virtual_address: u64,
                                            physical_address: *mut u64) -> bool {
    if physical_address.is_null() || pml4_physical_address == 0 {
        return false;
    }
    if !is_canonical(virtual_address) {
        return false;
    }

    let pml4 = table_ptr(pml4_physical_address);
    let pml4_index = (virtual_address >> 39) & 0x1FF;
    let pdpt_index = (virtual_address >> 30) & 0x1FF;
    let pd_index = (virtual_address >> 21) & 0x1FF;
    let pt_index = (virtual_address >> 12) & 0x1FF;

    if (*pml4.add(pml4_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }

    let pdpt = table_ptr(*pml4.add(pml4_index as usize) & PAGE_ADDRESS_MASK);
    if (*pdpt.add(pdpt_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }
    if (*pdpt.add(pdpt_index as usize) & PAGE_LARGE) != 0 {
        *physical_address = (*pdpt.add(pdpt_index as usize) & 0x000F_FFFF_C000_0000)
            | (virtual_address & 0x3FFF_FFFF);
        return true;
    }

    let pd = table_ptr(*pdpt.add(pdpt_index as usize) & PAGE_ADDRESS_MASK);
    if (*pd.add(pd_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }
    if (*pd.add(pd_index as usize) & PAGE_LARGE) != 0 {
        *physical_address = (*pd.add(pd_index as usize) & 0x000F_FFFF_FFE0_0000)
            | (virtual_address & 0x1F_FFFF);
        return true;
    }

    let pt = table_ptr(*pd.add(pd_index as usize) & PAGE_ADDRESS_MASK);
    if (*pt.add(pt_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }

    *physical_address = (*pt.add(pt_index as usize) & PAGE_ADDRESS_MASK)
        | (virtual_address & 0xFFF);
    true
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_page_flags_in(pml4_physical_address: u64,
                                              virtual_address: u64,
                                              flags: *mut u64) -> bool {
    if flags.is_null() || pml4_physical_address == 0 || !is_canonical(virtual_address) {
        return false;
    }

    let pml4 = table_ptr(pml4_physical_address);
    let mut entry = *pml4.add(((virtual_address >> 39) & 0x1FF) as usize);
    if (entry & PAGE_PRESENT) == 0 {
        return false;
    }
    let pdpt = table_ptr(entry & PAGE_ADDRESS_MASK);

    entry = *pdpt.add(((virtual_address >> 30) & 0x1FF) as usize);
    if (entry & PAGE_PRESENT) == 0 || (entry & PAGE_LARGE) != 0 {
        return false;
    }
    let pd = table_ptr(entry & PAGE_ADDRESS_MASK);

    entry = *pd.add(((virtual_address >> 21) & 0x1FF) as usize);
    if (entry & PAGE_PRESENT) == 0 || (entry & PAGE_LARGE) != 0 {
        return false;
    }
    let pt = table_ptr(entry & PAGE_ADDRESS_MASK);

    entry = *pt.add(((virtual_address >> 12) & 0x1FF) as usize);
    if (entry & PAGE_PRESENT) == 0 {
        return false;
    }
    *flags = entry & (0xFFF | PAGE_NX);
    true
}

unsafe fn user_page_accessible(pml4_physical_address: u64, address: u64,
                               require_write: bool) -> bool {
    let mut required = PAGE_PRESENT | PAGE_USER;
    if require_write {
        required |= PAGE_WRITABLE;
    }
    let pml4 = table_ptr(pml4_physical_address);
    let pml4_entry = *pml4.add(((address >> 39) & 0x1FF) as usize);
    if (pml4_entry & required) != required {
        return false;
    }
    let pdpt = table_ptr(pml4_entry & PAGE_ADDRESS_MASK);
    let pdpt_entry = *pdpt.add(((address >> 30) & 0x1FF) as usize);
    if (pdpt_entry & required) != required || (pdpt_entry & PAGE_LARGE) != 0 {
        return false;
    }
    let pd = table_ptr(pdpt_entry & PAGE_ADDRESS_MASK);
    let pd_entry = *pd.add(((address >> 21) & 0x1FF) as usize);
    if (pd_entry & required) != required || (pd_entry & PAGE_LARGE) != 0 {
        return false;
    }
    let pt = table_ptr(pd_entry & PAGE_ADDRESS_MASK);
    let pt_entry = *pt.add(((address >> 12) & 0x1FF) as usize);
    (pt_entry & required) == required
}

unsafe fn user_range_access_valid(pml4_physical_address: u64, address: u64, length: u64,
                                  require_write: bool) -> bool {
    const USER_LIMIT: u64 = 0x0000_8000_0000_0000;
    if pml4_physical_address == 0 || address >= USER_LIMIT || length > USER_LIMIT - address {
        return false;
    }
    if length == 0 {
        return true;
    }
    let last = address + length - 1;
    let mut page = address & !0xFFF;
    while page <= (last & !0xFFF) {
        if !user_page_accessible(pml4_physical_address, page, require_write) {
            return false;
        }
        if page > u64::MAX - PAGE_SIZE {
            return false;
        }
        page += PAGE_SIZE;
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn vm_user_range_valid(pml4_physical_address: u64, address: u64,
                                             length: u64) -> bool {
    user_range_access_valid(pml4_physical_address, address, length, false)
}

#[no_mangle]
pub unsafe extern "C" fn vm_user_range_writable(pml4_physical_address: u64, address: u64,
                                                length: u64) -> bool {
    user_range_access_valid(pml4_physical_address, address, length, true)
}

unsafe fn destroy_lower_table(physical_address: u64, level: u32) -> bool {
    let table = table_ptr(physical_address);
    let mut i = 0u64;
    while i < PAGE_TABLE_ENTRIES {
        let entry = *table.add(i as usize);
        if (entry & PAGE_PRESENT) != 0 {
            if level > 1 {
                if (entry & PAGE_LARGE) != 0 {
                    return false;
                }
                let child = entry & PAGE_ADDRESS_MASK;
                if !destroy_lower_table(child, level - 1) {
                    return false;
                }
                pmm_free_page(child);
                VMM_PAGE_TABLE_COUNT -= 1;
            } else {
                pmm_free_page(entry & PAGE_ADDRESS_MASK);
                VMM_MAPPED_PAGES -= 1;
            }
            *table.add(i as usize) = 0;
        }
        i += 1;
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn vm_destroy_address_space(pml4_physical_address: u64) -> bool {
    if pml4_physical_address == 0 || pml4_physical_address == VMM_ACTIVE_PML4
        || !is_page_aligned(pml4_physical_address)
    {
        return false;
    }
    let pml4 = table_ptr(pml4_physical_address);
    let mut i = 0usize;
    while i < 256 {
        let entry = *pml4.add(i);
        if (entry & PAGE_PRESENT) != 0 {
            if (entry & PAGE_LARGE) != 0 {
                return false;
            }
            let pdpt = entry & PAGE_ADDRESS_MASK;
            if !destroy_lower_table(pdpt, 3) {
                return false;
            }
            pmm_free_page(pdpt);
            VMM_PAGE_TABLE_COUNT -= 1;
            *pml4.add(i) = 0;
        }
        i += 1;
    }
    pmm_free_page(pml4_physical_address);
    true
}

#[no_mangle]
pub unsafe extern "C" fn vm_is_mapped(virtual_address: u64) -> bool {
    if VMM_ACTIVE_PML4 == 0 || !is_canonical(virtual_address) {
        return false;
    }

    let pml4 = table_ptr(VMM_ACTIVE_PML4);
    let pml4_index = (virtual_address >> 39) & 0x1FF;
    let pdpt_index = (virtual_address >> 30) & 0x1FF;
    let pd_index = (virtual_address >> 21) & 0x1FF;
    let pt_index = (virtual_address >> 12) & 0x1FF;

    if (*pml4.add(pml4_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }

    let pdpt = table_ptr(*pml4.add(pml4_index as usize) & PAGE_ADDRESS_MASK);
    if (*pdpt.add(pdpt_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }
    if (*pdpt.add(pdpt_index as usize) & PAGE_LARGE) != 0 {
        return true;
    }

    let pd = table_ptr(*pdpt.add(pdpt_index as usize) & PAGE_ADDRESS_MASK);
    if (*pd.add(pd_index as usize) & PAGE_PRESENT) == 0 {
        return false;
    }
    if (*pd.add(pd_index as usize) & PAGE_LARGE) != 0 {
        return true;
    }

    let pt = table_ptr(*pd.add(pd_index as usize) & PAGE_ADDRESS_MASK);
    (*pt.add(pt_index as usize) & PAGE_PRESENT) != 0
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_mapped_pages() -> u64 {
    VMM_MAPPED_PAGES
}

#[no_mangle]
pub unsafe extern "C" fn vm_phys_to_virt(physical_address: u64) -> u64 {
    phys_to_virt(physical_address)
}

#[no_mangle]
pub unsafe extern "C" fn vm_get_page_table_count() -> u64 {
    VMM_PAGE_TABLE_COUNT
}

unsafe fn hhdm_response() -> *mut HhdmResponse {
    let req = ptr::addr_of!(limine_hhdm_request);
    ptr::read_volatile(ptr::addr_of!((*req).response))
}

#[no_mangle]
pub unsafe extern "C" fn vm_init() {
    if VMM_INITIALIZED {
        return;
    }

    serial_write(b"VMM: vm_init start\n\0".as_ptr() as *const c_char);

    let hhdm = hhdm_response();
    if !hhdm.is_null() {
        VMM_HHDM_OFFSET = (*hhdm).offset;
    } else {
        VMM_HHDM_OFFSET = 0xFFFF_8000_0000_0000;
    }
    serial_write(b"VMM: hhdm offset: \0".as_ptr() as *const c_char);
    serial_hex64(VMM_HHDM_OFFSET);

    VMM_ACTIVE_PML4 = vm_create_address_space();
    if VMM_ACTIVE_PML4 == 0 {
        kernel_panic(b"PAGE_TABLE_ALLOC_FAILED\0".as_ptr() as *const c_char);
    }
    serial_write(b"VMM: our pml4 phys: \0".as_ptr() as *const c_char);
    serial_hex64(VMM_ACTIVE_PML4);

    let boot_cr3 = vm_get_cr3();
    serial_write(b"VMM: limine cr3 phys: \0".as_ptr() as *const c_char);
    serial_hex64(boot_cr3);

    if boot_cr3 == 0 || !is_page_aligned(boot_cr3) {
        kernel_panic(b"INVALID_PAGE_TABLE\0".as_ptr() as *const c_char);
    }

    let new_pml4 = table_ptr(VMM_ACTIVE_PML4);
    let boot_pml4 = table_ptr(boot_cr3);
    let mut i = 0u64;
    while i < PAGE_TABLE_ENTRIES {
        *new_pml4.add(i as usize) = *boot_pml4.add(i as usize);
        i += 1;
    }

    recount();
    serial_write(b"VMM: mapped pages: \0".as_ptr() as *const c_char);
    serial_hex64(VMM_MAPPED_PAGES);
    serial_write(b"VMM: table count:  \0".as_ptr() as *const c_char);
    serial_hex64(VMM_PAGE_TABLE_COUNT);

    if !vm_is_mapped(ptr::addr_of!(__kernel_start) as u64) {
        kernel_panic(b"PAGE_TABLE_KERNEL_UNMAPPED\0".as_ptr() as *const c_char);
    }
    if !vm_is_mapped(VMM_HHDM_OFFSET) {
        kernel_panic(b"PAGE_TABLE_HHDM_UNMAPPED\0".as_ptr() as *const c_char);
    }

    let rsp_val: u64;
    core::arch::asm!("mov {}, rsp", out(reg) rsp_val, options(nomem, nostack));
    if !vm_is_mapped(rsp_val) {
        kernel_panic(b"PAGE_TABLE_STACK_UNMAPPED\0".as_ptr() as *const c_char);
    }

    make_kernel_text_executable(VMM_ACTIVE_PML4);

    serial_write(b"VMM: switching to our address space\n\0".as_ptr() as *const c_char);
    core::arch::asm!("cli");
    vm_switch_address_space(VMM_ACTIVE_PML4);
    arch_enable_nx();
    core::arch::asm!("sti");

    if vm_get_cr3() != VMM_ACTIVE_PML4 {
        kernel_panic(b"PAGE_TABLE_CR3_MISMATCH\0".as_ptr() as *const c_char);
    }

    VMM_INITIALIZED = true;
    serial_write(b"VMM: vm_init done\n\0".as_ptr() as *const c_char);
}

#[no_mangle]
pub unsafe extern "C" fn vm_self_test() {
    if !VMM_INITIALIZED {
        kernel_panic(b"PAGING_SELF_TEST_NOT_INITIALIZED\0".as_ptr() as *const c_char);
    }

    serial_write(b"VMM: self-test start\n\0".as_ptr() as *const c_char);

    let physical_page = pmm_alloc_page();
    if physical_page == 0 {
        kernel_panic(b"PAGING_SELF_TEST_ALLOC_FAILED\0".as_ptr() as *const c_char);
    }
    if !is_page_aligned(physical_page) {
        kernel_panic(b"PAGING_SELF_TEST_UNALIGNED\0".as_ptr() as *const c_char);
    }

    // Use an unused supervisor address clear of the kernel mapping and heap.
    let virtual_address = 0x0000_4000_0000_0000u64;
    if vm_is_mapped(virtual_address) {
        kernel_panic(b"PAGING_SELF_TEST_VA_IN_USE\0".as_ptr() as *const c_char);
    }

    if !vm_map_page(virtual_address, physical_page, PAGE_PRESENT | PAGE_WRITABLE) {
        kernel_panic(b"PAGING_SELF_TEST_MAP_FAILED\0".as_ptr() as *const c_char);
    }
    if !vm_is_mapped(virtual_address) {
        kernel_panic(b"PAGING_SELF_TEST_NOT_MAPPED\0".as_ptr() as *const c_char);
    }

    let mut translated = 0u64;
    if !vm_get_physical(virtual_address, &mut translated) {
        kernel_panic(b"PAGING_SELF_TEST_TRANSLATE_FAILED\0".as_ptr() as *const c_char);
    }
    if translated != physical_page {
        kernel_panic(b"PAGING_SELF_TEST_TRANSLATION_MISMATCH\0".as_ptr() as *const c_char);
    }

    let mapped = virtual_address as *mut u64;
    ptr::write_volatile(mapped, 0xDEAD_BEEF_CAFE_BABE);
    if ptr::read_volatile(mapped) != 0xDEAD_BEEF_CAFE_BABE {
        kernel_panic(b"PAGING_SELF_TEST_RW_FAILED\0".as_ptr() as *const c_char);
    }

    if vm_map_page(virtual_address, physical_page, PAGE_PRESENT | PAGE_WRITABLE) {
        kernel_panic(b"PAGING_SELF_TEST_DOUBLE_MAP_ALLOWED\0".as_ptr() as *const c_char);
    }

    let free_before_unmap = crate::pmm::pmm_get_free_pages();
    let used_before_unmap = crate::pmm::pmm_get_used_pages();

    if !vm_unmap_page(virtual_address) {
        kernel_panic(b"PAGING_SELF_TEST_UNMAP_FAILED\0".as_ptr() as *const c_char);
    }
    if vm_is_mapped(virtual_address) {
        kernel_panic(b"PAGING_SELF_TEST_STILL_MAPPED\0".as_ptr() as *const c_char);
    }
    if vm_get_physical(virtual_address, &mut translated) {
        kernel_panic(b"PAGING_SELF_TEST_TRANSLATE_AFTER_UNMAP\0".as_ptr() as *const c_char);
    }
    if crate::pmm::pmm_get_free_pages() != free_before_unmap
        || crate::pmm::pmm_get_used_pages() != used_before_unmap
    {
        kernel_panic(b"PAGING_SELF_TEST_UNMAP_DRIFT\0".as_ptr() as *const c_char);
    }

    pmm_free_page(physical_page);
    if crate::pmm::pmm_get_free_pages() != free_before_unmap + 1
        || crate::pmm::pmm_get_used_pages() != used_before_unmap - 1
    {
        kernel_panic(b"PAGING_SELF_TEST_PMM_DRIFT\0".as_ptr() as *const c_char);
    }

    let user_free_before = crate::pmm::pmm_get_free_pages();
    let user_mapped_before = VMM_MAPPED_PAGES;
    let user_tables_before = VMM_PAGE_TABLE_COUNT;
    let user_space = vm_create_address_space();
    let user_page = pmm_alloc_page();
    if user_space == 0 {
        kernel_panic(b"PAGING_SELF_TEST_USER_MAP_FAILED_NO_SPACE\0".as_ptr() as *const c_char);
    }
    if user_page == 0 {
        let _ = vm_destroy_address_space(user_space);
        kernel_panic(b"PAGING_SELF_TEST_USER_MAP_FAILED_NO_PAGE\0".as_ptr() as *const c_char);
    }
    if !vm_map_page_in(user_space, 0x40_0000, user_page, PAGE_USER | PAGE_WRITABLE) {
        pmm_free_page(user_page);
        let _ = vm_destroy_address_space(user_space);
        kernel_panic(b"PAGING_SELF_TEST_USER_MAP_FAILED_MAP\0".as_ptr() as *const c_char);
    }
    let user_pml4 = table_ptr(user_space);
    let kernel_pml4_index = ((ptr::addr_of!(__kernel_start) as u64) >> 39) & 0x1FF;
    if (*user_pml4.add(kernel_pml4_index as usize) & PAGE_USER) != 0
        || !vm_user_range_valid(user_space, 0x40_0000, 1)
        || vm_user_range_valid(user_space, ptr::addr_of!(__kernel_start) as u64, 1)
        || vm_map_page_in(user_space, ptr::addr_of!(__kernel_start) as u64, user_page, PAGE_USER)
    {
        let _ = vm_destroy_address_space(user_space);
        kernel_panic(b"PAGING_SELF_TEST_USER_ISOLATION_FAILED\0".as_ptr() as *const c_char);
    }
    let supervisor_page = pmm_alloc_page();
    if supervisor_page == 0 {
        let _ = vm_destroy_address_space(user_space);
        kernel_panic(b"PAGING_SELF_TEST_SUPERVISOR_PAGE_FAILED\0".as_ptr() as *const c_char);
    }
    if !vm_map_page_in(user_space, 0x50_0000, supervisor_page, PAGE_WRITABLE) {
        pmm_free_page(supervisor_page);
        let _ = vm_destroy_address_space(user_space);
        kernel_panic(b"PAGING_SELF_TEST_SUPERVISOR_PAGE_FAILED\0".as_ptr() as *const c_char);
    }
    if vm_user_range_valid(user_space, 0x50_0000, 1) {
        let _ = vm_destroy_address_space(user_space);
        kernel_panic(b"PAGING_SELF_TEST_SUPERVISOR_PAGE_FAILED\0".as_ptr() as *const c_char);
    }
    if !vm_destroy_address_space(user_space) {
        kernel_panic(b"PAGING_SELF_TEST_USER_SPACE_DESTROY_FAILED\0".as_ptr() as *const c_char);
    }
    if crate::pmm::pmm_get_free_pages() != user_free_before
        || VMM_MAPPED_PAGES != user_mapped_before
        || VMM_PAGE_TABLE_COUNT != user_tables_before
    {
        kernel_panic(b"PAGING_SELF_TEST_USER_RECLAIM_FAILED\0".as_ptr() as *const c_char);
    }

    serial_write(b"VMM: self-test passed\n\0".as_ptr() as *const c_char);
}
