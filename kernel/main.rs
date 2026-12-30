//! Kernel entry point + boot glue. Rust port of `c/kernel/main.c`.
//! `_start` (linker ENTRY) runs Limine-independent init then `halt`.

use core::ffi::c_char;
use core::ffi::c_void;
use core::ptr;

use crate::arch::gdt::arch_cpu_init;
use crate::arch::idt::idt_init;
use crate::drivers::blockdev::{
    blockdev_flush, blockdev_get, blockdev_get_by_index, blockdev_get_count, blockdev_init,
    blockdev_read_sectors, blockdev_sector_count, blockdev_sector_size, blockdev_write_sectors,
    BlockDevice, BLOCKDEV_SECTOR_SIZE,
};
use crate::fs::clonkfs::{clonkfs_health, clonkfs_mount, clonkfs_ops, ClonkfsFs, ClonkfsHealth};
use crate::fs::fat32::{fat32_mount, fat32_ops, Fat32Fs, VFS_TYPE_DIR, VfsFsOps};
use crate::fs::vfs::{vfs_close, vfs_do_mount, vfs_init, vfs_open, vfs_readdir, vfs_read, VFS_NAME_MAX};
use crate::io::keyboard::{keyboard_process_pending, keyboard_take_user_respawn_request, keyboard_wait_for_event};
use crate::io::tty::{tty_init, tty_switch};
use crate::io::vt::{vt_backspace_active, vt_clear_active, vt_init, vt_putc_active};
use crate::kpanic::LimineFramebuffer;
use crate::kpanic::LimineFramebufferRequest;
use crate::mm::heap::{heap_init, kfree, kmalloc};
use crate::mm::mem::memcmp;
use crate::mm::pmm::{pmm_get_free_pages, pmm_get_total_pages, pmm_get_used_pages, pmm_init, pmm_self_test};
use crate::mm::vmm::{vm_init, vm_is_mapped, vm_map_page, vm_self_test, PAGE_PRESENT, PAGE_WRITABLE};
use crate::support::string::strlen;
use crate::support::time::time_init;
use crate::task::elf::elf_self_test;
use crate::task::usermode::{usermode_run_init, LimineFile, LimineModuleRequest, LimineModuleResponse};

pub const CLONK_VT_KERNEL: u32 = 0;
pub const CLONK_VT_USER: u32 = 1;

const LIMINE_COMMON_MAGIC: [u64; 2] = [0xc7b1dd30df4c8b88, 0x0a82e883a194f07b];
const LIMINE_FRAMEBUFFER_REQUEST_ID: [u64; 4] = [LIMINE_COMMON_MAGIC[0], LIMINE_COMMON_MAGIC[1], 0x9d5827dcd881dd75, 0xa3148604f6fab11b];
const LIMINE_MEMMAP_REQUEST_ID: [u64; 4] = [LIMINE_COMMON_MAGIC[0], LIMINE_COMMON_MAGIC[1], 0x67cf3d9d378a806f, 0xe304acdfc50c3c62];
const LIMINE_HHDM_REQUEST_ID: [u64; 4] = [LIMINE_COMMON_MAGIC[0], LIMINE_COMMON_MAGIC[1], 0x48dcf1cb8ad2b852, 0x63984e959a98244b];
const LIMINE_EXECUTABLE_ADDRESS_REQUEST_ID: [u64; 4] = [LIMINE_COMMON_MAGIC[0], LIMINE_COMMON_MAGIC[1], 0x71ba76863cc55f63, 0xb2644a48c516a487];
const LIMINE_MODULE_REQUEST_ID: [u64; 4] = [LIMINE_COMMON_MAGIC[0], LIMINE_COMMON_MAGIC[1], 0x3e7e279702be32af, 0xca1c4f3bd1280cee];
const LIMINE_DATE_AT_BOOT_REQUEST_ID: [u64; 4] = [LIMINE_COMMON_MAGIC[0], LIMINE_COMMON_MAGIC[1], 0x502746e184c088aa, 0xfbc5ec83e6327893];

#[repr(C)]
pub struct LimineRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut c_void,
}

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut limine_base_revision: [u64; 3] = [0xf9562b2d5c95a6c8, 0x6a7b384944536bdc, 0];

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut framebuffer_request: LimineFramebufferRequest = LimineFramebufferRequest {
    id: LIMINE_FRAMEBUFFER_REQUEST_ID,
    revision: 0,
    response: ptr::null_mut(),
};

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut limine_memmap_request: LimineRequest = LimineRequest { id: LIMINE_MEMMAP_REQUEST_ID, revision: 0, response: ptr::null_mut() };

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut limine_hhdm_request: LimineRequest = LimineRequest { id: LIMINE_HHDM_REQUEST_ID, revision: 0, response: ptr::null_mut() };

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut limine_executable_address_request: LimineRequest = LimineRequest { id: LIMINE_EXECUTABLE_ADDRESS_REQUEST_ID, revision: 0, response: ptr::null_mut() };

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut limine_module_request: LimineModuleRequest = LimineModuleRequest {
    id: LIMINE_MODULE_REQUEST_ID,
    revision: 0,
    response: ptr::null_mut(),
    internal_module_count: 0,
    internal_modules: ptr::null_mut(),
};

