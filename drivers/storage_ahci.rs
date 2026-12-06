//! AHCI SATA controller driver.
//! Rust port of `c/drivers/storage/ahci.c`.  Probes the PCI bus for an AHCI
//! controller, maps its HBA MMIO registers, and registers each attached port
//! as a block device.  In QEMU (no AHCI controller) it reports
//! "AHCI: no AHCI controller found".

use core::ffi::c_void;
use core::ptr;

use crate::mm::heap::{kfree, kmalloc};
use crate::mm::pmm::{pmm_alloc_page, pmm_free_page};
use crate::mm::vmm::{vm_map_page, vm_unmap_page, vm_phys_to_virt};
use crate::task::blockdev::{blockdev_register, BlockDevice, BLOCKDEV_SECTOR_SIZE};

use crate::drivers::pci::{
    pci_bar_info, pci_config_read_dword, pci_config_write_dword, pci_find_by_class,
};

const AHCI_HBA_CAP: u32 = 0x00;
const AHCI_HBA_GHC: u32 = 0x04;
const AHCI_HBA_IS: u32 = 0x08;
const AHCI_HBA_PI: u32 = 0x0C;
const AHCI_HBA_VS: u32 = 0x10;

const AHCI_HBA_PORTS: u32 = 0x100;
const AHCI_PORT_STRIDE: u32 = 0x80;

const AHCI_GHC_HR: u32 = 1 << 0;
const AHCI_GHC_IE: u32 = 1 << 1;
const AHCI_GHC_AE: u32 = 1 << 31;

const AHCI_P_CLB: u32 = 0x00;
const AHCI_P_CLBU: u32 = 0x04;
const AHCI_P_FB: u32 = 0x08;
const AHCI_P_FBU: u32 = 0x0C;
const AHCI_P_IS: u32 = 0x10;
const AHCI_P_IE: u32 = 0x14;
const AHCI_P_CMD: u32 = 0x18;
const AHCI_P_TFD: u32 = 0x20;
const AHCI_P_SIG: u32 = 0x24;
const AHCI_P_SSTS: u32 = 0x28;
const AHCI_P_SCTL: u32 = 0x2C;
const AHCI_P_SERR: u32 = 0x30;
const AHCI_P_CI: u32 = 0x38;

const AHCI_PCMD_ST: u32 = 1 << 0;
const AHCI_PCMD_SPIN_UP: u32 = 1 << 1;
const AHCI_PCMD_POWER_ON: u32 = 1 << 2;
const AHCI_PCMD_FIS_RX: u32 = 1 << 4;
const AHCI_PCMD_FR: u32 = 1 << 14;
const AHCI_PCMD_CR: u32 = 1 << 15;

const AHCI_PIS_UFS: u32 = 1 << 4;
const AHCI_PIS_DPS: u32 = 1 << 5;
const AHCI_PIS_OFS: u32 = 1 << 24;
const AHCI_PIS_INFS: u32 = 1 << 26;
const AHCI_PIS_IFS: u32 = 1 << 27;
const AHCI_PIS_HBDS: u32 = 1 << 28;
const AHCI_PIS_HBFS: u32 = 1 << 29;
const AHCI_PIS_TFES: u32 = 1 << 30;
const AHCI_PIS_ERROR: u32 = AHCI_PIS_UFS | AHCI_PIS_DPS | AHCI_PIS_OFS
    | AHCI_PIS_INFS | AHCI_PIS_IFS | AHCI_PIS_HBDS | AHCI_PIS_HBFS
    | AHCI_PIS_TFES;

const AHCI_TFD_BSY: u32 = 1 << 7;
const AHCI_TFD_DRQ: u32 = 1 << 3;
const AHCI_TFD_ERR: u32 = 1 << 0;

const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const ATA_CMD_IDENTIFY: u8 = 0xEC;
const ATA_CMD_FLUSH_CACHE: u8 = 0xE7;
const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;

const AHCI_SIG_DISK: u32 = 0x0000_0101;
const AHCI_SIG_CDROM: u32 = 0xEB14_0101;
const AHCI_SSTS_DET_MASK: u32 = 0xF;
const AHCI_SSTS_DET_DEV: u32 = 3;

const AHCI_CMD_TABLE_PRDT_OFFSET: u32 = 0x80;

const AHCI_MAX_PORTS: u32 = 32;
const AHCI_MAX_DISKS: u32 = 8;
const AHCI_CMD_SLOT: u32 = 0;
const AHCI_DMA_SECTORS: u32 = 8;
const AHCI_TIMEOUT_LOOPS: u64 = 10_000_000;

