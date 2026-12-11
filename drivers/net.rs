//! Network device driver for the Intel e1000 family (8254x).
//!
//! This is the bottom of the networking stack: locate an Ethernet controller
//! on the PCI bus, map its register window, read the MAC, and program the
//! TX/RX DMA descriptor rings. [`net_transmit`] and [`net_receive`] move raw
//! Ethernet frames; higher layers (ARP/IP/TCP) will build on them.
//!
//! [`net_loopback_self_test`] puts the PHY into loopback and sends a frame to
//! itself, which exercises PCI bus mastering, both DMA rings, and the MAC
//! without needing a peer. QEMU drops received packets for one second after
//! `RCTL` is written (it arms an internal flush timer), so this test must run
//! later than boot; it is exposed through the kernel `nettest` command.

use core::ptr;
use core::sync::atomic::{fence, Ordering};

use crate::drivers::pci::{
    pci_bar_info, pci_config_read_dword, pci_config_write_dword, pci_find_by_class,
    PCI_CLASS_NETWORK, PCI_COMMAND_MASTER, PCI_COMMAND_MEMORY, PCI_SUBCLASS_ETHERNET,
};
use crate::mm::pmm::pmm_alloc_page;
use crate::mm::vmm::{
    vm_is_mapped, vm_map_page, vm_phys_to_virt, PAGE_CACHE_DISABLE, PAGE_PRESENT, PAGE_SIZE,
    PAGE_WRITE_THROUGH, PAGE_WRITABLE,
};
use crate::support::serial::{serial_put_hex, serial_putc, serial_puts};

// e1000 register offsets (see the Intel 8254x software developer manual).
const E1000_CTRL: u64 = 0x0000;
const E1000_MDIC: u64 = 0x0020;
const E1000_RCTL: u64 = 0x0100;
const E1000_TCTL: u64 = 0x0400;
const E1000_TIPG: u64 = 0x0410;
const E1000_RDBAL: u64 = 0x2800;
const E1000_RDBAH: u64 = 0x2804;
const E1000_RDLEN: u64 = 0x2808;
const E1000_RDH: u64 = 0x2810;
const E1000_RDT: u64 = 0x2818;
const E1000_TDBAL: u64 = 0x3800;
const E1000_TDBAH: u64 = 0x3804;
const E1000_TDLEN: u64 = 0x3808;
const E1000_TDH: u64 = 0x3810;
const E1000_TDT: u64 = 0x3818;
const E1000_RAL0: u64 = 0x5400;
const E1000_RAH0: u64 = 0x5404;

const E1000_CTRL_LRST: u32 = 1 << 3;
const E1000_CTRL_ASDE: u32 = 1 << 5;
const E1000_CTRL_SLU: u32 = 1 << 6;
const E1000_CTRL_RST: u32 = 1 << 26;

// MDI control register (PHY access).
const E1000_MDIC_DATA_MASK: u32 = 0x0000_FFFF;
const E1000_MDIC_REG_SHIFT: u32 = 16;
const E1000_MDIC_PHY_SHIFT: u32 = 21;
const E1000_MDIC_OP_WRITE: u32 = 0x0400_0000;
const E1000_MDIC_OP_READ: u32 = 0x0800_0000;
const E1000_MDIC_READY: u32 = 0x1000_0000;
const E1000_MDIC_ERROR: u32 = 0x4000_0000;
const MII_BMCR: u32 = 0;
const MII_BMCR_LOOPBACK: u16 = 0x4000;
const E1000_PHY_ADDR: u32 = 1;

// EN | PSP | collision threshold 15 | full-duplex collision distance 0x40.
const E1000_TCTL_VAL: u32 = 0x0004_00FA;
const E1000_TIPG_VAL: u32 = 0x0060_200A;

const E1000_RCTL_EN: u32 = 1 << 1;
const E1000_RCTL_BAM: u32 = 1 << 15;
const E1000_RCTL_SECRC: u32 = 1 << 26;
const E1000_RCTL_VAL: u32 = E1000_RCTL_EN | E1000_RCTL_BAM | E1000_RCTL_SECRC;

const E1000_TX_CMD_EOP: u8 = 0x01;
const E1000_TX_CMD_IFCS: u8 = 0x02;
const E1000_TX_CMD_RS: u8 = 0x08;
const E1000_DESC_DD: u8 = 0x01;

