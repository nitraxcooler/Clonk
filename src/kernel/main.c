#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include "boot/limine.h"
#include "arch/x86_64/idt.h"
#include "arch/x86_64/gdt.h"
#include "arch/x86_64/io.h"
#include "kernel/pmm.h"
#include "kernel/vmm.h"
#include "kernel/usermode.h"
#include "kernel/elf.h"
#include "kernel/heap.h"
#include "kernel/tty.h"
#include "kernel/vt.h"
#include "kernel/time.h"
#include "kernel/blockdev.h"
#include "fs/vfs.h"
#include "fs/fat32.h"
#include "fs/clonkfs.h"
#include "drivers/keyboard/keyboard.h"
#include "lib/mem.h"

static inline void serial_putc(char c) {
    outb(0x3F8, (uint8_t)c);
}
static void serial_write(const char *s) {
    while (*s) serial_putc(*s++);
}
static void serial_hex64(uint64_t v) {
    const char *d = "0123456789ABCDEF";
    serial_write("0x");
    for (int i = 15; i >= 0; --i) serial_putc(d[(v >> (i * 4)) & 0xF]);
}
static void serial_dec(uint64_t v) {
    char tmp[32];
    int n = 0;
    if (v == 0) {
        serial_putc('0');
        return;
    }
    while (v != 0 && n < 31) {
        tmp[n++] = (char)('0' + (v % 10U));
        v /= 10U;
    }
    while (n > 0) serial_putc(tmp[--n]);
}

static void sata_fat32_verify(void) {
    block_device *sata = blockdev_get("sata0");
    if (sata == NULL) {
        serial_write("APP: no sata0 block device\n");
        return;
    }

    serial_write("APP: sata0 sectors=");
    serial_dec(blockdev_sector_count(sata));
    serial_write(" size=");
    serial_dec(blockdev_sector_size(sata));
    serial_write("\n");

    fat32_fs *fs = (fat32_fs *)kmalloc(sizeof(fat32_fs));
    if (fs == NULL) {
        serial_write("APP: out of memory for FAT32 fs\n");
        return;
    }
    if (fat32_mount(sata, fs) != 0) {
        serial_write("APP: FAT32 mount on sata0 failed\n");
        kfree(fs);
        return;
    }
    if (vfs_do_mount("/sata", "fat32", sata, &fat32_ops, fs) != 0) {
        serial_write("APP: VFS mount of sata0 at /sata failed\n");
        kfree(fs);
        return;
    }
    serial_write("APP: FAT32 mounted at /sata from sata0\n");

    char name[VFS_NAME_MAX];
    uint32_t type;
    for (int idx = 0; vfs_readdir("/sata", idx, name, (size_t)sizeof(name), &type) == 0; ++idx) {
        serial_write("APP: /sata/");
        serial_write(name);
        serial_write(type == VFS_TYPE_DIR ? "/\n" : "\n");
    }

    vfs_file f;
    if (vfs_open("/sata/hello.txt", &f) == 0) {
        char buf[512];
        uint64_t got = 0;
        if (vfs_read(&f, 0, sizeof(buf) - 1, buf, &got) == 0 && got > 0) {
            buf[got] = '\0';
            serial_write("APP: /sata/hello.txt: ");
            serial_write(buf);
            serial_write("\n");
        }
        vfs_close(&f);
    } else {
        serial_write("APP: could not open /sata/hello.txt\n");
    }
}

__attribute__((used, section(".requests")))
volatile uint64_t limine_base_revision[3] = LIMINE_BASE_REVISION(0);

__attribute__((used, section(".requests")))
volatile struct limine_framebuffer_request framebuffer_request = {
    .id = LIMINE_FRAMEBUFFER_REQUEST_ID,
    .revision = 0
};

__attribute__((used, section(".requests")))
volatile struct limine_memmap_request limine_memmap_request = {
    .id = LIMINE_MEMMAP_REQUEST_ID,
    .revision = 0
};

__attribute__((used, section(".requests")))
volatile struct limine_hhdm_request limine_hhdm_request = {
    .id = LIMINE_HHDM_REQUEST_ID,
    .revision = 0
};