const AHCI_MMIO_VIRT: u64 = 0xffff_ffffff_0000_0000;

const PAGE_SIZE: u64 = 4096;
const PAGE_PRESENT: u64 = 0x001;
const PAGE_WRITABLE: u64 = 0x002;
const PAGE_CACHE_DISABLE: u64 = 0x008;
const PAGE_WRITE_THROUGH: u64 = 0x010;

const PCI_COMMAND_MEMORY: u32 = 0x02;
const PCI_COMMAND_MASTER: u32 = 0x04;

#[repr(C)]
struct AhciCmdHdr {
    opts: u16,
    prdtl: u16,
    prdbc: u32,
    ctba: u64,
    _reserved: [u32; 4],
}

#[repr(C)]
struct AhciPrd {
    dba: u64,
    reserved: u32,
    flags: u32,
}

#[repr(C)]
struct AhciDev {
    hba: *mut u32,
    port: u32,
    sector_count: u64,
    sector_size: u32,
    flush_supported: bool,
    flush_ext: bool,
    _pad: [u8; 3],
    clb_phys: u64,
    fb_phys: u64,
    ctba_phys: u64,
    dma_phys: u64,
    dma_virt: *mut u8,
    name: [u8; 16],
}

unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                     options(nomem, nostack, preserves_flags));
}
unsafe fn io_wait() {
    outb(0x80, 0);
}

unsafe fn ahci_putc(c: u8) {
    outb(0x3F8, c);
}
unsafe fn ahci_serial(s: *const u8) {
    let mut p = s;
    while *p != 0 {
        ahci_putc(*p);
        p = p.add(1);
    }
}
unsafe fn ahci_serial_hex64(v: u64) {
    const D: &[u8; 16] = b"0123456789ABCDEF";
    ahci_serial(b"0x\0".as_ptr() as *const u8);
    for i in (0..16).rev() {
        ahci_putc(D[((v >> (i * 4)) & 0xF) as usize]);
    }
}
unsafe fn ahci_serial_hex32(v: u32) {
    const D: &[u8; 8] = b"0123456789ABCDEF";
    ahci_serial(b"0x\0".as_ptr() as *const u8);
    for i in (0..8).rev() {
        ahci_putc(D[((v >> (i * 4)) & 0xF) as usize]);
    }
}

unsafe fn ahci_read32(base: *mut u32, offset: u32) -> u32 {
    ptr::read_volatile(base.add(offset as usize))
}
unsafe fn ahci_write32(base: *mut u32, offset: u32, value: u32) {
    ptr::write_volatile(base.add(offset as usize), value);
}
unsafe fn ahci_port_base(hba: *mut u32, port: u32) -> *mut u32 {
    hba.add(((AHCI_HBA_PORTS + port * AHCI_PORT_STRIDE) / 4) as usize)
}

unsafe fn ahci_fill_command(d: *mut AhciDev, command: u8, lba: u64,
                            sectors: u16, bytes: u32) {
    let hdr_virt = vm_phys_to_virt((*d).clb_phys) as *mut AhciCmdHdr;
    let table_virt = vm_phys_to_virt((*d).ctba_phys) as *mut u8;
    let fis = table_virt;
    let prd = table_virt.add(AHCI_CMD_TABLE_PRDT_OFFSET as usize) as *mut AhciPrd;

    ptr::write_bytes(hdr_virt as *mut u8, 0, core::mem::size_of::<AhciCmdHdr>());
    ptr::write_bytes(fis, 0, AHCI_CMD_TABLE_PRDT_OFFSET as usize);

    (*hdr_virt).opts = 5;
    (*hdr_virt).prdtl = if bytes == 0 { 0 } else { 1 };
    (*hdr_virt).prdbc = 0;
    (*hdr_virt).ctba = (*d).ctba_phys;

    *fis.add(0) = 0x27;
    *fis.add(1) = 0x80;
    *fis.add(2) = command;
    *fis.add(3) = 0;
    *fis.add(4) = (lba & 0xFF) as u8;
    *fis.add(5) = ((lba >> 8) & 0xFF) as u8;
    *fis.add(6) = ((lba >> 16) & 0xFF) as u8;
    *fis.add(7) = if command == ATA_CMD_READ_DMA_EXT
        || command == ATA_CMD_WRITE_DMA_EXT { 0x40 } else { 0 };
    *fis.add(8) = ((lba >> 24) & 0xFF) as u8;
    *fis.add(9) = ((lba >> 32) & 0xFF) as u8;
    *fis.add(10) = ((lba >> 40) & 0xFF) as u8;
    *fis.add(11) = 0;
    *fis.add(12) = (sectors & 0xFF) as u8;
    *fis.add(13) = ((sectors >> 8) & 0xFF) as u8;

    if bytes != 0 {
        (*prd).dba = (*d).dma_phys;
        (*prd).flags = (bytes - 1) & 0x3FFFFF;
    }
}