const NET_RING_DESC: usize = 8;
const NET_DESC_SIZE: usize = 16;
const NET_MAX_FRAME: usize = 1518;
const NET_MIN_FRAME: usize = 60;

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

static mut NET_READY: bool = false;
static mut NET_MMIO: *mut u32 = ptr::null_mut();
static mut NET_TX_RING: *mut u8 = ptr::null_mut();
static mut NET_RX_RING: *mut u8 = ptr::null_mut();
static mut NET_TX_BUF_PHYS: [u64; NET_RING_DESC] = [0; NET_RING_DESC];
static mut NET_RX_BUF_PHYS: [u64; NET_RING_DESC] = [0; NET_RING_DESC];
static mut NET_TX_TAIL: u32 = 0;
static mut NET_RX_NEXT: u32 = 0;

#[inline]
unsafe fn mmio_read32(base: *mut u32, offset: u64) -> u32 {
    ptr::read_volatile((base as *mut u8).add(offset as usize) as *mut u32)
}

#[inline]
unsafe fn mmio_write32(base: *mut u32, offset: u64, value: u32) {
    ptr::write_volatile((base as *mut u8).add(offset as usize) as *mut u32, value);
}

#[inline]
unsafe fn desc_write_u64(ring: *mut u8, offset: usize, value: u64) {
    ptr::write_unaligned(ring.add(offset) as *mut u64, value);
}

#[inline]
unsafe fn desc_write_u16(ring: *mut u8, offset: usize, value: u16) {
    ptr::write_unaligned(ring.add(offset) as *mut u16, value);
}

#[inline]
unsafe fn desc_read_u16(ring: *mut u8, offset: usize) -> u16 {
    ptr::read_unaligned(ring.add(offset) as *const u16)
}

