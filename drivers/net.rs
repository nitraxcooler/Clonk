//! Network device discovery (currently the Intel e1000 family).
//!
//! This is the first layer of the networking stack: locate an Ethernet
//! controller on the PCI bus, map its register window, and read its MAC
//! address. Packet TX/RX rings build on top of this.

use core::ptr;

use crate::drivers::pci::{
    pci_bar_info, pci_config_read_dword, pci_config_write_dword, pci_find_by_class,
    PCI_CLASS_NETWORK, PCI_COMMAND_MASTER, PCI_COMMAND_MEMORY, PCI_SUBCLASS_ETHERNET,
};
use crate::mm::vmm::{
    vm_is_mapped, vm_map_page, vm_phys_to_virt, PAGE_CACHE_DISABLE, PAGE_PRESENT, PAGE_SIZE,
    PAGE_WRITE_THROUGH, PAGE_WRITABLE,
};
use crate::support::serial::{serial_put_hex, serial_putc, serial_puts};

// e1000 register offsets (see the Intel 8254x software developer manual).
const E1000_CTRL: u64 = 0x0000;
const E1000_RAL0: u64 = 0x5400;
const E1000_RAH0: u64 = 0x5404;
const E1000_CTRL_LRST: u32 = 1 << 3;
const E1000_CTRL_ASDE: u32 = 1 << 5;
const E1000_CTRL_SLU: u32 = 1 << 6;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NetInfo {
    pub present: bool,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub device_id: u16,
    pub bar: u64,
    pub mac: [u8; 6],
}

static mut NET_INFO: NetInfo = NetInfo {
    present: false,
    bus: 0,
    device: 0,
    function: 0,
    vendor: 0,
    device_id: 0,
    bar: 0,
    mac: [0; 6],
};

#[inline]
unsafe fn mmio_read32(base: *mut u32, offset: u64) -> u32 {
    ptr::read_volatile((base as *mut u8).add(offset as usize) as *mut u32)
}

unsafe fn print_mac(mac: &[u8; 6]) {
    let mut i = 0;
    while i < 6 {
        if i != 0 {
            serial_putc(b':');
        }
        let byte = mac[i];
        let digits = b"0123456789ABCDEF";
        serial_putc(digits[(byte >> 4) as usize]);
        serial_putc(digits[(byte & 0xF) as usize]);
        i += 1;
    }
}

fn is_e1000(vendor: u16, device: u16) -> bool {
    if vendor != 0x8086 {
        return false;
    }
    matches!(
        device,
        0x100E | 0x100F | 0x1015 | 0x1016 | 0x1017 | 0x10D3 | 0x10EA | 0x153A | 0x15A1 | 0x15B8
    )
}

/// Discover and initialize the first Ethernet controller. Returns 0 if a
/// supported NIC was found.
#[no_mangle]
pub unsafe extern "C" fn net_init() -> i32 {
    serial_puts(b"NET: probing PCI for an Ethernet controller\n");
    let mut bus: u8 = 0;
    let mut device: u8 = 0;
    let mut function: u8 = 0;
    if pci_find_by_class(
        PCI_CLASS_NETWORK,
        PCI_SUBCLASS_ETHERNET,
        0xFF,
        &mut bus,
        &mut device,
        &mut function,
    ) != 0
    {
        serial_puts(b"NET: no Ethernet controller found\n");
        return -1;
    }

    let id = pci_config_read_dword(bus, device, function, 0x00);
    let vendor = (id & 0xFFFF) as u16;
    let device_id = (id >> 16) as u16;
    serial_puts(b"NET: NIC vendor=");
    serial_put_hex(vendor as u64);
    serial_puts(b" device=");
    serial_put_hex(device_id as u64);
    serial_putc(b'\n');

    NET_INFO.present = true;
    NET_INFO.bus = bus;
    NET_INFO.device = device;
    NET_INFO.function = function;
    NET_INFO.vendor = vendor;
    NET_INFO.device_id = device_id;

    // Enable memory space and bus mastering so the device can DMA later.
    let command = pci_config_read_dword(bus, device, function, 0x04);
    pci_config_write_dword(
        bus,
        device,
        function,
        0x04,
        command | PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER,
    );

    if !is_e1000(vendor, device_id) {
        serial_puts(b"NET: NIC is not a supported e1000 (no driver bound)\n");
        return -1;
    }

    let mut bar_addr: u64 = 0;
    let mut bar_size: u64 = 0;
    if pci_bar_info(bus, device, function, 0, &mut bar_addr, &mut bar_size) != 0 {
        serial_puts(b"NET: could not read BAR0\n");
        return -1;
    }
    if (bar_addr & (PAGE_SIZE - 1)) != 0 || bar_size == 0 || bar_size > (1 << 24) {
        serial_puts(b"NET: BAR0 is not safely mappable\n");
        return -1;
    }

    let map_size = (bar_size + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let mut off: u64 = 0;
    while off < map_size {
        let virt = vm_phys_to_virt(bar_addr + off);
        if !vm_is_mapped(virt)
            && !vm_map_page(
                virt,
                bar_addr + off,
                PAGE_PRESENT | PAGE_WRITABLE | PAGE_CACHE_DISABLE | PAGE_WRITE_THROUGH,
            )
        {
            serial_puts(b"NET: failed to map NIC MMIO\n");
            return -1;
        }
        off += PAGE_SIZE;
    }
    let mmio = vm_phys_to_virt(bar_addr) as *mut u32;
    NET_INFO.bar = bar_addr;

    // Bring the link up and clear the reset bit if firmware left it set.
    let mut ctrl = mmio_read32(mmio, E1000_CTRL);
    if ctrl & E1000_CTRL_LRST != 0 {
        ctrl &= !E1000_CTRL_LRST;
        ptr::write_volatile((mmio as *mut u8).add(E1000_CTRL as usize) as *mut u32, ctrl);
    }
    let ctrl = mmio_read32(mmio, E1000_CTRL);
    ptr::write_volatile(
        (mmio as *mut u8).add(E1000_CTRL as usize) as *mut u32,
        ctrl | E1000_CTRL_SLU | E1000_CTRL_ASDE,
    );

    let ral = mmio_read32(mmio, E1000_RAL0);
    let rah = mmio_read32(mmio, E1000_RAH0);
    let mut mac = [0u8; 6];
    mac[0] = (ral & 0xFF) as u8;
    mac[1] = ((ral >> 8) & 0xFF) as u8;
    mac[2] = ((ral >> 16) & 0xFF) as u8;
    mac[3] = ((ral >> 24) & 0xFF) as u8;
    mac[4] = (rah & 0xFF) as u8;
    mac[5] = ((rah >> 8) & 0xFF) as u8;
    NET_INFO.mac = mac;

    serial_puts(b"NET: e1000 bar=");
    serial_put_hex(bar_addr);
    serial_puts(b" mac=");
    print_mac(&mac);
    serial_putc(b'\n');
    0
}

#[no_mangle]
pub unsafe extern "C" fn net_info(out: *mut NetInfo) -> i32 {
    if out.is_null() {
        return -1;
    }
    *out = NET_INFO;
    0
}