unsafe fn ahci_issue_slot(d: *mut AhciDev) -> i32 {
    let port = ahci_port_base((*d).hba, (*d).port);
    let mut i = 0u64;
    while i < AHCI_TIMEOUT_LOOPS {
        let tfd = ahci_read32(port, AHCI_P_TFD);
        let ci = ahci_read32(port, AHCI_P_CI);
        if (tfd & (AHCI_TFD_BSY | AHCI_TFD_DRQ)) == 0
            && (ci & (1 << AHCI_CMD_SLOT)) == 0
        {
            if (tfd & AHCI_TFD_ERR) != 0 { return -1; }
            ahci_write32(port, AHCI_P_IS, 0xFFFFFFFF);
            core::arch::asm!("" : : : "memory");
            ahci_write32(port, AHCI_P_CI, 1 << AHCI_CMD_SLOT);
            return 0;
        }
        io_wait();
        i += 1;
    }
    ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
    ahci_serial_hex32((*d).port);
    ahci_serial(b" command slot unavailable\n\0".as_ptr() as *const u8);
    -1
}

unsafe fn ahci_wait_slot(d: *mut AhciDev) -> i32 {
    let port = ahci_port_base((*d).hba, (*d).port);
    let mut i = 0u64;
    while i < AHCI_TIMEOUT_LOOPS {
        let is = ahci_read32(port, AHCI_P_IS);
        if is & AHCI_PIS_ERROR != 0 {
            ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
            ahci_serial_hex32((*d).port);
            ahci_serial(b" PxIS error: \0".as_ptr() as *const u8);
            ahci_serial_hex32(is);
            ahci_serial(b"\n\0".as_ptr() as *const u8);
            ahci_write32(port, AHCI_P_IS, is);
            return -1;
        }
        if (ahci_read32(port, AHCI_P_CI) & (1 << AHCI_CMD_SLOT)) == 0 {
            let tfd = ahci_read32(port, AHCI_P_TFD);
            if (tfd & (AHCI_TFD_BSY | AHCI_TFD_DRQ)) == 0 {
                if (tfd & AHCI_TFD_ERR != 0) {
                    ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
                    ahci_serial_hex32((*d).port);
                    ahci_serial(b" task-file error: \0".as_ptr() as *const u8);
                    ahci_serial_hex32(tfd);
                    ahci_serial(b"\n\0".as_ptr() as *const u8);
                    ahci_write32(port, AHCI_P_IS, 0xFFFFFFFF);
                    return -1;
                }
                ahci_write32(port, AHCI_P_IS, ahci_read32(port, AHCI_P_IS));
                core::arch::asm!("mfence" : : : "memory");
                return 0;
            }
        }
        io_wait();
        i += 1;
    }
    ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
    ahci_serial_hex32((*d).port);
    ahci_serial(b" command timeout\n\0".as_ptr() as *const u8);
    -1
}

unsafe fn ahci_timeout(d: *mut AhciDev) -> i32 {
    ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
    ahci_serial_hex32((*d).port);
    ahci_serial(b" command engine did not stop\n\0".as_ptr() as *const u8);
    -1
}

unsafe fn ahci_stop_port(d: *mut AhciDev) -> i32 {
    let port = ahci_port_base((*d).hba, (*d).port);
    let mut cmd = ahci_read32(port, AHCI_P_CMD);
    if cmd & AHCI_PCMD_ST != 0 {
        ahci_write32(port, AHCI_P_CMD, cmd & !AHCI_PCMD_ST);
        let mut i = 0u64;
        while i < AHCI_TIMEOUT_LOOPS {
            if ahci_read32(port, AHCI_P_CMD) & AHCI_PCMD_CR == 0 { break; }
            io_wait();
            i += 1;
            if i + 1 == AHCI_TIMEOUT_LOOPS { return ahci_timeout(d); }
        }
    }
    cmd = ahci_read32(port, AHCI_P_CMD);
    if cmd & AHCI_PCMD_FIS_RX != 0 {
        ahci_write32(port, AHCI_P_CMD, cmd & !AHCI_PCMD_FIS_RX);
        let mut i = 0u64;
        while i < AHCI_TIMEOUT_LOOPS {
            if ahci_read32(port, AHCI_P_CMD) & AHCI_PCMD_FR == 0 { return 0; }
            io_wait();
            i += 1;
            if i + 1 == AHCI_TIMEOUT_LOOPS { return ahci_timeout(d); }
        }
    }
    0
}

