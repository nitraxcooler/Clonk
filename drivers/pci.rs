//! PCI configuration space access.
//! Rust port of `c/drivers/pci/pci.c`.

use core::ffi::c_void;

const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;
const PCI_CONFIG_ENABLE: u32 = 0x8000_0000;
const PCI_OFFSET_VENDOR: u8 = 0x00;
const PCI_OFFSET_BAR0: u8 = 0x10;
const PCI_OFFSET_COMMAND: u8 = 0x04;

unsafe fn outl(port: u16, value: u32) {
    core::arch::asm!("out dx, eax", in("dx") port, in("eax") value,
                     options(nomem, nostack, preserves_flags));
}
unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    core::arch::asm!("in eax, dx", in("dx") port, out("eax") value,
                     options(nomem, nostack, preserves_flags));
    value
}

#[inline]
unsafe fn pci_make_address(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    PCI_CONFIG_ENABLE
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC)
}

#[no_mangle]
pub unsafe extern "C" fn pci_config_read_dword(bus: u8, device: u8, function: u8,
                                               offset: u8) -> u32 {
    outl(PCI_CONFIG_ADDRESS, pci_make_address(bus, device, function, offset));
    inl(PCI_CONFIG_DATA)
}

#[no_mangle]
pub unsafe extern "C" fn pci_config_write_dword(bus: u8, device: u8, function: u8,
                                                offset: u8, value: u32) {
    outl(PCI_CONFIG_ADDRESS, pci_make_address(bus, device, function, offset));
    outl(PCI_CONFIG_DATA, value);
}

#[no_mangle]
pub unsafe extern "C" fn pci_config_read_byte(bus: u8, device: u8, function: u8,
                                              offset: u8) -> u8 {
    let dword = pci_config_read_dword(bus, device, function, offset & 0xFC);
    ((dword >> ((offset as u32 & 3) * 8)) & 0xFF) as u8
}

#[no_mangle]
pub unsafe extern "C" fn pci_find_by_class(base_class: u8, subclass: u8,
                                           prog_if: u8, bus: *mut u8,
                                           device: *mut u8,
                                           function: *mut u8) -> i32 {
    let mut b: u8 = 0;
    while b < 255 {
        let mut d: u8 = 0;
        while d < 32 {
            let mut f: u8 = 0;
            while f < 8 {
                let id = pci_config_read_dword(b, d, f, PCI_OFFSET_VENDOR);
                if id == 0xFFFF_FFFF || (id & 0xFFFF) == 0xFFFF {
                    if f == 0 { break; }
                    f += 1;
                    continue;
                }
                let class_dw = pci_config_read_dword(b, d, f, 0x08);
                let base = ((class_dw >> 24) & 0xFF) as u8;
                let subclass_ = ((class_dw >> 16) & 0xFF) as u8;
                let prog_if_ = ((class_dw >> 8) & 0xFF) as u8;
                if base == base_class && subclass_ == subclass
                    && (prog_if == 0xFF || prog_if_ == prog_if) {
                    *bus = b;
                    *device = d;
                    *function = f;
                    return 0;
                }
                f += 1;
            }
            d += 1;
        }
        b += 1;
    }
    -1
}

#[no_mangle]
pub unsafe extern "C" fn pci_bar_info(bus: u8, device: u8, function: u8,
                                      bar_index: u8, address: *mut u64,
                                      size: *mut u64) -> i32 {
    if bar_index > 5 || address.is_null() || size.is_null() { return -1; }
    let offset = PCI_OFFSET_BAR0 + bar_index * 4;
    let bar = pci_config_read_dword(bus, device, function, offset);
    if bar == 0 || (bar & 0x1) != 0 { return -1; }
    let is64 = (bar & 0x6) == 0x6;
    let mut addr = (bar & !0xFu32) as u64;
    if is64 {
        let hi = pci_config_read_dword(bus, device, function, offset + 4);
        addr |= ((hi as u64) << 32);
    }
    let orig_lo = bar;
    let orig_hi = if is64 {
        pci_config_read_dword(bus, device, function, offset + 4)
    } else { 0 };
    pci_config_write_dword(bus, device, function, offset, 0xFFFF_FFFF);
    if is64 {
        pci_config_write_dword(bus, device, function, offset + 4, 0xFFFF_FFFF);
    }
    let mask_lo = pci_config_read_dword(bus, device, function, offset);
    let mask_hi = if is64 {
        pci_config_read_dword(bus, device, function, offset + 4)
    } else { 0 };
    pci_config_write_dword(bus, device, function, offset, orig_lo);
    if is64 {
        pci_config_write_dword(bus, device, function, offset + 4, orig_hi);
    }
    if is64 {
        let mask = ((mask_hi as u64) << 32) | ((mask_lo & 0xFFFF_FFF0) as u64);
        *size = (!mask) + 1;
    } else {
        let mask32 = mask_lo & 0xFFFF_FFF0;
        *size = ((!mask32) as u64) + 1;
    }
    if *size == 0 { return -1; }
    *address = addr;
    0
}