#[no_mangle]
#[used]
#[link_section = ".requests"]
pub static mut limine_date_at_boot_request: LimineRequest = LimineRequest { id: LIMINE_DATE_AT_BOOT_REQUEST_ID, revision: 0, response: ptr::null_mut() };

// ---------- output ----------

unsafe fn serial_putc(c: u8) {
    core::arch::asm!("out dx, al", in("dx") 0x3F8u16, in("al") c, options(nomem, nostack, preserves_flags));
}

unsafe fn serial_write(s: *const c_char) {
    let mut p = s as *const u8;
    while !p.is_null() && *p != 0 {
        serial_putc(*p);
        p = p.add(1);
    }
}

unsafe fn serial_write_bytes(s: &[u8]) {
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        serial_putc(s[i]);
        i += 1;
    }
}

unsafe fn serial_hex64(v: u64) {
    let d = b"0123456789ABCDEF";
    serial_write_bytes(b"0x");
    let mut i: i32 = 15;
    while i >= 0 {
        serial_putc(d[((v >> (i * 4)) & 0xF) as usize]);
        i -= 1;
    }
}

unsafe fn serial_dec(v: u64) {
    let mut tmp = [0u8; 32];
    let mut n: usize = 0;
    if v == 0 {
        serial_putc(b'0');
        return;
    }
    let mut v = v;
    while v != 0 && n < 31 {
        tmp[n] = b'0' + ((v % 10) as u8);
        n += 1;
        v /= 10;
    }
    while n > 0 {
        n -= 1;
        serial_putc(tmp[n]);
    }
}

#[no_mangle]
pub unsafe extern "C" fn kputc(c: c_char, fg_color: u32) {
    vt_putc_active(c, fg_color);
}

#[no_mangle]
pub unsafe extern "C" fn kprint(s: *const c_char, fg_color: u32) {
    let mut p = s as *const u8;
    while !p.is_null() && *p != 0 {
        kputc(*p as c_char, fg_color);
        p = p.add(1);
    }
}

#[no_mangle]
pub unsafe extern "C" fn kbackspace() {
    vt_backspace_active();
}

#[no_mangle]
pub unsafe extern "C" fn kclear() {
    vt_clear_active();
}

unsafe fn kp(s: &[u8], fg_color: u32) {
    kprint(s.as_ptr() as *const c_char, fg_color);
}

// ---------- storage / mounting ----------

unsafe fn string_equals(left: *const c_char, right: *const c_char) -> bool {
    if left.is_null() || right.is_null() {
        return false;
    }
    let mut l = left as *const u8;
    let mut r = right as *const u8;
    while *l != 0 && *r != 0 && *l == *r {
        l = l.add(1);
        r = r.add(1);
    }
    *l == 0 && *r == 0
}

unsafe fn path_ends_with(path: *const c_char, suffix: *const c_char) -> bool {
    if path.is_null() || suffix.is_null() {
        return false;
    }
    let mut path_length: usize = 0;
    let mut suffix_length: usize = 0;
    while *path.add(path_length) != 0 {
        path_length += 1;
    }
    while *suffix.add(suffix_length) != 0 {
        suffix_length += 1;
    }
    if suffix_length > path_length {
        return false;
    }
    let offset = path_length - suffix_length;
    let mut i = 0usize;
    while i < suffix_length {
        if *path.add(offset + i) != *suffix.add(i) {
            return false;
        }
        i += 1;
    }
    true
}

unsafe fn module_string_matches(module: *const LimineFile, expected: &[u8]) -> bool {
    if module.is_null() {
        return false;
    }
    if !(*module).string.is_null() && string_equals((*module).string, expected.as_ptr() as *const c_char) {
        return true;
    }
    false
}

unsafe fn module_is_clonkfs_image(module: *const LimineFile) -> bool {
    if module.is_null() {
        return false;
    }
    if !(*module).string.is_null() && string_equals((*module).string, b"clonkfs.img\0".as_ptr() as *const c_char) {
        return true;
    }
    if !(*module).path.is_null()
        && (path_ends_with((*module).path, b"clonkfs.img\0".as_ptr() as *const c_char)
            || path_ends_with((*module).path, b"clonkfs-root.flag\0".as_ptr() as *const c_char)
            || path_ends_with((*module).path, b"clonkfs-root.img\0".as_ptr() as *const c_char))
    {
        return true;
    }
    if !(*module).string.is_null()
        && (string_equals((*module).string, b"clonkfs-root.img\0".as_ptr() as *const c_char)
            || string_equals((*module).string, b"clonkfs-root.flag\0".as_ptr() as *const c_char)
            || string_equals((*module).string, b"clonkfs.img\0".as_ptr() as *const c_char))
    {
        return true;
    }
    false
}

unsafe fn modules() -> *mut LimineModuleResponse {
    let req = ptr::addr_of!(limine_module_request);
    if req.is_null() || (*req).response.is_null() {
        return ptr::null_mut();
    }
    (*req).response
}