unsafe fn ahci_init_port(d: *mut AhciDev) -> i32 {
    let port = ahci_port_base((*d).hba, (*d).port);
    if ahci_stop_port(d) != 0 { return -1; }
    ahci_write32(port, AHCI_P_SERR, 0xFFFFFFFF);
    ahci_write32(port, AHCI_P_CLB,  (u32)((*d).clb_phys & 0xFFFFFFFF));
    ahci_write32(port, AHCI_P_CLBU, (u32)((*d).clb_phys >> 32));
    ahci_write32(port, AHCI_P_FB,   (u32)((*d).fb_phys & 0xFFFFFFFF));
    ahci_write32(port, AHCI_P_FBU,  (u32)((*d).fb_phys >> 32));
    ahci_write32(port, AHCI_P_IE, 0);
    ahci_write32(port, AHCI_P_IS, 0xFFFFFFFF);
    ahci_write32(port, AHCI_P_CMD,
                 AHCI_PCMD_SPIN_UP | AHCI_PCMD_POWER_ON | AHCI_PCMD_FIS_RX);
    ahci_write32(port, AHCI_P_CMD,
                 AHCI_PCMD_SPIN_UP | AHCI_PCMD_POWER_ON |
                 AHCI_PCMD_FIS_RX | AHCI_PCMD_ST);
    0
}

unsafe fn ahci_free_dma(d: *mut AhciDev) {
    if (*d).clb_phys != 0 { pmm_free_page((*d).clb_phys); }
    if (*d).ctba_phys != 0 { pmm_free_page((*d).ctba_phys); }
    if (*d).dma_phys != 0 { pmm_free_page((*d).dma_phys); }
    (*d).clb_phys = 0;
    (*d).ctba_phys = 0;
    (*d).dma_phys = 0;
    (*d).dma_virt = ptr::null_mut();
}

unsafe fn ahci_cleanup_port(d: *mut AhciDev) {
    let _ = ahci_stop_port(d);
    ahci_free_dma(d);
}

unsafe fn ahci_setup_dma(d: *mut AhciDev) -> i32 {
    let clb_page = pmm_alloc_page();
    let ctba_page = pmm_alloc_page();
    let dma_page = pmm_alloc_page();
    if clb_page == 0 || ctba_page == 0 || dma_page == 0 {
        if clb_page != 0 { pmm_free_page(clb_page); }
        if ctba_page != 0 { pmm_free_page(ctba_page); }
        if dma_page != 0 { pmm_free_page(dma_page); }
        return -1;
    }
    (*d).clb_phys = clb_page;
    (*d).fb_phys = clb_page + 0x400;
    (*d).ctba_phys = ctba_page;
    (*d).dma_phys = dma_page;
    (*d).dma_virt = vm_phys_to_virt(dma_page) as *mut u8;
    ptr::write_bytes(vm_phys_to_virt(clb_page) as *mut u8, 0, 0x500);
    ptr::write_bytes(vm_phys_to_virt(ctba_page) as *mut u8, 0, 0x400);
    0
}

unsafe fn ahci_configure_port(d: *mut AhciDev) -> i32 {
    if ahci_setup_dma(d) != 0 { return -1; }
    if ahci_init_port(d) != 0 {
        ahci_free_dma(d);
        return -1;
    }
    0
}