__attribute__((used, section(".requests")))
volatile struct limine_executable_address_request limine_executable_address_request = {
    .id = LIMINE_EXECUTABLE_ADDRESS_REQUEST_ID,
    .revision = 0
};

__attribute__((used, section(".requests")))
volatile struct limine_module_request limine_module_request = {
    .id = LIMINE_MODULE_REQUEST_ID,
    .revision = 0
};

__attribute__((used, section(".requests")))
volatile struct limine_date_at_boot_request limine_date_at_boot_request = {
    .id = LIMINE_DATE_AT_BOOT_REQUEST_ID,
    .revision = 0
};

static fat32_fs boot_fat32;

void kputc(char c, uint32_t fg_color) {
    vt_putc_active(c, fg_color);
}

void kprint(const char *str, uint32_t fg_color) {
    while (*str) {
        kputc(*str, fg_color);
        str++;
    }
}

void kbackspace(void) {
    vt_backspace_active();
}

void kclear(void) {
    vt_clear_active();
}

static void halt(void) {
    for (;;) {
        keyboard_process_pending();
        if (keyboard_take_user_respawn_request()) {
            serial_write("BOOT: respawning userspace /init on tty2\n");
            tty_switch(CLONK_VT_USER);
            usermode_run_init();
            serial_write("BOOT: userspace /init exited; returning to tty1\n");
            tty_switch(CLONK_VT_KERNEL);
            kprint("Clonk kernel shell on tty1. F1/F2 switch virtual consoles.\n", 0x00FFFF);
            kprint("Clonk:> ", 0x00FFFF);
        }
        keyboard_wait_for_event();
    }
}

static bool string_equals(const char *left, const char *right) {
    if (left == NULL || right == NULL) return false;
    while (*left != '\0' && *right != '\0' && *left == *right) {
        ++left;
        ++right;
    }
    return *left == '\0' && *right == '\0';
}

static bool path_ends_with(const char *path, const char *suffix) {
    if (path == NULL || suffix == NULL) return false;
    size_t path_length = 0;
    size_t suffix_length = 0;
    while (path[path_length] != '\0') ++path_length;
    while (suffix[suffix_length] != '\0') ++suffix_length;
    if (suffix_length > path_length) return false;
    size_t offset = path_length - suffix_length;
    for (size_t i = 0; i < suffix_length; ++i) {
        if (path[offset + i] != suffix[i]) return false;
    }
    return true;
}

static bool module_string_matches(const struct limine_file *module, const char *expected) {
    if (module == NULL || expected == NULL) return false;
    if (module->string != NULL && string_equals(module->string, expected)) {
        return true;
    }
    return false;
}

static bool module_is_clonkfs_image(const struct limine_file *module) {
    if (module == NULL) return false;
    if (module->string != NULL && string_equals(module->string, "clonkfs.img")) {
        return true;
    }
    if (module->path != NULL &&
        (path_ends_with(module->path, "clonkfs.img") ||
         path_ends_with(module->path, "clonkfs-root.flag") ||
         path_ends_with(module->path, "clonkfs-root.img"))) {
        return true;
    }
    if (module->string != NULL &&
        (string_equals(module->string, "clonkfs-root.img") ||
         string_equals(module->string, "clonkfs-root.flag") ||
         string_equals(module->string, "clonkfs.img"))) {
        return true;
    }
    return false;
}

static uint32_t boot_get_mode(void) {
    if (limine_module_request.response != NULL) return 0;
    struct { uint32_t magic; uint32_t boot_mode; uint64_t addr; uint64_t size; } *bi =
        (void *)(uintptr_t)(0xFFFF800000000000ULL + 0x6000ULL);
    if (bi->magic == 0x434C4E4BU) return bi->boot_mode;
    return 0;
}