unsafe fn boot_get_mode() -> u32 {
    if !modules().is_null() {
        return 0;
    }
    #[repr(C)]
    struct BootInfo { magic: u32, boot_mode: u32, addr: u64, size: u64 }
    let bi = (0xFFFF800000000000u64 + 0x6000u64) as *const BootInfo;
    if (*bi).magic == 0x434C4E4B {
        return (*bi).boot_mode;
    }
    0
}

unsafe fn boot_requests_clonkfs_root() -> bool {
    let mut saw_clonkfs_root = false;
    let mut saw_fat32_root = false;
    if !modules().is_null() {
        let ms = modules();
        let count = (*ms).module_count;
        let mut i = 0u64;
        while i < count {
            let module = *(*ms).modules.add(i as usize);
            if !module.is_null() {
                if module_string_matches(module, b"clonk.root=clonkfs\0")
                    || module_string_matches(module, b"clonkfs-root.flag\0")
                    || module_is_clonkfs_image(module)
                {
                    saw_clonkfs_root = true;
                }
                if module_string_matches(module, b"clonk.root=fat32\0")
                    || path_ends_with((*module).path, b"fat32-root.flag\0".as_ptr() as *const c_char)
                    || string_equals((*module).string, b"clonk.root=fat32\0".as_ptr() as *const c_char)
                {
                    saw_fat32_root = true;
                }
            }
            i += 1;
        }
    } else {
        #[repr(C)]
        struct BootInfo { magic: u32, boot_mode: u32, addr: u64, size: u64 }
        let bi = (0xFFFF800000000000u64 + 0x6000u64) as *const BootInfo;
        if (*bi).magic == 0x434C4E4B && (*bi).size > 0 && (*bi).boot_mode == 0 {
            return true;
        }
    }
    if saw_clonkfs_root && !saw_fat32_root {
        return true;
    }
    if saw_fat32_root && !saw_clonkfs_root {
        return false;
    }
    false
}

static mut CLONKFS_ROOT: ClonkfsFs = ClonkfsFs {
    dev: ptr::null_mut(),
    sb: unsafe { core::mem::zeroed() },
    inode_bitmap: ptr::null_mut(),
    data_bitmap: ptr::null_mut(),
    valid: 0,
    checksum_ok: 0,
    bitmap_repairs: 0,
};
static mut BOOT_FAT32: Fat32Fs = unsafe { core::mem::zeroed() };

unsafe fn mount_clonkfs_root(dev: *mut BlockDevice) -> bool {
    if dev.is_null() || (*dev).read.is_none() || (*dev).sector_size != BLOCKDEV_SECTOR_SIZE {
        return false;
    }
    let root = core::ptr::addr_of_mut!(CLONKFS_ROOT);
    if clonkfs_mount(dev, root) != 0 {
        serial_write_bytes(b"ROOTFS: ClonkFS mount failed\n");
        return false;
    }
    if vfs_do_mount(b"/\0".as_ptr() as *const c_char, b"clonkfs\0".as_ptr() as *const c_char, dev, ptr::addr_of!(clonkfs_ops) as *mut VfsFsOps, root as *mut c_void) != 0 {
        serial_write_bytes(b"ROOTFS: ClonkFS root mount failed\n");
        return false;
    }
    serial_write_bytes(b"ROOTFS: ClonkFS mounted at /\n");
    let mut health: ClonkfsHealth = core::mem::zeroed();
    if clonkfs_health(&mut health as *mut ClonkfsHealth) == 0 {
        serial_write_bytes(b"ROOTFS: ClonkFS fsck checksum=");
        serial_write_bytes(if health.checksum_ok != 0 { b"ok" } else { b"BAD" });
        serial_write_bytes(b" repairs=");
        serial_dec(health.bitmap_repairs as u64);
        serial_write_bytes(b" free_blocks=");
        serial_dec(health.free_blocks as u64);
        serial_write_bytes(b"/");
        serial_dec(health.total_blocks as u64);
        serial_write_bytes(b" free_inodes=");
        serial_dec(health.free_inodes as u64);
        serial_write_bytes(b"/");
        serial_dec(health.inode_count as u64);
        serial_write_bytes(b"\n");
    }
    kp(b"ClonkFS mounted at /\n\0", 0x00FF00);
    true
}

unsafe fn mount_fat32_root(dev: *mut BlockDevice) -> bool {
    if dev.is_null() || (*dev).read.is_none() || (*dev).sector_size != BLOCKDEV_SECTOR_SIZE {
        return false;
    }
    if fat32_mount(dev, core::ptr::addr_of_mut!(BOOT_FAT32)) != 0 {
        serial_write_bytes(b"ROOTFS: FAT32 mount failed\n");
        return false;
    }
    if vfs_do_mount(b"/\0".as_ptr() as *const c_char, b"fat32\0".as_ptr() as *const c_char, dev, ptr::addr_of!(fat32_ops) as *mut VfsFsOps, core::ptr::addr_of_mut!(BOOT_FAT32) as *mut c_void) != 0 {
        serial_write_bytes(b"ROOTFS: FAT32 root VFS mount failed\n");
        return false;
    }
    serial_write_bytes(b"ROOTFS: FAT32 mounted at /\n");
    kp(b"FAT32 mounted at /\n\0", 0x00FF00);
    true
}