unsafe fn ahci_identify(d: *mut AhciDev) -> i32 {
    ahci_fill_command(d, ATA_CMD_IDENTIFY, 0, 0, 512);
    if ahci_issue_slot(d) != 0 { return -1; }
    if ahci_wait_slot(d) != 0 { return -1; }

    let id = (*d).dma_virt as *const u16;
    if ptr::read_volatile(id) == 0 || ptr::read_volatile(id) == 0xFFFF {
        ahci_serial(b"AHCI: IDENTIFY returned no drive signature\n\0".as_ptr() as *const u8);
        return -1;
    }
    if (ptr::read_volatile(id.add(83)) & 0xC000) != 0x4000
        || (ptr::read_volatile(id.add(83)) & (1 << 10)) == 0
    {
        ahci_serial(b"AHCI: device does not report valid LBA48 support\n\0".as_ptr() as *const u8);
        return -1;
    }
    let lba48 = (ptr::read_volatile(id.add(100)) as u64)
        | ((ptr::read_volatile(id.add(101)) as u64) << 16)
        | ((ptr::read_volatile(id.add(102)) as u64) << 32)
        | ((ptr::read_volatile(id.add(103)) as u64) << 48);
    (*d).sector_count = lba48;
    if (*d).sector_count == 0 {
        ahci_serial(b"AHCI: IDENTIFY reports zero sectors\n\0".as_ptr() as *const u8);
        return -1;
    }
    (*d).sector_size = BLOCKDEV_SECTOR_SIZE;
    if (ptr::read_volatile(id.add(106)) & 0xC000) == 0x4000
        && (ptr::read_volatile(id.add(106)) & (1 << 12)) != 0
    {
        let logical_words = (ptr::read_volatile(id.add(117)) as u32)
            | ((ptr::read_volatile(id.add(118)) as u32) << 16);
        if logical_words == 0 || logical_words > u32::MAX / 2 {
            ahci_serial(b"AHCI: IDENTIFY reports an invalid logical sector size\n\0".as_ptr() as *const u8);
            return -1;
        }
        (*d).sector_size = logical_words * 2;
    }
    if (ptr::read_volatile(id.add(83)) & 0xC000) == 0x4000 {
        (*d).flush_ext = (ptr::read_volatile(id.add(83)) & (1 << 12)) != 0;
    }
    (*d).flush_supported = (*d).flush_ext
        || (ptr::read_volatile(id.add(82)) & (1 << 12)) != 0;
    0
}

unsafe fn ahci_read_sectors(dev_data: *mut c_void, lba: u64, count: u32,
                            buffer: *mut c_void) -> i32 {
    let d = &mut *(dev_data as *mut AhciDev);
    if buffer.is_null() || (*d).sector_size != BLOCKDEV_SECTOR_SIZE
        || lba >= (*d).sector_count || count as u64 > (*d).sector_count - lba
        || lba >= (1 << 48) || count as u64 >= (1 << 48) - lba
    {
        return -1;
    }
    let mut out = buffer as *mut u8;
    let mut count = count;
    let mut lba = lba;
    while count > 0 {
        let mut chunk = count;
        if chunk > AHCI_DMA_SECTORS { chunk = AHCI_DMA_SECTORS; }
        ahci_fill_command(d as *mut AhciDev, ATA_CMD_READ_DMA_EXT, lba, chunk as u16,
                          chunk * BLOCKDEV_SECTOR_SIZE);
        if ahci_issue_slot(d as *mut AhciDev) != 0 { return -1; }
        if ahci_wait_slot(d as *mut AhciDev) != 0 { return -1; }
        ptr::copy_nonoverlapping((*d).dma_virt, out,
                                 chunk as usize * BLOCKDEV_SECTOR_SIZE as usize);
        lba += chunk as u64;
        count -= chunk;
        out = out.add(chunk as usize * BLOCKDEV_SECTOR_SIZE as usize);
    }
    0
}

unsafe fn ahci_flush_device(dev_data: *mut c_void) -> i32 {
    let d = &mut *(dev_data as *mut AhciDev);
    if !(*d).flush_supported { return -1; }
    let command = if (*d).flush_ext { ATA_CMD_FLUSH_CACHE_EXT } else { ATA_CMD_FLUSH_CACHE };
    ahci_fill_command(d as *mut AhciDev, command, 0, 0, 0);
    if ahci_issue_slot(d as *mut AhciDev) != 0 { return -1; }
    ahci_wait_slot(d as *mut AhciDev)
}