static bool boot_requests_clonkfs_root(void) {
    bool saw_clonkfs_root = false;
    bool saw_fat32_root = false;
    if (limine_module_request.response != NULL) {
        struct limine_module_response *modules = limine_module_request.response;
        for (uint64_t i = 0; i < modules->module_count; ++i) {
            struct limine_file *module = modules->modules[i];
            if (module == NULL) continue;
            if (module_string_matches(module, "clonk.root=clonkfs") ||
                module_string_matches(module, "clonkfs-root.flag") ||
                module_is_clonkfs_image(module)) {
                saw_clonkfs_root = true;
            }
            if (module_string_matches(module, "clonk.root=fat32") ||
                path_ends_with(module->path, "fat32-root.flag") ||
                string_equals(module->string, "clonk.root=fat32")) {
                saw_fat32_root = true;
            }
        }
    } else {
        /* Non-Limine custom boot: boot info at phys 0x6000 */
        struct { uint32_t magic; uint32_t boot_mode; uint64_t addr; uint64_t size; } *bi =
            (void *)(uintptr_t)(0xFFFF800000000000ULL + 0x6000ULL);
        if (bi->magic == 0x434C4E4BU && bi->size > 0 && bi->boot_mode == 0) return true;
    }
    if (saw_clonkfs_root && !saw_fat32_root) return true;
    if (saw_fat32_root && !saw_clonkfs_root) return false;
    return false;
}

static bool mount_clonkfs_root(block_device *dev) {
    if (dev == NULL || dev->read == NULL || dev->sector_size != BLOCKDEV_SECTOR_SIZE) {
        return false;
    }
    static clonkfs_fs clonkfs_root;
    if (clonkfs_mount(dev, &clonkfs_root) != 0) {
        serial_write("ROOTFS: ClonkFS mount failed\n");
        return false;
    }
    if (vfs_do_mount("/", "clonkfs", dev, &clonkfs_ops, &clonkfs_root) != 0) {
        serial_write("ROOTFS: ClonkFS root mount failed\n");
        return false;
    }
    serial_write("ROOTFS: ClonkFS mounted at /\n");
    kprint("ClonkFS mounted at /\n", 0x00FF00);
    return true;
}

static bool mount_fat32_root(block_device *dev) {
    if (dev == NULL || dev->read == NULL || dev->sector_size != BLOCKDEV_SECTOR_SIZE) {
        return false;
    }
    if (fat32_mount(dev, &boot_fat32) != 0) {
        serial_write("ROOTFS: FAT32 mount failed\n");
        return false;
    }
    if (vfs_do_mount("/", "fat32", dev, &fat32_ops, &boot_fat32) != 0) {
        serial_write("ROOTFS: FAT32 root VFS mount failed\n");
        return false;
    }
    serial_write("ROOTFS: FAT32 mounted at /\n");
    kprint("FAT32 mounted at /\n", 0x00FF00);
    return true;
}

static bool boot_requests_ahci_root(void) {
    if (limine_module_request.response == NULL) return false;
    struct limine_module_response *modules = limine_module_request.response;
    if (modules->modules == NULL) return false;
    for (uint64_t i = 0; i < modules->module_count; ++i) {
        struct limine_file *module = modules->modules[i];
        if (module == NULL) continue;
        if (string_equals(module->string, "clonk.storage=ahci") ||
            path_ends_with(module->path, "ahci-root.flag")) {
            serial_write("BOOT: AHCI root test marker detected\n");
            return true;
        }
    }
    serial_write("BOOT: AHCI root test marker not present\n");
    return false;
}

static bool boot_requests_ahci_clonkfs_root(void) {
    if (limine_module_request.response == NULL) return false;
    struct limine_module_response *modules = limine_module_request.response;
    if (modules->modules == NULL) return false;
    for (uint64_t i = 0; i < modules->module_count; ++i) {
        struct limine_file *module = modules->modules[i];
        if (module == NULL) continue;
        if (string_equals(module->string, "clonk.storage=ahci-clonkfs") ||
            path_ends_with(module->path, "clonkfs-ahci-root.flag")) {
            serial_write("BOOT: AHCI ClonkFS root marker detected\n");
            return true;
        }
    }
    return false;
}