unsafe fn sata_fat32_verify() {
    let sata = blockdev_get(b"sata0\0".as_ptr() as *const c_char);
    if sata.is_null() {
        serial_write_bytes(b"APP: no sata0 block device\n");
        return;
    }
    serial_write_bytes(b"APP: sata0 sectors=");
    serial_dec(blockdev_sector_count(sata));
    serial_write_bytes(b" size=");
    serial_dec(blockdev_sector_size(sata) as u64);
    serial_write_bytes(b"\n");
    let fs = kmalloc(core::mem::size_of::<Fat32Fs>()) as *mut Fat32Fs;
    if fs.is_null() {
        serial_write_bytes(b"APP: out of memory for FAT32 fs\n");
        return;
    }
    if fat32_mount(sata, fs) != 0 {
        serial_write_bytes(b"APP: FAT32 mount on sata0 failed\n");
        kfree(fs as *mut c_void);
        return;
    }
    if vfs_do_mount(b"/sata\0".as_ptr() as *const c_char, b"fat32\0".as_ptr() as *const c_char, sata, ptr::addr_of!(fat32_ops) as *mut VfsFsOps, fs as *mut c_void) != 0 {
        serial_write_bytes(b"APP: VFS mount of sata0 at /sata failed\n");
        kfree(fs as *mut c_void);
        return;
    }
    serial_write_bytes(b"APP: FAT32 mounted at /sata from sata0\n");
    let mut name = [0u8; VFS_NAME_MAX];
    let mut file_type: u32 = 0;
    let mut idx = 0i32;
    while vfs_readdir(b"/sata\0".as_ptr() as *const c_char, idx, name.as_mut_ptr() as *mut c_char, name.len(), &mut file_type) == 0 {
        serial_write_bytes(b"APP: /sata/");
        serial_write(name.as_ptr() as *const c_char);
        if file_type == VFS_TYPE_DIR {
            serial_write_bytes(b"/\n");
        } else {
            serial_write_bytes(b"\n");
        }
        idx += 1;
    }
    let mut f = core::mem::zeroed::<crate::fs::fat32::VfsFile>();
    if vfs_open(b"/sata/hello.txt\0".as_ptr() as *const c_char, &mut f as *mut _) == 0 {
        let mut buf = [0u8; 512];
        let mut got: u64 = 0;
        if vfs_read(&mut f as *mut _, 0, (buf.len() - 1) as u64, buf.as_mut_ptr() as *mut c_void, &mut got) == 0 && got > 0 {
            buf[got as usize] = 0;
            serial_write_bytes(b"APP: /sata/hello.txt: ");
            serial_write(buf.as_ptr() as *const c_char);
            serial_write_bytes(b"\n");
        }
        vfs_close(&mut f as *mut _);
    } else {
        serial_write_bytes(b"APP: could not open /sata/hello.txt\n");
    }
}

unsafe fn boot_requests_ahci_root() -> bool {
    if modules().is_null() || (*modules()).modules.is_null() {
        return false;
    }
    let ms = modules();
    let count = (*ms).module_count;
    let mut i = 0u64;
    while i < count {
        let module = *(*ms).modules.add(i as usize);
        if !module.is_null() {
            if string_equals((*module).string, b"clonk.storage=ahci\0".as_ptr() as *const c_char)
                || path_ends_with((*module).path, b"ahci-root.flag\0".as_ptr() as *const c_char)
            {
                serial_write_bytes(b"BOOT: AHCI root test marker detected\n");
                return true;
            }
        }
        i += 1;
    }
    serial_write_bytes(b"BOOT: AHCI root test marker not present\n");
    false
}

unsafe fn boot_requests_ahci_clonkfs_root() -> bool {
    if modules().is_null() || (*modules()).modules.is_null() {
        return false;
    }
    let ms = modules();
    let count = (*ms).module_count;
    let mut i = 0u64;
    while i < count {
        let module = *(*ms).modules.add(i as usize);
        if !module.is_null() {
            if string_equals((*module).string, b"clonk.storage=ahci-clonkfs\0".as_ptr() as *const c_char)
                || path_ends_with((*module).path, b"clonkfs-ahci-root.flag\0".as_ptr() as *const c_char)
            {
                serial_write_bytes(b"BOOT: AHCI ClonkFS root marker detected\n");
                return true;
            }
        }
        i += 1;
    }
    false
}

