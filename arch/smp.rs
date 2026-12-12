//! Minimal SMP AP startup (INIT-SIPI-SIPI). Brings APs online and parks them.

use core::ptr;

use crate::drivers::acpi::{acpi_cpu_count, acpi_cpu_id};
use crate::drivers::apic::{apic_lapic_id, apic_read, apic_write};
use crate::mm::vmm::{vm_is_mapped, vm_map_page, PAGE_PRESENT, PAGE_WRITABLE};
use crate::support::serial::{serial_put_dec, serial_putc, serial_puts};

const HHDM: u64 = 0xFFFF_8000_0000_0000;
const TRAMP_PHYS: u64 = 0x8000;
const MAILBOX_PHYS: u64 = 0x8F00;
const MB_CR3: usize = 0;
const MB_ENTRY: usize = 8;
const MB_STACK: usize = 16;
const MB_READY: usize = 24;
const MB_AP_ID: usize = 32;

pub const SMP_TRAMPOLINE: [u8; 206] = [
    250, 49, 192, 142, 216, 142, 192, 142, 208, 188, 0, 112, 15, 1, 22, 200,
    128, 15, 32, 192, 102, 131, 200, 1, 15, 34, 192, 234, 32, 128, 8, 0,
    102, 184, 16, 0, 142, 216, 142, 192, 142, 208, 142, 224, 142, 232, 15, 32,
    224, 131, 200, 32, 15, 34, 224, 161, 0, 143, 0, 0, 15, 34, 216, 185,
    128, 0, 0, 192, 15, 50, 13, 0, 1, 0, 0, 15, 48, 15, 32, 192,
    13, 0, 0, 0, 128, 15, 34, 192, 234, 95, 128, 0, 0, 24, 0, 102,
    184, 32, 0, 142, 216, 142, 192, 142, 208, 142, 224, 142, 232, 72, 139, 36,
    37, 16, 143, 0, 0, 72, 139, 60, 37, 32, 143, 0, 0, 240, 255, 4,
    37, 24, 143, 0, 0, 72, 139, 4, 37, 8, 143, 0, 0, 255, 208, 244,
    235, 253, 144, 144, 144, 144, 144, 144, 144, 144, 144, 144, 144, 144, 144, 144,
    0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 154, 207, 0,
    255, 255, 0, 0, 0, 146, 207, 0, 255, 255, 0, 0, 0, 154, 175, 0,
    255, 255, 0, 0, 0, 146, 175, 0, 39, 0, 160, 128, 0, 0,
];

static mut AP_ONLINE: u32 = 0;

#[no_mangle]
pub unsafe extern "C" fn ap_rust_entry(ap_id: u64) {
    serial_puts(b"SMP: AP online id=");
    serial_put_dec(ap_id);
    serial_puts(b" lapic=");
    serial_put_dec(apic_read(0x20) as u64 >> 24);
    serial_putc(b'\n');
    core::sync::atomic::AtomicU32::from_mut(&mut AP_ONLINE).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    loop {
        core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
    }
}

unsafe fn delay_us_approx(us: u64) {
    // crude busy delay; good enough for INIT/SIPI timing on QEMU
    let mut i: u64 = 0;
    let loops = us * 200;
    while i < loops {
        core::arch::asm!("pause", options(nomem, nostack, preserves_flags));
        i += 1;
    }
}

unsafe fn mb_write_u32(off: usize, v: u32) {
    ptr::write_volatile((HHDM + MAILBOX_PHYS + off as u64) as *mut u32, v);
}
unsafe fn mb_write_u64(off: usize, v: u64) {
    ptr::write_volatile((HHDM + MAILBOX_PHYS + off as u64) as *mut u64, v);
}
unsafe fn mb_read_u32(off: usize) -> u32 {
    ptr::read_volatile((HHDM + MAILBOX_PHYS + off as u64) as *const u32)
}

unsafe fn send_ipi(apic_id: u32, icr_low: u32) {
    apic_write(0x310, apic_id << 24);
    apic_write(0x300, icr_low);
    // wait for delivery
    let mut spins = 0u32;
    while (apic_read(0x300) & (1 << 12)) != 0 && spins < 1_000_000 {
        core::arch::asm!("pause", options(nomem, nostack, preserves_flags));
        spins += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn smp_start_aps() -> u32 {
    let total = acpi_cpu_count();
    let bsp = apic_lapic_id();
    if total <= 1 {
        serial_puts(b"SMP: single CPU\n");
        return 0;
    }

    // Identity-map trampoline/mailbox page for AP real/protected/long transition.
    if !vm_is_mapped(TRAMP_PHYS) {
        let _ = vm_map_page(TRAMP_PHYS, TRAMP_PHYS, PAGE_PRESENT | PAGE_WRITABLE);
    }

    // Copy trampoline
    let tramp_dst = (HHDM + TRAMP_PHYS) as *mut u8;
    ptr::copy_nonoverlapping(SMP_TRAMPOLINE.as_ptr(), tramp_dst, SMP_TRAMPOLINE.len());

    // Read CR3
    let cr3: u64;
    core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));

    let mut online: u32 = 0;
    let mut idx: u64 = 0;
    while idx < total {
        let apic_id = acpi_cpu_id(idx);
        if apic_id == bsp || apic_id == 0xFFFF_FFFF {
            idx += 1;
            continue;
        }

        // Per-AP stack (16 KiB) in low memory after mailbox page: 0x9000 + n*0x4000
        let stack_phys = 0x9000u64 + (online as u64) * 0x4000u64;
        let stack_top = HHDM + stack_phys + 0x4000u64 - 16;

        let ready_before = mb_read_u32(MB_READY);
        mb_write_u64(MB_CR3, cr3);
        mb_write_u64(MB_ENTRY, ap_rust_entry as *const () as u64);
        mb_write_u64(MB_STACK, stack_top);
        mb_write_u64(MB_AP_ID, apic_id as u64);
        // ready is a counter; don't reset it

        serial_puts(b"SMP: starting AP lapic=");
        serial_put_dec(apic_id as u64);
        serial_putc(b'\n');

        // INIT IPI
        send_ipi(apic_id, 0x0000_4500);
        delay_us_approx(10_000);
        // SIPI
        let vector = (TRAMP_PHYS >> 12) as u32 & 0xFF; // 0x08
        send_ipi(apic_id, 0x0000_4600 | vector);
        delay_us_approx(200);
        send_ipi(apic_id, 0x0000_4600 | vector);

        // wait for AP
        let mut spins: u64 = 0;
        while mb_read_u32(MB_READY) == ready_before {
            if spins > 5_000_000 {
                serial_puts(b"SMP: AP timeout lapic=");
                serial_put_dec(apic_id as u64);
                serial_putc(b'\n');
                break;
            }
            core::arch::asm!("pause", options(nomem, nostack, preserves_flags));
            spins += 1;
        }
        if mb_read_u32(MB_READY) != ready_before {
            online += 1;
        }
        idx += 1;
    }
    serial_puts(b"SMP: APs online=");
    serial_put_dec(online as u64);
    serial_putc(b'\n');
    online
}