unsafe fn ahci_write_sectors(dev_data: *mut c_void, lba: u64, count: u32,
                             buffer: *const c_void) -> i32 {
    let d = &mut *(dev_data as *mut AhciDev);
    if buffer.is_null() || !(*d).flush_supported
        || (*d).sector_size != BLOCKDEV_SECTOR_SIZE
        || lba >= (*d).sector_count || count as u64 > (*d).sector_count - lba
        || lba >= (1 << 48) || count as u64 >= (1 << 48) - lba
    {
        return -1;
    }
    let mut input = buffer as *const u8;
    let mut count = count;
    let mut lba = lba;
    while count > 0 {
        let mut chunk = count;
        if chunk > AHCI_DMA_SECTORS { chunk = AHCI_DMA_SECTORS; }
        let bytes = chunk * BLOCKDEV_SECTOR_SIZE;
        ptr::copy_nonoverlapping(input, (*d).dma_virt, bytes as usize);
        ahci_fill_command(d as *mut AhciDev, ATA_CMD_WRITE_DMA_EXT, lba, chunk as u16, bytes);
        if ahci_issue_slot(d as *mut AhciDev) != 0 { return -1; }
        if ahci_wait_slot(d as *mut AhciDev) != 0 { return -1; }
        lba += chunk as u64;
        count -= chunk;
        input = input.add(bytes as usize);
    }
    ahci_flush_device(dev_data)
}

unsafe fn ahci_format_name(out: *mut u8, index: u32) {
    *out.add(0) = b's';
    *out.add(1) = b'a';
    *out.add(2) = b't';
    *out.add(3) = b'a';
    let mut digits = [0u8; 8];
    let mut n = 0usize;
    let mut idx = index;
    loop {
        digits[n] = b'0' + (idx % 10) as u8;
        n += 1;
        idx /= 10;
        if idx == 0 || n >= 8 { break; }
    }
    let mut pos = 4usize;
    let mut i = n;
    while i > 0 {
        i -= 1;
        *out.add(pos) = digits[i];
        pos += 1;
    }
    *out.add(pos) = 0;
}