unsafe fn ahci_read_self_test(dev: *mut BlockDevice) -> bool {
    let mut first_two = [0u8; BLOCKDEV_SECTOR_SIZE as usize * 2];
    let mut last = [0u8; BLOCKDEV_SECTOR_SIZE as usize];
    let mut invalid = [0u8; BLOCKDEV_SECTOR_SIZE as usize];
    if dev.is_null() || (*dev).sector_size != BLOCKDEV_SECTOR_SIZE || (*dev).sector_count < 2 {
        serial_write_bytes(b"AHCI TEST: unsupported disk geometry\n");
        return false;
    }
    let ss = BLOCKDEV_SECTOR_SIZE as usize;
    if blockdev_read_sectors(dev, 0, 2, first_two.as_mut_ptr()) != 0
        || first_two[3] != b'C' || first_two[4] != b'L' || first_two[5] != b'O' || first_two[6] != b'N'
        || first_two[7] != b'K' || first_two[8] != b'F' || first_two[9] != b'S' || first_two[10] != b'3'
        || first_two[510] != 0x55 || first_two[511] != 0xAA
        || first_two[ss] != 0x52 || first_two[ss + 1] != 0x52 || first_two[ss + 2] != 0x61 || first_two[ss + 3] != 0x41
    {
        serial_write_bytes(b"AHCI TEST: beginning/multi-sector read FAILED\n");
        return false;
    }
    serial_write_bytes(b"AHCI TEST: LBA 0 count 2 data verified\n");
    if blockdev_read_sectors(dev, (*dev).sector_count - 1, 1, last.as_mut_ptr()) != 0
        || last[0] != b'C' || last[1] != b'L' || last[2] != b'O' || last[3] != b'N' || last[4] != b'K'
        || last[5] != b'-' || last[6] != b'A' || last[7] != b'H' || last[8] != b'C' || last[9] != b'I'
        || last[10] != b'-' || last[11] != b'E' || last[12] != b'N' || last[13] != b'D'
    {
        serial_write_bytes(b"AHCI TEST: last-sector read FAILED\n");
        return false;
    }
    serial_write_bytes(b"AHCI TEST: final LBA data verified\n");
    if blockdev_read_sectors(dev, (*dev).sector_count, 1, invalid.as_mut_ptr()) == 0 {
        serial_write_bytes(b"AHCI TEST: out-of-range read was incorrectly accepted\n");
        return false;
    }
    serial_write_bytes(b"AHCI TEST: out-of-range read rejected\n");
    serial_write_bytes(b"AHCI TEST: all read checks passed\n");
    true
}

unsafe fn ahci_write_self_test(dev: *mut BlockDevice) -> bool {
    const TEST_LBA: u64 = 8;
    const TEST_SECTORS: u32 = 2;
    let total = BLOCKDEV_SECTOR_SIZE as usize * TEST_SECTORS as usize;
    let mut original = [0u8; BLOCKDEV_SECTOR_SIZE as usize * 2];
    let mut pattern = [0u8; BLOCKDEV_SECTOR_SIZE as usize * 2];
    let mut verify = [0u8; BLOCKDEV_SECTOR_SIZE as usize * 2];
    let _ = total;
    if dev.is_null() || (*dev).write.is_none() || (*dev).flush.is_none() || (*dev).sector_count <= TEST_LBA + TEST_SECTORS as u64 {
        serial_write_bytes(b"AHCI TEST: device is not safely writable\n");
        return false;
    }
    if blockdev_read_sectors(dev, TEST_LBA, TEST_SECTORS, original.as_mut_ptr()) != 0 {
        serial_write_bytes(b"AHCI TEST: could not save reserved test sectors\n");
        return false;
    }
    let mut i = 0usize;
    while i < pattern.len() {
        pattern[i] = ((i * 37 + 11) & 0xFF) as u8;
        i += 1;
    }
    let mut passed = false;
    let single_len = BLOCKDEV_SECTOR_SIZE as usize;
    'restore: {
        if blockdev_write_sectors(dev, TEST_LBA, 1, pattern.as_ptr()) != 0
            || blockdev_read_sectors(dev, TEST_LBA, 1, verify.as_mut_ptr()) != 0
            || memcmp(pattern.as_ptr() as *const c_void, verify.as_ptr() as *const c_void, single_len) != 0
            || blockdev_flush(dev) != 0
        {
            serial_write_bytes(b"AHCI TEST: single-sector write/readback FAILED\n");
            break 'restore;
        }
        serial_write_bytes(b"AHCI TEST: single-sector write/readback verified\n");
        if blockdev_write_sectors(dev, TEST_LBA, TEST_SECTORS, pattern.as_ptr()) != 0
            || blockdev_read_sectors(dev, TEST_LBA, TEST_SECTORS, verify.as_mut_ptr()) != 0
            || memcmp(pattern.as_ptr() as *const c_void, verify.as_ptr() as *const c_void, pattern.len()) != 0
            || blockdev_flush(dev) != 0
        {
            serial_write_bytes(b"AHCI TEST: multi-sector write/readback FAILED\n");
            break 'restore;
        }
        serial_write_bytes(b"AHCI TEST: multi-sector write/readback verified\n");
        if blockdev_write_sectors(dev, (*dev).sector_count - 1, 2, pattern.as_ptr()) == 0
            || blockdev_write_sectors(dev, (*dev).sector_count, 1, pattern.as_ptr()) == 0
        {
            serial_write_bytes(b"AHCI TEST: out-of-range write was accepted\n");
            break 'restore;
        }
        serial_write_bytes(b"AHCI TEST: out-of-range writes rejected\n");
        passed = true;
    }
    // restore
    if blockdev_write_sectors(dev, TEST_LBA, TEST_SECTORS, original.as_ptr()) != 0
        || blockdev_flush(dev) != 0
        || blockdev_read_sectors(dev, TEST_LBA, TEST_SECTORS, verify.as_mut_ptr()) != 0
        || memcmp(original.as_ptr() as *const c_void, verify.as_ptr() as *const c_void, original.len()) != 0
    {
        serial_write_bytes(b"AHCI TEST: failed to restore reserved test sectors\n");
        return false;
    }
    serial_write_bytes(b"AHCI TEST: reserved sectors restored and flushed\n");
    passed
}