static bool ahci_read_self_test(block_device *dev) {
    uint8_t first_two[BLOCKDEV_SECTOR_SIZE * 2U];
    uint8_t last[BLOCKDEV_SECTOR_SIZE];
    uint8_t invalid[BLOCKDEV_SECTOR_SIZE];

    if (dev == NULL || dev->sector_size != BLOCKDEV_SECTOR_SIZE ||
        dev->sector_count < 2U) {
        serial_write("AHCI TEST: unsupported disk geometry\n");
        return false;
    }

    if (blockdev_read_sectors(dev, 0, 2, first_two) != 0 ||
        first_two[3] != 'C' || first_two[4] != 'L' ||
        first_two[5] != 'O' || first_two[6] != 'N' ||
        first_two[7] != 'K' || first_two[8] != 'F' ||
        first_two[9] != 'S' || first_two[10] != '3' ||
        first_two[510] != 0x55 || first_two[511] != 0xAA ||
        first_two[BLOCKDEV_SECTOR_SIZE] != 0x52 ||
        first_two[BLOCKDEV_SECTOR_SIZE + 1U] != 0x52 ||
        first_two[BLOCKDEV_SECTOR_SIZE + 2U] != 0x61 ||
        first_two[BLOCKDEV_SECTOR_SIZE + 3U] != 0x41) {
        serial_write("AHCI TEST: beginning/multi-sector read FAILED\n");
        return false;
    }
    serial_write("AHCI TEST: LBA 0 count 2 data verified\n");

    if (blockdev_read_sectors(dev, dev->sector_count - 1U, 1, last) != 0 ||
        last[0] != 'C' || last[1] != 'L' || last[2] != 'O' ||
        last[3] != 'N' || last[4] != 'K' || last[5] != '-' ||
        last[6] != 'A' || last[7] != 'H' || last[8] != 'C' ||
        last[9] != 'I' || last[10] != '-' || last[11] != 'E' ||
        last[12] != 'N' || last[13] != 'D') {
        serial_write("AHCI TEST: last-sector read FAILED\n");
        return false;
    }
    serial_write("AHCI TEST: final LBA data verified\n");

    if (blockdev_read_sectors(dev, dev->sector_count, 1, invalid) == 0) {
        serial_write("AHCI TEST: out-of-range read was incorrectly accepted\n");
        return false;
    }
    serial_write("AHCI TEST: out-of-range read rejected\n");
    serial_write("AHCI TEST: all read checks passed\n");
    return true;
}

static bool ahci_write_self_test(block_device *dev) {
    enum { TEST_LBA = 8, TEST_SECTORS = 2 };
    uint8_t original[BLOCKDEV_SECTOR_SIZE * TEST_SECTORS];
    uint8_t pattern[BLOCKDEV_SECTOR_SIZE * TEST_SECTORS];
    uint8_t verify[BLOCKDEV_SECTOR_SIZE * TEST_SECTORS];

    if (dev == NULL || dev->write == NULL || dev->flush == NULL ||
        dev->sector_count <= TEST_LBA + TEST_SECTORS) {
        serial_write("AHCI TEST: device is not safely writable\n");
        return false;
    }
    if (blockdev_read_sectors(dev, TEST_LBA, TEST_SECTORS, original) != 0) {
        serial_write("AHCI TEST: could not save reserved test sectors\n");
        return false;
    }
    for (size_t i = 0; i < sizeof(pattern); ++i) {
        pattern[i] = (uint8_t)(i * 37U + 11U);
    }

    bool passed = false;
    if (blockdev_write_sectors(dev, TEST_LBA, 1, pattern) != 0 ||
        blockdev_read_sectors(dev, TEST_LBA, 1, verify) != 0 ||
        memcmp(pattern, verify, BLOCKDEV_SECTOR_SIZE) != 0 ||
        blockdev_flush(dev) != 0) {
        serial_write("AHCI TEST: single-sector write/readback FAILED\n");
        goto restore;
    }
    serial_write("AHCI TEST: single-sector write/readback verified\n");

    if (blockdev_write_sectors(dev, TEST_LBA, TEST_SECTORS, pattern) != 0 ||
        blockdev_read_sectors(dev, TEST_LBA, TEST_SECTORS, verify) != 0 ||
        memcmp(pattern, verify, sizeof(pattern)) != 0 ||
        blockdev_flush(dev) != 0) {
        serial_write("AHCI TEST: multi-sector write/readback FAILED\n");
        goto restore;
    }
    serial_write("AHCI TEST: multi-sector write/readback verified\n");

    if (blockdev_write_sectors(dev, dev->sector_count - 1U, 2, pattern) == 0 ||
        blockdev_write_sectors(dev, dev->sector_count, 1, pattern) == 0) {
        serial_write("AHCI TEST: out-of-range write was accepted\n");
        goto restore;
    }
    serial_write("AHCI TEST: out-of-range writes rejected\n");
    passed = true;

restore:
    if (blockdev_write_sectors(dev, TEST_LBA, TEST_SECTORS, original) != 0 ||
        blockdev_flush(dev) != 0 ||
        blockdev_read_sectors(dev, TEST_LBA, TEST_SECTORS, verify) != 0 ||
        memcmp(original, verify, sizeof(original)) != 0) {
        serial_write("AHCI TEST: failed to restore reserved test sectors\n");
        return false;
    }
    serial_write("AHCI TEST: reserved sectors restored and flushed\n");
    return passed;
}