unsafe fn ahci_register_disk(d: *mut AhciDev, index: u32) -> i32 {
    let dev = kmalloc(core::mem::size_of::<BlockDevice>()) as *mut BlockDevice;
    if dev.is_null() {
        ahci_serial(b"AHCI: out of memory for block_device\n\0".as_ptr() as *const u8);
        return -1;
    }
    ptr::write_bytes(dev as *mut u8, 0, core::mem::size_of::<BlockDevice>());
    ahci_format_name((*d).name.as_mut_ptr(), index);
    (*dev).name = (*d).name.as_ptr() as *const u8;
    (*dev).sector_count = (*d).sector_count;
    (*dev).sector_size = (*d).sector_size;
    (*dev).dev_data = d as *mut c_void;
    (*dev).read = Some(ahci_read_sectors);
    (*dev).write = if (*d).flush_supported { Some(ahci_write_sectors) } else { None };
    (*dev).flush = if (*d).flush_supported { Some(ahci_flush_device) } else { None };
    (*dev).next = ptr::null_mut();
    if blockdev_register(dev) != 0 {
        ahci_serial(b"AHCI: blockdev registration failed for \0".as_ptr() as *const u8);
        ahci_serial((*d).name.as_ptr() as *const u8);
        ahci_serial(b"\n\0".as_ptr() as *const u8);
        kfree(dev as *mut c_void);
        return -1;
    }
    ahci_serial(b"AHCI: registered \0".as_ptr() as *const u8);
    ahci_serial((*d).name.as_ptr() as *const u8);
    ahci_serial(b" (port \0".as_ptr() as *const u8);
    ahci_serial_hex32((*d).port);
    ahci_serial(b", sectors=\0".as_ptr() as *const u8);
    ahci_serial_hex64((*d).sector_count);
    ahci_serial(b", sector_size=\0".as_ptr() as *const u8);
    ahci_serial_hex32((*d).sector_size);
    ahci_serial(b", capacity_bytes=\0".as_ptr() as *const u8);
    ahci_serial_hex64((*d).sector_count * (*d).sector_size);
    ahci_serial(b")\n\0".as_ptr() as *const u8);
    if (*d).flush_supported {
        ahci_serial(b"AHCI: write and cache-flush support enabled for \0".as_ptr() as *const u8);
        ahci_serial((*d).name.as_ptr() as *const u8);
        ahci_serial(b"\n\0".as_ptr() as *const u8);
    } else {
        ahci_serial(b"AHCI: \0".as_ptr() as *const u8);
        ahci_serial((*d).name.as_ptr() as *const u8);
        ahci_serial(b" is read-only (no ATA flush command)\n\0".as_ptr() as *const u8);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn ahci_init() {
    use crate::mm::vmm::{vm_is_initialized, vm_get_active_pml4};
    use crate::mm::heap::heap_is_initialized;
    if !vm_is_initialized() || !heap_is_initialized() {
        ahci_serial(b"AHCI: init skipped (VMM/heap not ready)\n\0".as_ptr() as *const u8);
        return;
    }

    let mut bus: u8 = 0;
    let mut device: u8 = 0;
    let mut function: u8 = 0;
    if pci_find_by_class(0x01, 0x06, 0x01, &mut bus, &mut device, &mut function) != 0 {
        ahci_serial(b"AHCI: no AHCI controller found\n\0".as_ptr() as *const u8);
        return;
    }
    ahci_serial(b"AHCI: controller at \0".as_ptr() as *const u8);
    ahci_serial_hex32(bus as u32);
    ahci_serial(b":\0".as_ptr() as *const u8);
    ahci_serial_hex32(device as u32);
    ahci_serial(b".\0".as_ptr() as *const u8);
    ahci_serial_hex32(function as u32);
    ahci_serial(b"\n\0".as_ptr() as *const u8);

    let class_info = pci_config_read_dword(bus, device, function, 0x08);
    ahci_serial(b"AHCI: PCI class/subclass/prog-if=\0".as_ptr() as *const u8);
    ahci_serial_hex32((class_info >> 8) & 0xFFFFFF);
    ahci_serial(b"\n\0".as_ptr() as *const u8);

    let mut bar_addr = 0u64;
    let mut bar_size = 0u64;
    let mut bar_found = -1i32;
    let mut i = 0i32;
    while i < 6 {
        if pci_bar_info(bus, device, function, i as u8, &mut bar_addr, &mut bar_size) == 0
            && bar_size >= 0x1000
        {
            bar_found = i;
            break;
        }
        i += 1;
    }
    if bar_found < 0 {
        ahci_serial(b"AHCI: no usable memory BAR\n\0".as_ptr() as *const u8);
        return;
    }
    ahci_serial(b"AHCI: BAR\0".as_ptr() as *const u8);
    ahci_serial_hex32(bar_found as u32);
    ahci_serial(b" phys=\0".as_ptr() as *const u8);
    ahci_serial_hex64(bar_addr);
    ahci_serial(b" size=\0".as_ptr() as *const u8);
    ahci_serial_hex64(bar_size);
    ahci_serial(b"\n\0".as_ptr() as *const u8);

    let cmd = pci_config_read_dword(bus, device, function, 0x04);
    pci_config_write_dword(bus, device, function, 0x04,
                           cmd | PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER);

    if (bar_addr & (PAGE_SIZE - 1)) != 0
        || bar_size > u64::MAX - (PAGE_SIZE - 1)
    {
        ahci_serial(b"AHCI: HBA BAR is not safely page-mappable\n\0".as_ptr() as *const u8);
        return;
    }
    let map_size = (bar_size + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let mut mapped = 0u64;
    let mut off = 0u64;
    while off < map_size {
        if !vm_map_page(AHCI_MMIO_VIRT + off, bar_addr + off,
                        PAGE_PRESENT | PAGE_WRITABLE
                        | PAGE_CACHE_DISABLE | PAGE_WRITE_THROUGH)
        {
            while mapped > 0 {
                mapped -= PAGE_SIZE;
                let _ = vm_unmap_page(AHCI_MMIO_VIRT + mapped);
            }
            ahci_serial(b"AHCI: failed to map HBA MMIO\n\0".as_ptr() as *const u8);
            return;
        }
        mapped += PAGE_SIZE;
        off += PAGE_SIZE;
    }
    let hba = AHCI_MMIO_VIRT as *mut u32;

    ahci_write32(hba, AHCI_HBA_GHC, AHCI_GHC_AE);
    ahci_write32(hba, AHCI_HBA_GHC, AHCI_GHC_HR | AHCI_GHC_AE);
    let mut reset_done = false;
    let mut i = 0u64;
    while i < AHCI_TIMEOUT_LOOPS {
        if ahci_read32(hba, AHCI_HBA_GHC) & AHCI_GHC_HR == 0 {
            reset_done = true;
            break;
        }
        io_wait();
        i += 1;
    }
    if !reset_done {
        ahci_serial(b"AHCI: controller reset timed out\n\0".as_ptr() as *const u8);
        return;
    }
    ahci_write32(hba, AHCI_HBA_GHC, AHCI_GHC_AE);

    let cap = ahci_read32(hba, AHCI_HBA_CAP);
    let pi = ahci_read32(hba, AHCI_HBA_PI);
    let vs = ahci_read32(hba, AHCI_HBA_VS);
    ahci_serial(b"AHCI: CAP=\0".as_ptr() as *const u8);
    ahci_serial_hex32(cap);
    ahci_serial(b" PI=\0".as_ptr() as *const u8);
    ahci_serial_hex32(pi);
    ahci_serial(b" VS=\0".as_ptr() as *const u8);
    ahci_serial_hex32(vs);
    ahci_serial(b"\n\0".as_ptr() as *const u8);
    if (cap & 1 << 31) == 0 {
        ahci_serial(b"AHCI: controller lacks 64-bit DMA; refusing unsafe buffers\n\0".as_ptr() as *const u8);
        return;
    }

    let mut port_count = (cap & 0x1F) + 1;
    if port_count > AHCI_MAX_PORTS { port_count = AHCI_MAX_PORTS; }

    let mut disk_index = 0u32;
    let mut p = 0u32;
    while p < port_count && disk_index < AHCI_MAX_DISKS {
        if (pi & (1 << p)) == 0 { p += 1; continue; }
        let port_end = AHCI_HBA_PORTS + p * AHCI_PORT_STRIDE + AHCI_PORT_STRIDE;
        if port_end > bar_size {
            ahci_serial(b"AHCI: port registers exceed BAR size; skipping port \0".as_ptr() as *const u8);
            ahci_serial_hex32(p);
            ahci_serial(b"\n\0".as_ptr() as *const u8);
            p += 1;
            continue;
        }
        let port = ahci_port_base(hba, p);
        let ssts = ahci_read32(port, AHCI_P_SSTS);
        if (ssts & AHCI_SSTS_DET_MASK) != AHCI_SSTS_DET_DEV {
            ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
            ahci_serial_hex32(p);
            ahci_serial(b" empty\n\0".as_ptr() as *const u8);
            p += 1;
            continue;
        }
        let d = kmalloc(core::mem::size_of::<AhciDev>()) as *mut AhciDev;
        if d.is_null() {
            ahci_serial(b"AHCI: out of memory for port context\n\0".as_ptr() as *const u8);
            p += 1;
            continue;
        }
        ptr::write_bytes(d as *mut u8, 0, core::mem::size_of::<AhciDev>());
        (*d).hba = hba;
        (*d).port = p;

        if ahci_configure_port(d) != 0 {
            ahci_serial(b"AHCI: DMA allocation failed for port \0".as_ptr() as *const u8);
            ahci_serial_hex32(p);
            ahci_serial(b"\n\0".as_ptr() as *const u8);
            kfree(d as *mut c_void);
            p += 1;
            continue;
        }
        let sig = ahci_read32(port, AHCI_P_SIG);
        if sig != AHCI_SIG_DISK {
            ahci_serial(b"AHCI: port \0".as_ptr() as *const u8);
            ahci_serial_hex32(p);
            ahci_serial(b" signature \0".as_ptr() as *const u8);
            ahci_serial_hex32(sig);
            ahci_serial(b" not an ATA disk; skipping\n\0".as_ptr() as *const u8);
            ahci_cleanup_port(d);
            kfree(d as *mut c_void);
            p += 1;
            continue;
        }
        if ahci_identify(d) != 0 {
            ahci_serial(b"AHCI: IDENTIFY failed on port \0".as_ptr() as *const u8);
            ahci_serial_hex32(p);
            ahci_serial(b"\n\0".as_ptr() as *const u8);
            ahci_cleanup_port(d);
            kfree(d as *mut c_void);
            p += 1;
            continue;
        }
        if (*d).sector_size != BLOCKDEV_SECTOR_SIZE {
            ahci_serial(b"AHCI: unsupported logical sector size \0".as_ptr() as *const u8);
            ahci_serial_hex32((*d).sector_size);
            ahci_serial(b" (requires 512 bytes)\n\0".as_ptr() as *const u8);
            ahci_cleanup_port(d);
            kfree(d as *mut c_void);
            p += 1;
            continue;
        }
        if ahci_register_disk(d, disk_index) != 0 {
            ahci_cleanup_port(d);
            kfree(d as *mut c_void);
            p += 1;
            continue;
        }
        disk_index += 1;
        p += 1;
    }
    if disk_index == 0 {
        ahci_serial(b"AHCI: controller found but no supported SATA disks registered\n\0".as_ptr() as *const u8);
    }
}
