//! PCI configuration space access.
//! Rust port of `c/drivers/pci/pci.c`.

const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;
const PCI_CONFIG_ENABLE: u32 = 0x8000_0000;

pub const PCI_OFFSET_VENDOR: u8 = 0x00;
pub const PCI_OFFSET_COMMAND: u8 = 0x04;
pub const PCI_OFFSET_BAR0: u8 = 0x10;

pub const PCI_CLASS_STORAGE: u8 = 0x01;
pub const PCI_SUBCLASS_SATA: u8 = 0x06;
pub const PCI_PROGIF_AHCI: u8 = 0x01;

pub const PCI_CLASS_NETWORK: u8 = 0x02;
pub const PCI_SUBCLASS_ETHERNET: u8 = 0x00;

pub const PCI_MAX_DEVICES: usize = 128;

/// One discovered PCI function.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub device_id: u16,
    pub revision: u8,
    pub prog_if: u8,
    pub subclass: u8,
    pub class: u8,
    pub header_type: u8,
}

const EMPTY_DEVICE: PciDevice = PciDevice {
    bus: 0,
    device: 0,
    function: 0,
    vendor: 0,
    device_id: 0,
    revision: 0,
    prog_if: 0,
    subclass: 0,
    class: 0,
    header_type: 0,
};

static mut PCI_DEVICES: [PciDevice; PCI_MAX_DEVICES] = [EMPTY_DEVICE; PCI_MAX_DEVICES];
static mut PCI_DEVICE_COUNT: usize = 0;

pub const PCI_COMMAND_MEMORY: u32 = 0x02;
pub const PCI_COMMAND_MASTER: u32 = 0x04;

unsafe fn outl(port: u16, mut value: u32) {
    core::arch::asm!("out dx, eax", in("dx") port, inout("eax") value => _, options(nomem, nostack, preserves_flags));
}
unsafe fn inl(port: u16) -> u32 {
    let mut value: u32 = 0;
    core::arch::asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags));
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
pub unsafe extern "C" fn pci_config_read_dword(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    outl(PCI_CONFIG_ADDRESS, pci_make_address(bus, device, function, offset));
    inl(PCI_CONFIG_DATA)
}

#[no_mangle]
pub unsafe extern "C" fn pci_config_write_dword(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    outl(PCI_CONFIG_ADDRESS, pci_make_address(bus, device, function, offset));
    outl(PCI_CONFIG_DATA, value);
}

#[no_mangle]
pub unsafe extern "C" fn pci_config_read_byte(bus: u8, device: u8, function: u8, offset: u8) -> u8 {
    let dword = pci_config_read_dword(bus, device, function, offset & 0xFC);
    ((dword >> ((offset as u32 & 3) * 8)) & 0xFF) as u8
}

/// Enumerate every PCI function (type 0/1 config space, buses 0..255) and
/// record the interesting identity fields. Returns the number of functions
/// found. Safe to call more than once; the table is rebuilt each time.
#[no_mangle]
pub unsafe extern "C" fn pci_scan() -> usize {
    PCI_DEVICE_COUNT = 0;
    let mut bus: u16 = 0;
    while bus < 256 {
        let mut device: u8 = 0;
        while device < 32 {
            let id = pci_config_read_dword(bus as u8, device, 0, 0x00);
            if id == 0xFFFF_FFFF || (id & 0xFFFF) == 0xFFFF {
                device += 1;
                continue;
            }
            let header = pci_config_read_byte(bus as u8, device, 0, 0x0E);
            let functions: u8 = if header & 0x80 != 0 { 8 } else { 1 };
            let mut function: u8 = 0;
            while function < functions {
                let id = pci_config_read_dword(bus as u8, device, function, 0x00);
                let vendor = (id & 0xFFFF) as u16;
                if vendor != 0xFFFF {
                    let class_dw = pci_config_read_dword(bus as u8, device, function, 0x08);
                    let revision = (class_dw & 0xFF) as u8;
                    let prog_if = ((class_dw >> 8) & 0xFF) as u8;
                    let subclass = ((class_dw >> 16) & 0xFF) as u8;
                    let class = ((class_dw >> 24) & 0xFF) as u8;
                    let header_function =
                        pci_config_read_byte(bus as u8, device, function, 0x0E);
                    if PCI_DEVICE_COUNT < PCI_MAX_DEVICES {
                        PCI_DEVICES[PCI_DEVICE_COUNT] = PciDevice {
                            bus: bus as u8,
                            device,
                            function,
                            vendor,
                            device_id: (id >> 16) as u16,
                            revision,
                            prog_if,
                            subclass,
                            class,
                            header_type: header_function,
                        };
                        PCI_DEVICE_COUNT += 1;
                    }
                }
                function += 1;
            }
            device += 1;
        }
        bus += 1;
    }
    PCI_DEVICE_COUNT
}