unsafe fn initialize_storage(ahci_root: bool, ahci_clonkfs: bool) -> bool {
    if vfs_init() != 0 {
        serial_write_bytes(b"STORAGE: VFS initialization failed\n");
        kp(b"VFS initialization failed.\n\0", 0xFF0000);
        return false;
    }
    blockdev_init();
    let mut dev: *mut BlockDevice = ptr::null_mut();
    if ahci_root {
        serial_write_bytes(b"STORAGE: AHCI test mode requested; selecting sata0\n");
        dev = blockdev_get(b"sata0\0".as_ptr() as *const c_char);
        if dev.is_null() {
            serial_write_bytes(b"STORAGE: AHCI root requested but sata0 is unavailable\n");
            kp(b"AHCI root requested but no SATA disk was detected.\n\0", 0xFF0000);
            return false;
        }
        if (*dev).write.is_none() || (*dev).flush.is_none() {
            serial_write_bytes(b"STORAGE: AHCI root disk lacks write/flush support\n");
            kp(b"AHCI test disk is not safely writable.\n\0", 0xFF0000);
            return false;
        }
        if ahci_clonkfs {
            let mut superblock = [0u8; BLOCKDEV_SECTOR_SIZE as usize];
            if blockdev_read_sectors(dev, 0, 1, superblock.as_mut_ptr()) != 0
                || memcmp(superblock.as_ptr() as *const c_void, b"CLONKFS\0".as_ptr() as *const c_void, 8) != 0
            {
                serial_write_bytes(b"STORAGE: AHCI ClonkFS superblock magic missing\n");
                kp(b"AHCI disk is not a ClonkFS volume.\n\0", 0xFF0000);
                return false;
            }
            if !mount_clonkfs_root(dev) {
                serial_write_bytes(b"STORAGE: AHCI ClonkFS root mount failed\n");
                return false;
            }
            serial_write_bytes(b"STORAGE: AHCI sata0 ClonkFS mounted as persistent root /\n");
            return true;
        }
        if !ahci_read_self_test(dev) {
            serial_write_bytes(b"STORAGE: AHCI read validation failed; refusing fallback\n");
            return false;
        }
        if !ahci_write_self_test(dev) {
            serial_write_bytes(b"STORAGE: AHCI write validation failed; refusing fallback\n");
            return false;
        }
        if !mount_fat32_root(dev) {
            serial_write_bytes(b"STORAGE: AHCI recovery root mount failed\n");
            return false;
        }
        serial_write_bytes(b"STORAGE: AHCI sata0 FAT32 mounted as persistent root /\n");
        kp(b"FAT32 mounted at /\n\0", 0x00FF00);
        return true;
    }

    let mut i: u64 = 0;
    while i < blockdev_get_count() {
        dev = blockdev_get_by_index(i as i32);
        if !dev.is_null() && (*dev).read.is_some() {
            if boot_requests_clonkfs_root() && mount_clonkfs_root(dev) {
                return true;
            }
            if !boot_requests_clonkfs_root() && mount_fat32_root(dev) {
                return true;
            }
        }
        i += 1;
    }

    dev = blockdev_get(b"ramdisk0\0".as_ptr() as *const c_char);
    if dev.is_null() {
        dev = blockdev_get_by_index(0);
    }
    if dev.is_null() {
        serial_write_bytes(b"STORAGE: no boot disk module found\n");
        kp(b"No boot disk module found.\n\0", 0xFF0000);
        return false;
    }
    if boot_get_mode() == 1 {
        serial_write_bytes(b"BOOT: recovery mode selected; skipping root mount\n");
        kp(b"Recovery mode: root not mounted.\n\0", 0xFFFF00);
        return true;
    }
    if boot_requests_clonkfs_root() {
        if !mount_clonkfs_root(dev) {
            serial_write_bytes(b"STORAGE: default ClonkFS root mount failed\n");
            kp(b"Default ClonkFS root mount failed.\n\0", 0xFF0000);
            return false;
        }
        return true;
    }
    if !mount_fat32_root(dev) {
        serial_write_bytes(b"STORAGE: FAT32 mount failed\n");
        kp(b"FAT32 mount failed.\n\0", 0xFF0000);
        return false;
    }
    serial_write_bytes(b"STORAGE: FAT32 mounted at /\n");
    kp(b"FAT32 mounted at /\n\0", 0x00FF00);
    true
}

// ---------- framebuffer ----------

