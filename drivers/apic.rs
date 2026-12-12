//! Local APIC + IOAPIC bring-up (xAPIC).
//! Maps LAPIC MMIO, enables the local APIC, and locates the IOAPIC.

use core::ptr;

use crate::mm::vmm::{vm_is_mapped, vm_map_page, PAGE_CACHE_DISABLE, PAGE_PRESENT, PAGE_WRITABLE};

const HHDM: u64 = 0xFFFF_8000_0000_0000;

#[inline]
unsafe fn serial_out(c: u8) {
    core::arch::asm!("out dx, al", in("dx") 0x3F8u16, in("al") c, options(nomem, nostack, preserves_flags));
}

unsafe fn puts(s: &[u8]) {
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        serial_out(s[i]);
        i += 1;
    }
}

unsafe fn put_hex(v: u64) {
    let d = b"0123456789ABCDEF";
    puts(b"0x");
    let mut i: i32 = 15;
    while i >= 0 {
        serial_out(d[((v >> (i * 4)) & 0xF) as usize]);
        i -= 1;
    }
}

#[inline]
unsafe fn lapic_read(base: *mut u32, reg: usize) -> u32 {
    ptr::read_volatile(base.add(reg / 4))
}

#[inline]
unsafe fn lapic_write(base: *mut u32, reg: usize, value: u32) {
    ptr::write_volatile(base.add(reg / 4), value);
}

#[no_mangle]
pub unsafe extern "C" fn apic_write(reg: u32, value: u32) {
    if !LAPIC_BASE_VIRT.is_null() { lapic_write(LAPIC_BASE_VIRT, reg as usize, value); }
}

#[no_mangle]
pub unsafe extern "C" fn apic_read(reg: u32) -> u32 {
    if LAPIC_BASE_VIRT.is_null() { 0 } else { lapic_read(LAPIC_BASE_VIRT, reg as usize) }
}

static mut IOAPIC_BASE: u64 = 0;
static mut LAPIC_ID: u32 = 0;
static mut LAPIC_BASE_VIRT: *mut u32 = core::ptr::null_mut();

#[no_mangle]
pub unsafe extern "C" fn apic_lapic_id() -> u32 { LAPIC_ID }

#[no_mangle]
pub unsafe extern "C" fn apic_lapic_base_virt() -> *mut u32 { LAPIC_BASE_VIRT }

/// Bring up the local APIC. `lapic_phys` is the MMIO base from the MADT.
#[no_mangle]
pub unsafe extern "C" fn apic_init(lapic_phys: u64) -> i32 {
    if lapic_phys == 0 {
        puts(b"APIC: no LAPIC base\n");
        return -1;
    }
    let page = lapic_phys & !0xFFF;
    let virt = HHDM + page;
    if !vm_is_mapped(virt) {
        if !vm_map_page(virt, page, PAGE_PRESENT | PAGE_WRITABLE | PAGE_CACHE_DISABLE) {
            puts(b"APIC: failed to map LAPIC MMIO\n");
            return -1;
        }
    }
    let base = (virt + (lapic_phys & 0xFFF)) as *mut u32;
    LAPIC_BASE_VIRT = base;

    let id = lapic_read(base, 0x20) >> 24;
    let version = lapic_read(base, 0x30) & 0xFF;
    LAPIC_ID = id;
    puts(b"APIC: id=");
    put_hex(id as u64);
    puts(b" version=");
    put_hex(version as u64);

    // Enable the local APIC (set the global enable bit) with spurious vector 0xFF.
    let svr = lapic_read(base, 0xF0);
    if svr & 0x100 == 0 {
        lapic_write(base, 0xF0, (svr & !0xFF) | 0x100 | 0xFF);
    }
    let svr_after = lapic_read(base, 0xF0);
    puts(b" svr=");
    put_hex(svr_after as u64);
    puts(b"\n");
    0
}


unsafe fn ioapic_read(base: *mut u32, reg: u32) -> u32 {
    ptr::write_volatile(base, reg);
    ptr::read_volatile((base as *mut u8).add(0x10) as *mut u32)
}

/// Initialize the IOAPIC: map its MMIO and report id/version/entries.
#[no_mangle]
pub unsafe extern "C" fn ioapic_init() -> i32 {
    let phys = IOAPIC_BASE;
    if phys == 0 {
        puts(b"IOAPIC: no base\n");
        return -1;
    }
    let page = phys & !0xFFF;
    let virt = HHDM + page;
    if !vm_is_mapped(virt) {
        if !vm_map_page(virt, page, PAGE_PRESENT | PAGE_WRITABLE | PAGE_CACHE_DISABLE) {
            puts(b"IOAPIC: failed to map MMIO\n");
            return -1;
        }
    }
    let base = (virt + (phys & 0xFFF)) as *mut u32;
    let id = (ioapic_read(base, 0x00) >> 24) & 0xF;
    let ver = ioapic_read(base, 0x01);
    let version = ver & 0xFF;
    let max_redir = ((ver >> 16) & 0xFF) + 1;
    puts(b"IOAPIC: id=");
    put_hex(id as u64);
    puts(b" version=");
    put_hex(version as u64);
    puts(b" entries=");
    put_hex(max_redir as u64);
    puts(b"\n");
    0
}

#[no_mangle]
pub unsafe extern "C" fn apic_ioapic_base() -> u64 {
    IOAPIC_BASE
}

/// Record the IOAPIC base address found in the MADT.
pub fn set_ioapic_base(addr: u64) {
    unsafe { IOAPIC_BASE = addr };
}