/// Print every discovered PCI function to COM1 (boot diagnostics).
pub unsafe fn pci_serial_dump() {
    use crate::support::serial::{serial_put_hex, serial_putc, serial_puts};

    let mut i = 0usize;
    while i < PCI_DEVICE_COUNT {
        let d = PCI_DEVICES[i];
        serial_puts(b"PCI: ");
        let digits = b"0123456789ABCDEF";
        serial_putc(digits[(d.bus >> 4) as usize]);
        serial_putc(digits[(d.bus & 0xF) as usize]);
        serial_putc(b':');
        serial_putc(digits[(d.device >> 4) as usize]);
        serial_putc(digits[(d.device & 0xF) as usize]);
        serial_putc(b'.');
        serial_putc(b'0' + d.function);
        serial_puts(b" vendor=");
        serial_put_hex(d.vendor as u64);
        serial_puts(b" device=");
        serial_put_hex(d.device_id as u64);
        serial_puts(b" class=");
        serial_put_hex(d.class as u64);
        serial_putc(b':');
        serial_put_hex(d.subclass as u64);
        serial_putc(b'\n');
        i += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn pci_device_count() -> usize {
    PCI_DEVICE_COUNT
}

#[no_mangle]
pub unsafe extern "C" fn pci_device_at(index: usize, out: *mut PciDevice) -> i32 {
    if out.is_null() || index >= PCI_DEVICE_COUNT {
        return -1;
    }
    *out = PCI_DEVICES[index];
    0
}

#[no_mangle]
pub unsafe extern "C" fn pci_find_by_class(base_class: u8, subclass: u8, prog_if: u8,
                                           bus: *mut u8, device: *mut u8, function: *mut u8) -> i32 {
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
                if base == base_class && subclass_ == subclass && (prog_if == 0xFF || prog_if_ == prog_if) {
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
                                      bar_index: u8, address: *mut u64, size: *mut u64) -> i32 {
    if bar_index > 5 || address.is_null() || size.is_null() {
        return -1;
    }

    let offset = PCI_OFFSET_BAR0 + bar_index * 4;
    let bar = pci_config_read_dword(bus, device, function, offset);

    if bar == 0 || (bar & 0x1) != 0 {
        return -1;
    }

    let is64 = (bar & 0x6) == 0x6;
    let mut addr: u64 = (bar & !0xFu32) as u64;

    if is64 {
        let hi = pci_config_read_dword(bus, device, function, offset + 4);
        addr |= (hi as u64) << 32;
    }

    let orig_lo = bar;
    let orig_hi = if is64 { pci_config_read_dword(bus, device, function, offset + 4) } else { 0 };

    pci_config_write_dword(bus, device, function, offset, 0xFFFF_FFFF);
    if is64 {
        pci_config_write_dword(bus, device, function, offset + 4, 0xFFFF_FFFF);
    }
    let mask_lo = pci_config_read_dword(bus, device, function, offset);
    let mask_hi = if is64 { pci_config_read_dword(bus, device, function, offset + 4) } else { 0 };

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
    if *size == 0 {
        return -1;
    }
    *address = addr;
    0
}