static bool initialize_storage(bool ahci_root, bool ahci_clonkfs) {
    if (vfs_init() != 0) {
        serial_write("STORAGE: VFS initialization failed\n");
        kprint("VFS initialization failed.\n", 0xFF0000);
        return false;
    }

    blockdev_init();
    block_device *dev = NULL;
    if (ahci_root) {
        serial_write("STORAGE: AHCI test mode requested; selecting sata0\n");
        dev = blockdev_get("sata0");
        if (dev == NULL) {
            serial_write("STORAGE: AHCI root requested but sata0 is unavailable\n");
            kprint("AHCI root requested but no SATA disk was detected.\n", 0xFF0000);
            return false;
        }
        if (dev->write == NULL || dev->flush == NULL) {
            serial_write("STORAGE: AHCI root disk lacks write/flush support\n");
            kprint("AHCI test disk is not safely writable.\n", 0xFF0000);
            return false;
        }
        if (ahci_clonkfs) {
            uint8_t superblock[BLOCKDEV_SECTOR_SIZE];
            if (blockdev_read_sectors(dev, 0, 1, superblock) != 0 ||
                memcmp(superblock, "CLONKFS\0", 8U) != 0) {
                serial_write("STORAGE: AHCI ClonkFS superblock magic missing\n");
                kprint("AHCI disk is not a ClonkFS volume.\n", 0xFF0000);
                return false;
            }
            if (!mount_clonkfs_root(dev)) {
                serial_write("STORAGE: AHCI ClonkFS root mount failed\n");
                return false;
            }
            serial_write("STORAGE: AHCI sata0 ClonkFS mounted as persistent root /\n");
            return true;
        }
        if (!ahci_read_self_test(dev)) {
            serial_write("STORAGE: AHCI read validation failed; refusing fallback\n");
            return false;
        }
        if (!ahci_write_self_test(dev)) {
            serial_write("STORAGE: AHCI write validation failed; refusing fallback\n");
            return false;
        }
        if (!mount_fat32_root(dev)) {
            serial_write("STORAGE: AHCI recovery root mount failed\n");
            return false;
        }
        serial_write("STORAGE: AHCI sata0 FAT32 mounted as persistent root /\n");
        kprint("FAT32 mounted at /\n", 0x00FF00);
        return true;
    }

    for (uint64_t i = 0; i < blockdev_get_count(); ++i) {
        dev = blockdev_get_by_index((int)i);
        if (dev == NULL || dev->read == NULL) {
            continue;
        }
        if (boot_requests_clonkfs_root() && mount_clonkfs_root(dev)) {
            return true;
        }
        if (!boot_requests_clonkfs_root() && mount_fat32_root(dev)) {
            return true;
        }
    }

    dev = blockdev_get("ramdisk0");
    if (dev == NULL) {
        dev = blockdev_get_by_index(0);
    }
    if (dev == NULL) {
        serial_write("STORAGE: no boot disk module found\n");
        kprint("No boot disk module found.\n", 0xFF0000);
        return false;
    }
    if (boot_get_mode() == 1) {
        serial_write("BOOT: recovery mode selected; skipping root mount\n");
        kprint("Recovery mode: root not mounted.\n", 0xFFFF00);
        return true;
    }
    if (boot_requests_clonkfs_root()) {
        if (!mount_clonkfs_root(dev)) {
            serial_write("STORAGE: default ClonkFS root mount failed\n");
            kprint("Default ClonkFS root mount failed.\n", 0xFF0000);
            return false;
        }
        return true;
    }
    if (!mount_fat32_root(dev)) {
        serial_write("STORAGE: FAT32 mount failed\n");
        kprint("FAT32 mount failed.\n", 0xFF0000);
        return false;
    }
    serial_write("STORAGE: FAT32 mounted at /\n");
    kprint("FAT32 mounted at /\n", 0x00FF00);
    return true;
}

