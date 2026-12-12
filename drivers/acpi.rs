//! ACPI table discovery (RSDP -> RSDT/XSDT -> MADT).
//! Minimal, read-only: locates the root tables and the Local APIC base.

use core::ptr;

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

unsafe fn put_dec(mut v: u64) {
    let mut tmp = [0u8; 20];
    let mut n = 0;
    if v == 0 {
        serial_out(b'0');
        return;
    }
    while v != 0 {
        tmp[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
    }
    while n > 0 {
        n -= 1;
        serial_out(tmp[n]);
    }
}

fn phys_to_ptr(phys: u64) -> *const u8 {
    (HHDM + phys) as *const u8
}

unsafe fn sig_at(p: *const u8, sig: &[u8; 8]) -> bool {
    let mut i = 0usize;
    while i < 8 {
        if ptr::read_volatile(p.add(i)) != sig[i] {
            return false;
        }
        i += 1;
    }
    true
}

unsafe fn checksum_ok(p: *const u8, len: usize) -> bool {
    let mut sum: u8 = 0;
    let mut i = 0usize;
    while i < len {
        sum = sum.wrapping_add(ptr::read_volatile(p.add(i)));
        i += 1;
    }
    sum == 0
}

fn u32_at(p: *const u8, off: usize) -> u32 {
    let mut v: u32 = 0;
    let mut i = 0usize;
    while i < 4 {
        v |= (unsafe { ptr::read_volatile(p.add(off + i)) } as u32) << (i * 8);
        i += 1;
    }
    v
}

fn u64_at(p: *const u8, off: usize) -> u64 {
    u32_at(p, off) as u64 | ((u32_at(p, off + 4) as u64) << 32)
}

unsafe fn find_rsdp() -> *const u8 {
    // Search the EBDA and the top of low memory for the RSDP signature.
    let ranges = [(0x000E_0000u64, 0x0010_0000u64), (0x0008_0000u64, 0x000A_0000u64)];
    for (start, end) in ranges {
        let mut addr = start;
        while addr + 16 <= end {
            let p = phys_to_ptr(addr);
            if sig_at(p, b"RSD PTR ") && checksum_ok(p, 20) {
                return p;
            }
            addr += 16;
        }
    }
    ptr::null()
}

/// Locate ACPI, parse the MADT, store the Local APIC base. Returns 0 on success.
#[no_mangle]
pub unsafe extern "C" fn acpi_init() -> i32 {
    puts(b"ACPI: searching...\n");
    let rsdp = find_rsdp();
    if rsdp.is_null() {
        puts(b"ACPI: no RSDP found\n");
        return -1;
    }
    puts(b"ACPI: RSDP ");
    put_hex(rsdp as u64 - HHDM);
    let rev = ptr::read_volatile(rsdp.add(15));
    puts(b" rev=");
    put_dec(rev as u64);

    let root_phys: u64;
    if rev >= 2 {
        root_phys = u64_at(rsdp, 24);
        puts(b" XSDT ");
    } else {
        root_phys = u32_at(rsdp, 16) as u64;
        puts(b" RSDT ");
    }
    put_hex(root_phys);
    puts(b"\n");

    let root = phys_to_ptr(root_phys);
    let root_len = u32_at(root, 4) as usize;
    let entry_size = if rev >= 2 { 8 } else { 4 };
    let header = 36usize;
    let count = (root_len - header) / entry_size;

    let mut found_madt = false;
    let mut i = 0usize;
    while i < count {
        let tbl_phys = if rev >= 2 { u64_at(root, header + i * entry_size) } else { u32_at(root, header + i * entry_size) as u64 };
        let tbl = phys_to_ptr(tbl_phys);
        let sig = [ptr::read_volatile(tbl), ptr::read_volatile(tbl.add(1)), ptr::read_volatile(tbl.add(2)), ptr::read_volatile(tbl.add(3))];
        if sig == *b"APIC" {
            let lapic = u32_at(tbl, 36) as u64;
            puts(b"ACPI: MADT lapic_base=");
            put_hex(lapic);
            puts(b"\n");
            LAPIC_BASE = lapic;
            // Walk MADT entries: IOAPIC (type 1) carries its MMIO address.
            let madt_len = u32_at(tbl, 4) as usize;
            let mut off = 44usize;
            let mut cpus: u64 = 0;
            while off + 2 <= madt_len {
                let etype = ptr::read_volatile(tbl.add(off));
                let elen = ptr::read_volatile(tbl.add(off + 1)) as usize;
                if elen < 2 || off + elen > madt_len {
                    break;
                }
                if etype == 0 {
                    // Processor Local APIC: flags bit0 = enabled.
                    let flags = u32_at(tbl, off + 4);
                    let apic_id = ptr::read_volatile(tbl.add(off + 3)) as u32;
                    if flags & 1 != 0 {
                        if (cpus as usize) < 16 { CPU_IDS[cpus as usize] = apic_id; }
                        cpus += 1;
                    }
                } else if etype == 1 {
                    let ioapic = u32_at(tbl, off + 4) as u64;
                    puts(b"ACPI: IOAPIC ");
                    put_hex(ioapic);
                    puts(b"\n");
                    crate::drivers::apic::set_ioapic_base(ioapic);
                }
                off += elen;
            }
            CPU_COUNT = cpus;
            puts(b"ACPI: cpus=");
            put_dec(cpus);
            puts(b"\n");
            found_madt = true;
        } else if sig == *b"FACP" {
            PM1A_CNT = u32_at(tbl, 64);
            PM1B_CNT = u32_at(tbl, 68);
            RESET_ADDR = u64_at(tbl, 120);
            RESET_VALUE = ptr::read_volatile(tbl.add(128));
            puts(b"ACPI: FADT pm1a=");
            put_hex(PM1A_CNT as u64);
            puts(b" reset=");
            put_hex(RESET_ADDR);
            puts(b"\n");
        }
        i += 1;
    }
    if found_madt { 0 } else { puts(b"ACPI: MADT not found\n"); -1 }
}

static mut LAPIC_BASE: u64 = 0;
static mut PM1A_CNT: u32 = 0;
static mut PM1B_CNT: u32 = 0;
static mut RESET_ADDR: u64 = 0;
static mut RESET_VALUE: u8 = 0;
static mut CPU_COUNT: u64 = 0;
static mut CPU_IDS: [u32; 16] = [0; 16];

#[no_mangle]
pub unsafe extern "C" fn acpi_cpu_id(index: u64) -> u32 {
    if index >= CPU_COUNT || index >= 16 { return 0xFFFF_FFFF; }
    CPU_IDS[index as usize]
}

#[no_mangle]
pub unsafe extern "C" fn acpi_lapic_base() -> u64 {
    LAPIC_BASE
}

#[no_mangle]
pub unsafe extern "C" fn acpi_cpu_count() -> u64 {
    CPU_COUNT
}

#[inline]
unsafe fn outw(port: u16, value: u16) {
    core::arch::asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
}

/// Power off via the ACPI S5 sleep state.
#[no_mangle]
pub unsafe extern "C" fn acpi_shutdown() -> ! {
    puts(b"ACPI: power off\n");
    // SLP_TYPa for S5 is 5 on QEMU; SLP_EN = bit 13.
    let slp: u16 = (0 << 10) | (1 << 13);
    if PM1A_CNT != 0 {
        outw(PM1A_CNT as u16, slp);
    }
    if PM1B_CNT != 0 {
        outw(PM1B_CNT as u16, slp);
    }
    loop {
        core::arch::asm!("cli; hlt", options(nomem, nostack));
    }
}

/// Reboot via the ACPI reset register, falling back to the keyboard controller.
#[no_mangle]
pub unsafe extern "C" fn acpi_reboot() -> ! {
    puts(b"ACPI: reboot\n");
    let _ = (RESET_ADDR, RESET_VALUE);
    // Pulse the keyboard controller reset line (reliable on QEMU/PC).
    outb(0x64, 0xFE);
    loop {
        core::arch::asm!("cli; hlt", options(nomem, nostack));
    }
}