unsafe fn clonk_map_framebuffer(framebuffer: *mut LimineFramebuffer) {
    if framebuffer.is_null() || (*framebuffer).address.is_null() {
        return;
    }
    let fb_phys = (*framebuffer).address as u64 - 0xFFFF800000000000u64;
    let fb_bytes = (*framebuffer).pitch * (*framebuffer).height;
    if fb_phys >= 0x40000000 {
        let pml4 = 0x1000usize as *mut u64;
        let pdpt_hi_phys = *pml4.add(256) & !0xFFF;
        let pdpt_hi = pdpt_hi_phys as *mut u64;
        let start = fb_phys & !0x1FFFFF;
        let end = (fb_phys + fb_bytes + 0x1FFFFF) & !0x1FFFFF;
        let mut pa = start;
        while pa < end {
            let pdpt_i = ((pa >> 30) & 0x1FF) as usize;
            let pd_i = ((pa >> 21) & 0x1FF) as usize;
            let pd: *mut u64;
            if (*pdpt_hi.add(pdpt_i) & 0x1) == 0 {
                let pd_phys: u64 = 0x5000;
                pd = pd_phys as *mut u64;
                let mut i = 0usize;
                while i < 512 {
                    *pd.add(i) = 0;
                    i += 1;
                }
                *pdpt_hi.add(pdpt_i) = pd_phys | 0x3;
            } else {
                let pd_phys = *pdpt_hi.add(pdpt_i) & !0xFFF;
                pd = pd_phys as *mut u64;
            }
            if (*pd.add(pd_i) & 0x1) == 0 {
                *pd.add(pd_i) = pa | 0x83;
            }
            pa += 0x200000;
        }
        core::arch::asm!("mov rax, cr3; mov cr3, rax", options(nostack, preserves_flags));
    }
}

// ---------- halt ----------

unsafe fn halt() -> ! {
    loop {
        keyboard_process_pending();
        if keyboard_take_user_respawn_request() {
            serial_write_bytes(b"BOOT: respawning userspace /init on tty2\n");
            tty_switch(CLONK_VT_USER);
            usermode_run_init();
            serial_write_bytes(b"BOOT: userspace /init exited; returning to tty1\n");
            tty_switch(CLONK_VT_KERNEL);
            kp(b"Clonk kernel shell on tty1. F1/F2 switch virtual consoles.\n\0", 0x00FFFF);
            kp(b"Clonk:> \0", 0x00FFFF);
        }
        keyboard_wait_for_event();
    }
}

// ---------- _start ----------