unsafe fn print_mac(mac: &[u8; 6]) {
    let digits = b"0123456789ABCDEF";
    let mut i = 0;
    while i < 6 {
        if i != 0 {
            serial_putc(b':');
        }
        serial_putc(digits[(mac[i] >> 4) as usize]);
        serial_putc(digits[(mac[i] & 0xF) as usize]);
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

unsafe fn e1000_mdic_wait(mmio: *mut u32) -> bool {
    let mut spins = 1_000_000u32;
    while spins > 0 {
        let val = mmio_read32(mmio, E1000_MDIC);
        if val & E1000_MDIC_READY != 0 {
            return val & E1000_MDIC_ERROR == 0;
        }
        spins -= 1;
    }
    false
}

unsafe fn e1000_mdic_read(mmio: *mut u32, phy: u32, reg: u32) -> u16 {
    mmio_write32(
        mmio,
        E1000_MDIC,
        E1000_MDIC_OP_READ | (phy << E1000_MDIC_PHY_SHIFT) | (reg << E1000_MDIC_REG_SHIFT),
    );
    if e1000_mdic_wait(mmio) {
        (mmio_read32(mmio, E1000_MDIC) & E1000_MDIC_DATA_MASK) as u16
    } else {
        0xFFFF
    }
}

unsafe fn e1000_mdic_write(mmio: *mut u32, phy: u32, reg: u32, data: u16) -> bool {
    mmio_write32(
        mmio,
        E1000_MDIC,
        E1000_MDIC_OP_WRITE
            | (phy << E1000_MDIC_PHY_SHIFT)
            | (reg << E1000_MDIC_REG_SHIFT)
            | (data as u32),
    );
    e1000_mdic_wait(mmio)
}

unsafe fn e1000_reset(mmio: *mut u32) {
    let ctrl = mmio_read32(mmio, E1000_CTRL);
    mmio_write32(mmio, E1000_CTRL, ctrl | E1000_CTRL_RST);
    let mut spins = 1_000_000u32;
    while spins > 0 {
        if mmio_read32(mmio, E1000_CTRL) & E1000_CTRL_RST == 0 {
            return;
        }
        spins -= 1;
    }
}

/// Allocate and program the TX/RX descriptor rings.
unsafe fn e1000_setup_rings(mmio: *mut u32) -> bool {
    let tx_ring_phys = pmm_alloc_page();
    let rx_ring_phys = pmm_alloc_page();
    if tx_ring_phys == 0 || rx_ring_phys == 0 {
        serial_puts(b"NET: out of pages for e1000 rings\n");
        return false;
    }

    let tx_ring = vm_phys_to_virt(tx_ring_phys) as *mut u8;
    let rx_ring = vm_phys_to_virt(rx_ring_phys) as *mut u8;
    ptr::write_bytes(tx_ring, 0, PAGE_SIZE as usize);
    ptr::write_bytes(rx_ring, 0, PAGE_SIZE as usize);

    let mut i = 0usize;
    while i < NET_RING_DESC {
        let tx_phys = pmm_alloc_page();
        let rx_phys = pmm_alloc_page();
        if tx_phys == 0 || rx_phys == 0 {
            serial_puts(b"NET: out of pages for e1000 frame buffers\n");
            return false;
        }
        ptr::write_bytes(vm_phys_to_virt(tx_phys) as *mut u8, 0, PAGE_SIZE as usize);
        ptr::write_bytes(vm_phys_to_virt(rx_phys) as *mut u8, 0, PAGE_SIZE as usize);
        NET_TX_BUF_PHYS[i] = tx_phys;
        NET_RX_BUF_PHYS[i] = rx_phys;
        desc_write_u64(tx_ring, i * NET_DESC_SIZE, tx_phys);
        desc_write_u64(rx_ring, i * NET_DESC_SIZE, rx_phys);
        i += 1;
    }

    // RX ring. RDT points one slot behind the ring end, as in the Intel docs.
    mmio_write32(mmio, E1000_RDBAL, rx_ring_phys as u32);
    mmio_write32(mmio, E1000_RDBAH, (rx_ring_phys >> 32) as u32);
    mmio_write32(mmio, E1000_RDLEN, (NET_RING_DESC * NET_DESC_SIZE) as u32);
    mmio_write32(mmio, E1000_RDH, 0);
    mmio_write32(mmio, E1000_RDT, (NET_RING_DESC - 1) as u32);
    mmio_write32(mmio, E1000_RCTL, E1000_RCTL_VAL);

    // TX ring.
    mmio_write32(mmio, E1000_TDBAL, tx_ring_phys as u32);
    mmio_write32(mmio, E1000_TDBAH, (tx_ring_phys >> 32) as u32);
    mmio_write32(mmio, E1000_TDLEN, (NET_RING_DESC * NET_DESC_SIZE) as u32);
    mmio_write32(mmio, E1000_TDH, 0);
    mmio_write32(mmio, E1000_TDT, 0);
    mmio_write32(mmio, E1000_TIPG, E1000_TIPG_VAL);
    mmio_write32(mmio, E1000_TCTL, E1000_TCTL_VAL);

    NET_MMIO = mmio;
    NET_TX_RING = tx_ring;
    NET_RX_RING = rx_ring;
    NET_TX_TAIL = 0;
    NET_RX_NEXT = 0;
    NET_READY = true;
    true
}

/// Discover and initialize the first Ethernet controller. Returns 0 if a
/// supported NIC was found and its rings are ready.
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

    // Enable memory space and bus mastering so the device can DMA.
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

    // Reset the controller, then bring the link up.
    e1000_reset(mmio);
    let ctrl = mmio_read32(mmio, E1000_CTRL);
    mmio_write32(
        mmio,
        E1000_CTRL,
        (ctrl | E1000_CTRL_SLU | E1000_CTRL_ASDE) & !E1000_CTRL_LRST,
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

    if !e1000_setup_rings(mmio) {
        return -1;
    }
    serial_puts(b"NET: e1000 TX/RX rings ready\n");
    0
}

/// Copy `frame` into a TX buffer and hand it to the NIC. Returns 0 once the
/// descriptor is marked done, -1 on error/timeout.
#[no_mangle]
pub unsafe extern "C" fn net_transmit(frame: *const u8, len: usize) -> i32 {
    if !NET_READY || frame.is_null() || len == 0 || len > NET_MAX_FRAME {
        return -1;
    }
    let index = (NET_TX_TAIL as usize) % NET_RING_DESC;
    let ring = NET_TX_RING;
    let phys = NET_TX_BUF_PHYS[index];
    let buf = vm_phys_to_virt(phys) as *mut u8;
    ptr::copy_nonoverlapping(frame, buf, len);

    desc_write_u64(ring, index * NET_DESC_SIZE, phys);
    desc_write_u16(ring, index * NET_DESC_SIZE + 8, len as u16);
    *ring.add(index * NET_DESC_SIZE + 11) = E1000_TX_CMD_EOP | E1000_TX_CMD_IFCS | E1000_TX_CMD_RS;
    *ring.add(index * NET_DESC_SIZE + 12) = 0;
    fence(Ordering::SeqCst);

    NET_TX_TAIL = (NET_TX_TAIL + 1) % NET_RING_DESC as u32;
    mmio_write32(NET_MMIO, E1000_TDT, NET_TX_TAIL);

    let status = ring.add(index * NET_DESC_SIZE + 12);
    let mut spins = 5_000_000u32;
    while spins > 0 && (*status & E1000_DESC_DD) == 0 {
        spins -= 1;
    }
    fence(Ordering::SeqCst);
    if spins == 0 {
        return -1;
    }
    0
}

/// Copy the next completed received frame into `out`. Returns the frame
/// length (bytes copied), 0 if no frame is ready, or -1 if the driver is not
/// initialized.
#[no_mangle]
pub unsafe extern "C" fn net_receive(out: *mut u8, max_len: usize) -> i32 {
    if !NET_READY || out.is_null() || max_len == 0 {
        return -1;
    }
    let ring = NET_RX_RING;
    let index = (NET_RX_NEXT as usize) % NET_RING_DESC;
    let status = *ring.add(index * NET_DESC_SIZE + 12);
    if status & E1000_DESC_DD == 0 {
        return 0;
    }

    let mut len = desc_read_u16(ring, index * NET_DESC_SIZE + 8) as usize;
    if len > max_len {
        len = max_len;
    }
    let buf = vm_phys_to_virt(NET_RX_BUF_PHYS[index]) as *const u8;
    ptr::copy_nonoverlapping(buf, out, len);

    // Hand the descriptor back to the NIC.
    *ring.add(index * NET_DESC_SIZE + 12) = 0;
    fence(Ordering::SeqCst);
    mmio_write32(NET_MMIO, E1000_RDT, index as u32);
    NET_RX_NEXT = (NET_RX_NEXT + 1) % NET_RING_DESC as u32;
    len as i32
}

/// Send a frame to ourselves through the PHY loopback path and check that it
/// comes back unchanged. Returns 0 on success, negative on failure.
#[no_mangle]
pub unsafe extern "C" fn net_loopback_self_test() -> i32 {
    if !NET_READY {
        return -1;
    }
    let mmio = NET_MMIO;
    serial_puts(b"NET: loopback self-test start\n");

    let bmcr = e1000_mdic_read(mmio, E1000_PHY_ADDR, MII_BMCR);
    if bmcr == 0xFFFF || !e1000_mdic_write(mmio, E1000_PHY_ADDR, MII_BMCR, bmcr | MII_BMCR_LOOPBACK)
    {
        serial_puts(b"NET: PHY loopback unavailable\n");
        return -1;
    }

    let mac = NET_INFO.mac;
    let mut frame = [0u8; NET_MIN_FRAME];
    let mut i = 0usize;
    while i < 6 {
        frame[i] = mac[i];
        frame[6 + i] = mac[i];
        i += 1;
    }
    frame[12] = 0x88;
    frame[13] = 0xB5;
    i = 14;
    while i < NET_MIN_FRAME {
        frame[i] = (i as u8) ^ 0x5A;
        i += 1;
    }

    let tx_rc = net_transmit(frame.as_ptr(), frame.len());

    let mut received = [0u8; NET_MIN_FRAME];
    let mut matched = false;
    if tx_rc == 0 {
        let mut spins = 20_000_000u32;
        while spins > 0 && !matched {
            let len = net_receive(received.as_mut_ptr(), received.len());
            if len >= NET_MIN_FRAME as i32 {
                matched = true;
                let mut j = 0usize;
                while j < NET_MIN_FRAME {
                    if received[j] != frame[j] {
                        matched = false;
                        break;
                    }
                    j += 1;
                }
            }
            spins -= 1;
        }
    }

    let _ = e1000_mdic_write(mmio, E1000_PHY_ADDR, MII_BMCR, bmcr);

    if tx_rc != 0 {
        serial_puts(b"NET: e1000 loopback TX timeout\n");
        return -2;
    }
    if !matched {
        serial_puts(b"NET: e1000 loopback RX timeout\n");
        return -3;
    }
    serial_puts(b"NET: e1000 loopback TX/RX verified\n");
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