void _start(void) {

    serial_write("BOOT: _start\n");

    /* Limine-independent boot: provide defaults if Limine not present */
    struct limine_framebuffer fallback_fb;
    struct limine_framebuffer *framebuffer;
    if (framebuffer_request.response != NULL && framebuffer_request.response->framebuffer_count >= 1) {
        framebuffer = framebuffer_request.response->framebuffers[0];
    } else {
        fallback_fb.address = (void *)(0xFFFF800000000000ULL + 0xB8000ULL);
        fallback_fb.width = 80;
        fallback_fb.height = 25;
        fallback_fb.pitch = 160;
        fallback_fb.bpp = 16;
        fallback_fb.memory_model = 0;
        fallback_fb.red_mask_size = 0; fallback_fb.red_mask_shift = 0;
        fallback_fb.green_mask_size = 0; fallback_fb.green_mask_shift = 0;
        fallback_fb.blue_mask_size = 0; fallback_fb.blue_mask_shift = 0;
        fallback_fb.edid_size = 0; fallback_fb.edid = NULL;
        fallback_fb.mode_count = 0; fallback_fb.modes = NULL;
        /* custom bootloader may provide VBE framebuffer via boot info */
        struct { uint32_t magic; uint32_t boot_mode; uint64_t mod; uint64_t mod_size;
                 uint64_t fb_addr; uint32_t fb_w; uint32_t fb_h; uint32_t fb_pitch; uint32_t fb_bpp; } *bi =
            (void *)(uintptr_t)(0xFFFF800000000000ULL + 0x6000ULL);
        if (bi->magic == 0x434C4E4BU && bi->fb_addr != 0 && bi->fb_w != 0 && bi->fb_h != 0) {
            fallback_fb.address = (void *)(uintptr_t)(0xFFFF800000000000ULL + bi->fb_addr);
            fallback_fb.width = bi->fb_w;
            fallback_fb.height = bi->fb_h;
            fallback_fb.pitch = bi->fb_pitch;
            fallback_fb.bpp = (uint16_t)bi->fb_bpp;
            fallback_fb.memory_model = 1;
            fallback_fb.red_mask_size = 8; fallback_fb.red_mask_shift = 16;
            fallback_fb.green_mask_size = 8; fallback_fb.green_mask_shift = 8;
            fallback_fb.blue_mask_size = 8; fallback_fb.blue_mask_shift = 0;
        }
        framebuffer = &fallback_fb;
    }
    /* If framebuffer is above 1GB, bootloader page tables don't map it yet.
     * Map needed 2MB pages in the bootloader HHDM PDPT before touching the framebuffer. */
    if (framebuffer != NULL && framebuffer->address != NULL) {
        uint64_t fb_phys = (uint64_t)framebuffer->address - 0xFFFF800000000000ULL;
        uint64_t fb_bytes = (uint64_t)framebuffer->pitch * (uint64_t)framebuffer->height;
        if (fb_phys >= 0x40000000ULL) {
            volatile uint64_t *pml4 = (volatile uint64_t *)0x1000ULL;
            uint64_t pdpt_hi_phys = pml4[256] & ~0xFFFULL;
            volatile uint64_t *pdpt_hi = (volatile uint64_t *)pdpt_hi_phys;
            static uint64_t extra_pd[512] __attribute__((aligned(4096)));
            static int extra_pd_used = 0;
            uint64_t start = fb_phys & ~0x1FFFFFULL;
            uint64_t end = (fb_phys + fb_bytes + 0x1FFFFFULL) & ~0x1FFFFFULL;
            for (uint64_t pa = start; pa < end; pa += 0x200000ULL) {
                uint64_t pdpt_i = (pa >> 30) & 0x1FFULL;
                uint64_t pd_i = (pa >> 21) & 0x1FFULL;
                volatile uint64_t *pd;
                if ((pdpt_hi[pdpt_i] & 0x1ULL) == 0) {
                    /* use a static PD (virtual address) but we need its physical address.
                     * Before vm_init we can't convert easily; place PD in identity-mapped BSS
                     * by using a fixed low-memory page instead. */
                    uint64_t pd_phys = 0x5000ULL;
                    pd = (volatile uint64_t *)pd_phys;
                    for (int i = 0; i < 512; i++) pd[i] = 0;
                    pdpt_hi[pdpt_i] = pd_phys | 0x3ULL;
                    (void)extra_pd; (void)extra_pd_used;
                } else {
                    uint64_t pd_phys = pdpt_hi[pdpt_i] & ~0xFFFULL;
                    pd = (volatile uint64_t *)pd_phys;
                }
                if ((pd[pd_i] & 0x1ULL) == 0) {
                    pd[pd_i] = pa | 0x83ULL; /* present|writable|huge(2MB) */
                }
            }
            __asm__ volatile ("mov %%cr3, %%rax; mov %%rax, %%cr3" ::: "rax", "memory");
        }
    }

    /* If framebuffer is above 1GB, bootloader page tables don't map it yet.
     * Map needed 2MB pages in the bootloader HHDM PDPT before touching the framebuffer. */
    if (framebuffer != NULL && framebuffer->address != NULL) {
        uint64_t fb_phys = (uint64_t)framebuffer->address - 0xFFFF800000000000ULL;
        uint64_t fb_bytes = (uint64_t)framebuffer->pitch * (uint64_t)framebuffer->height;
        if (fb_phys >= 0x40000000ULL) {
            volatile uint64_t *pml4 = (volatile uint64_t *)0x1000ULL;
            uint64_t pdpt_hi_phys = pml4[256] & ~0xFFFULL;
            volatile uint64_t *pdpt_hi = (volatile uint64_t *)pdpt_hi_phys;
            uint64_t start = fb_phys & ~0x1FFFFFULL;
            uint64_t end = (fb_phys + fb_bytes + 0x1FFFFFULL) & ~0x1FFFFFULL;
            for (uint64_t pa = start; pa < end; pa += 0x200000ULL) {
                uint64_t pdpt_i = (pa >> 30) & 0x1FFULL;
                uint64_t pd_i = (pa >> 21) & 0x1FFULL;
                volatile uint64_t *pd;
                if ((pdpt_hi[pdpt_i] & 0x1ULL) == 0) {
                    uint64_t pd_phys = 0x5000ULL; /* free page below stage2 stack */
                    pd = (volatile uint64_t *)pd_phys;
                    for (int i = 0; i < 512; i++) pd[i] = 0;
                    pdpt_hi[pdpt_i] = pd_phys | 0x3ULL;
                } else {
                    uint64_t pd_phys = pdpt_hi[pdpt_i] & ~0xFFFULL;
                    pd = (volatile uint64_t *)pd_phys;
                }
                if ((pd[pd_i] & 0x1ULL) == 0) {
                    pd[pd_i] = pa | 0x83ULL; /* present|writable|huge(2MB) */
                }
            }
            __asm__ volatile ("mov %%cr3, %%rax; mov %%rax, %%cr3" ::: "rax", "memory");
        }
    }

    vt_init(framebuffer);
    tty_init();

    serial_write("BOOT: framebuffer OK; virtual terminals initialized\n");

    kclear();

    kprint("CLONK CLI Interactive Shell v0.1.1\n", 0x00FF00);
    kprint("Type 'help' for available commands.\n\n", 0xFFFFFF);

    serial_write("BOOT: initializing GDT and TSS\n");
    arch_cpu_init();
    serial_write("BOOT: initializing time source\n");
    time_init();
    serial_write("BOOT: initializing IDT\n");
    idt_init();
    serial_write("BOOT: initializing PMM\n");
    pmm_init();
    serial_write("BOOT: initializing VMM\n");
    vm_init();
    /* map VBE framebuffer if outside identity-mapped range */
    if (framebuffer != NULL && framebuffer->address != NULL) {
        uint64_t fb_phys = (uint64_t)framebuffer->address - 0xFFFF800000000000ULL;
        uint64_t fb_bytes = (uint64_t)framebuffer->pitch * (uint64_t)framebuffer->height;
        for (uint64_t off = 0; off < fb_bytes + 0xFFFULL; off += 0x1000ULL) {
            uint64_t p = (fb_phys + off) & ~0xFFFULL;
            uint64_t v = 0xFFFF800000000000ULL + p;
            if (!vm_is_mapped(v)) vm_map_page(v, p, VMM_PAGE_PRESENT | VMM_PAGE_WRITABLE);
        }
    }
    serial_write("BOOT: vm_init returned\n");
    kprint("PMM initialized\n", 0x00FF00);
    kprint("Paging initialized\n", 0x00FF00);
    kprint("pages:", 0xFFFFFF);
    char tmp[32];
    uint64_t tp = pmm_get_total_pages();
    uint64_t fp = pmm_get_free_pages();
    uint64_t up = pmm_get_used_pages();
    for (int i = 0; i < 32; ++i) tmp[i] = 0;
    uint64_t v = tp;
    int n = 0;
    do {
        tmp[n++] = (char)('0' + (v % 10U));
        v /= 10U;
    } while (v != 0U);
    for (int i = n - 1; i >= 0; --i) kputc(tmp[i], 0xFFFFFF);
    kprint(" free:", 0xFFFFFF);
    v = fp; n = 0;
    do {
        tmp[n++] = (char)('0' + (v % 10U));
        v /= 10U;
    } while (v != 0U);
    for (int i = n - 1; i >= 0; --i) kputc(tmp[i], 0xFFFFFF);
    kprint(" used:", 0xFFFFFF);
    v = up; n = 0;
    do {
        tmp[n++] = (char)('0' + (v % 10U));
        v /= 10U;
    } while (v != 0U);
    for (int i = n - 1; i >= 0; --i) kputc(tmp[i], 0xFFFFFF);
    kprint("\n", 0xFFFFFF);
    serial_write("BOOT: running PMM self-test\n");
    pmm_self_test();
    serial_write("BOOT: running VM self-test\n");
    vm_self_test();
    serial_write("BOOT: running ELF self-test\n");
    elf_self_test();
    serial_write("ELF: self-test passed\n");

    serial_write("BOOT: initializing heap\n");
    heap_init();
    bool ahci_clonkfs = boot_requests_ahci_clonkfs_root();
    bool ahci_root = boot_requests_ahci_root() || ahci_clonkfs;
    serial_write("BOOT: initializing storage\n");
    bool storage_ready = initialize_storage(ahci_root, ahci_clonkfs);
    if (ahci_root && !storage_ready) {
        serial_write("BOOT: AHCI test mode halted without RAM-disk fallback\n");
        halt();
    }
    if (!ahci_root) {
        serial_write("BOOT: verifying SATA / FAT32\n");
        sata_fat32_verify();
    }

    serial_write("BOOT: launching userspace /init on tty2\n");
    tty_switch(CLONK_VT_USER);
    kprint("Userspace shell on tty2. F1/F2 switch virtual consoles.\n", 0x00FFFF);
    usermode_run_init();

    serial_write("BOOT: userspace /init exited; returning to tty1\n");
    tty_switch(CLONK_VT_KERNEL);
    serial_write("BOOT: ready for CLI\n");
    kprint("Clonk kernel shell on tty1. F1/F2 switch virtual consoles.\n", 0x00FFFF);
    kprint("Clonk:> ", 0x00FFFF);

    serial_write("BOOT: entering halt loop\n");
    halt();
}