#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    serial_write_bytes(b"BOOT: _start\n");

    // Limine-independent boot: provide defaults if Limine not present.
    let fb_request = ptr::addr_of!(crate::kernel::main::framebuffer_request);
    let framebuffer: *mut LimineFramebuffer;
    let mut fallback_fb: LimineFramebuffer = core::mem::zeroed();
    if !(*fb_request).response.is_null() {
        let resp = (*fb_request).response;
        if !resp.is_null() && (*resp).framebuffer_count >= 1 {
            framebuffer = *(*resp).framebuffers.add(0);
        } else {
            framebuffer = setup_fallback_fb(&mut fallback_fb);
        }
    } else {
        framebuffer = setup_fallback_fb(&mut fallback_fb);
    }

    clonk_map_framebuffer(framebuffer);

    vt_init(framebuffer);
    tty_init();
    serial_write_bytes(b"BOOT: framebuffer OK; virtual terminals initialized\n");
    kclear();
    kp(b"CLONK CLI Interactive Shell v0.1.1\n\0", 0x00FF00);
    kp(b"Type 'help' for available commands.\n\n\0", 0xFFFFFF);

    serial_write_bytes(b"BOOT: initializing GDT and TSS\n");
    arch_cpu_init();
    serial_write_bytes(b"BOOT: initializing time source\n");
    time_init();
    serial_write_bytes(b"BOOT: initializing IDT\n");
    idt_init();
    serial_write_bytes(b"BOOT: initializing PMM\n");
    pmm_init();
    serial_write_bytes(b"BOOT: initializing VMM\n");
    vm_init();
    // map VBE framebuffer if outside identity-mapped range
    if !framebuffer.is_null() && !(*framebuffer).address.is_null() {
        let fb_phys = (*framebuffer).address as u64 - 0xFFFF800000000000u64;
        let fb_bytes = (*framebuffer).pitch * (*framebuffer).height;
        let mut off: u64 = 0;
        while off < fb_bytes + 0xFFF {
            let p = (fb_phys + off) & !0xFFF;
            let v = 0xFFFF800000000000u64 + p;
            if !vm_is_mapped(v) {
                vm_map_page(v, p, PAGE_PRESENT | PAGE_WRITABLE);
            }
            off += 0x1000;
        }
    }
    serial_write_bytes(b"BOOT: vm_init returned\n");
    crate::drivers::acpi::acpi_init();
    crate::drivers::apic::apic_init(crate::drivers::acpi::acpi_lapic_base());
    crate::drivers::apic::ioapic_init();
    crate::arch::smp::smp_start_aps();
    let pci_devices = crate::drivers::pci::pci_scan();
    serial_write_bytes(b"PCI: devices=");
    serial_dec(pci_devices as u64);
    serial_write_bytes(b"\n");
    crate::drivers::pci::pci_serial_dump();
    crate::drivers::net::net_init();
    crate::net::netstack_init();
    kp(b"PMM initialized\n\0", 0x00FF00);
    kp(b"Paging initialized\n\0", 0x00FF00);
    kp(b"pages:\0", 0xFFFFFF);
    let tp = pmm_get_total_pages();
    let fp = pmm_get_free_pages();
    let up = pmm_get_used_pages();
    print_dec_kputc(tp, 0xFFFFFF);
    kp(b" free:\0", 0xFFFFFF);
    print_dec_kputc(fp, 0xFFFFFF);
    kp(b" used:\0", 0xFFFFFF);
    print_dec_kputc(up, 0xFFFFFF);
    kp(b"\n\0", 0xFFFFFF);
    serial_write_bytes(b"BOOT: running PMM self-test\n");
    pmm_self_test();
    serial_write_bytes(b"BOOT: running VM self-test\n");
    vm_self_test();
    serial_write_bytes(b"BOOT: running ELF self-test\n");
    elf_self_test();
    serial_write_bytes(b"ELF: self-test passed\n");

    serial_write_bytes(b"BOOT: initializing heap\n");
    heap_init();
    let boot_mode = boot_get_mode();
    let ahci_clonkfs = boot_requests_ahci_clonkfs_root() || boot_mode == 3;
    let ahci_root = boot_requests_ahci_root() || ahci_clonkfs || boot_mode == 2;
    serial_write_bytes(b"BOOT: initializing storage\n");
    let storage_ready = initialize_storage(ahci_root, ahci_clonkfs);
    if ahci_root && !storage_ready {
        serial_write_bytes(b"BOOT: AHCI test mode halted without RAM-disk fallback\n");
        halt();
    }
    if !ahci_root {
        serial_write_bytes(b"BOOT: verifying SATA / FAT32\n");
        sata_fat32_verify();
    }

    { serial_write_bytes(b"BOOT: launching userspace /init on tty2\n"); }
    tty_switch(CLONK_VT_USER);
    kp(b"Userspace shell on tty2. F1/F2 switch virtual consoles.\n\0", 0x00FFFF);
    usermode_run_init();

    serial_write_bytes(b"BOOT: userspace /init exited; returning to tty1\n");
    tty_switch(CLONK_VT_KERNEL);
    serial_write_bytes(b"BOOT: ready for CLI\n");
    kp(b"Clonk kernel shell on tty1. F1/F2 switch virtual consoles.\n\0", 0x00FFFF);
    kp(b"Clonk:> \0", 0x00FFFF);

    serial_write_bytes(b"BOOT: entering halt loop\n");
    halt();
}

unsafe fn setup_fallback_fb(fallback_fb: *mut LimineFramebuffer) -> *mut LimineFramebuffer {
    let fb = &mut *fallback_fb;
    fb.address = (0xFFFF800000000000u64 + 0xB8000u64) as *mut c_void;
    fb.width = 80;
    fb.height = 25;
    fb.pitch = 160;
    fb.bpp = 16;
    fb.memory_model = 0;
    fb.red_mask_size = 0; fb.red_mask_shift = 0;
    fb.green_mask_size = 0; fb.green_mask_shift = 0;
    fb.blue_mask_size = 0; fb.blue_mask_shift = 0;
    fb.edid_size = 0; fb.edid = ptr::null_mut();
    fb.mode_count = 0; fb.modes = ptr::null_mut();
    // custom bootloader may provide VBE framebuffer via boot info
    #[repr(C)]
    struct BootInfo { magic: u32, boot_mode: u32, mod_: u64, mod_size: u64, fb_addr: u64, fb_w: u32, fb_h: u32, fb_pitch: u32, fb_bpp: u32 }
    let bi = (0xFFFF800000000000u64 + 0x6000u64) as *const BootInfo;
    if (*bi).magic == 0x434C4E4B && (*bi).fb_addr != 0 && (*bi).fb_w != 0 && (*bi).fb_h != 0 {
        fb.address = (0xFFFF800000000000u64 + (*bi).fb_addr) as *mut c_void;
        fb.width = (*bi).fb_w as u64;
        fb.height = (*bi).fb_h as u64;
        fb.pitch = (*bi).fb_pitch as u64;
        fb.bpp = (*bi).fb_bpp as u16;
        fb.memory_model = 1;
        fb.red_mask_size = 8; fb.red_mask_shift = 16;
        fb.green_mask_size = 8; fb.green_mask_shift = 8;
        fb.blue_mask_size = 8; fb.blue_mask_shift = 0;
    }
    fallback_fb
}

unsafe fn print_dec_kputc(v: u64, fg_color: u32) {
    let mut tmp = [0u8; 32];
    let mut n: usize = 0;
    let mut v = v;
    loop {
        tmp[n] = b'0' + ((v % 10) as u8);
        n += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    while n > 0 {
        n -= 1;
        kputc(tmp[n] as c_char, fg_color);
    }
}
