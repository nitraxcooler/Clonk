//! Kernel shell (tty1). Rust port of `c/shell/shell.c`.
//! Same `extern "C"` symbols; in-place C-string mutation preserved.

use core::ffi::c_char;
use core::ffi::c_void;
use core::ptr;

use crate::drivers::blockdev::{
    blockdev_get_by_index, blockdev_get_count, blockdev_sector_count, blockdev_sector_size,
    BlockDevice,
};
use crate::drivers::net::net_loopback_self_test;
use crate::drivers::pci::{pci_device_at, pci_device_count, PciDevice};
use crate::fs::fat32::{VFS_ERR_NOT_DIRECTORY, VFS_TYPE_DIR, VFS_TYPE_FILE, VfsFile};
use crate::fs::clonkfs::{clonkfs_health, ClonkfsHealth};
use crate::fs::vfs::{vfs_chdir, vfs_close, vfs_create, vfs_mkdir, vfs_open, vfs_readdir, vfs_read, vfs_rmdir, vfs_resolve_path, vfs_stat, vfs_truncate, vfs_unlink, vfs_write, VFS_MAX_PATH, VFS_NAME_MAX};
use crate::mm::heap::{heap_get_stats, heap_init, heap_is_initialized, heap_self_test, kfree, kmalloc, HeapStats};
use crate::mm::pmm::{pmm_get_free_pages, pmm_get_total_memory, pmm_get_usable_memory, pmm_get_used_pages, pmm_is_initialized, pmm_self_test};
use crate::mm::vmm::{vm_get_active_pml4, vm_get_mapped_pages, vm_get_page_table_count, vm_is_initialized, vm_self_test};
use crate::net::{
    arp_cache_at, arp_cache_len, http_body, netstack_config, netstack_dhcp, netstack_dns,
    netstack_http_get, netstack_ping,
};
use crate::support::kpanic::kernel_panic;
use crate::support::serial::{serial_put_dec, serial_putc, serial_puts};
use crate::support::string::{strcmp, strlen, strncmp};

extern "C" {
    fn kprint(s: *const c_char, fg_color: u32);
    fn kputc(c: u8, fg_color: u32);
    fn kclear();
}

pub const SHELL_MAX_TOKENS: usize = 16;
pub const SHELL_TOK_LEN: usize = 128;
pub const SHELL_LINE_LEN: usize = 256;
pub const SHELL_CONTROL_LEN: usize = 1024;
pub const SHELL_MAX_STATEMENTS: usize = 64;
pub const SHELL_MAX_VARS: usize = 32;
pub const SHELL_VAR_NAME_LEN: usize = 64;
pub const SHELL_VAR_VALUE_LEN: usize = 256;
pub const SHELL_LOOP_LIMIT: u32 = 1000;
pub const SHELL_HISTORY_LIMIT: usize = 16;
pub const SHELL_PATH_ENTRIES: usize = 4;
pub const SHELL_PATH_MAX_LEN: usize = 256;
pub const SHELL_PARSE_MAX_COMPS: usize = 8;

const SHELL_TOK_WHITE: u32 = 0xFFFFFF;
const SHELL_COL_OK: u32 = 0x00FF00;
const SHELL_COL_HEAD: u32 = 0xFFFF00;
const SHELL_COL_ERR: u32 = 0xFF0000;

const SHELL_STOP_NONE: i32 = 0;
const SHELL_STOP_ELSE: i32 = 1;
const SHELL_STOP_ELIF: i32 = 2;
const SHELL_STOP_FI: i32 = 3;
const SHELL_STOP_DONE: i32 = 4;

const PMM_PAGE_SIZE: u64 = 4096;
const VMM_PAGE_SIZE: u64 = 4096;
const HEAP_ARENA_SIZE: u64 = 0x4000_0000;

// ---------- shared static state ----------

static mut SHELL_TOKENS: [[u8; SHELL_TOK_LEN]; SHELL_MAX_TOKENS] = [[0u8; SHELL_TOK_LEN]; SHELL_MAX_TOKENS];
static mut SHELL_CWD: [u8; VFS_MAX_PATH] = {
    let mut a = [0u8; VFS_MAX_PATH];
    a[0] = b'/';
    a
};
static mut SHELL_HISTORY: [[u8; SHELL_LINE_LEN]; SHELL_HISTORY_LIMIT] = [[0u8; SHELL_LINE_LEN]; SHELL_HISTORY_LIMIT];
static mut SHELL_HISTORY_COUNT: i32 = 0;

static SHELL_PATH_DIRS: [&[u8]; SHELL_PATH_ENTRIES] = [b"/bin\0", b"/usr/bin\0", b"/sbin\0", b"/usr/sbin\0"];

static mut SHELL_VAR_NAMES: [[u8; SHELL_VAR_NAME_LEN]; SHELL_MAX_VARS] = [[0u8; SHELL_VAR_NAME_LEN]; SHELL_MAX_VARS];
static mut SHELL_VAR_VALUES: [[u8; SHELL_VAR_VALUE_LEN]; SHELL_MAX_VARS] = [[0u8; SHELL_VAR_VALUE_LEN]; SHELL_MAX_VARS];
static mut SHELL_VAR_COUNT: i32 = 0;

static mut SHELL_CONTROL_BUFFER: [u8; SHELL_CONTROL_LEN] = [0u8; SHELL_CONTROL_LEN];
static mut SHELL_RAW_STATEMENTS: [*mut c_char; SHELL_MAX_STATEMENTS] = [ptr::null_mut(); SHELL_MAX_STATEMENTS];
static mut SHELL_STATEMENTS: [*mut c_char; 2 * SHELL_MAX_STATEMENTS] = [ptr::null_mut(); 2 * SHELL_MAX_STATEMENTS];
static mut SHELL_TEXT_BUFFER: [u8; SHELL_MAX_TOKENS * SHELL_TOK_LEN] = [0u8; SHELL_MAX_TOKENS * SHELL_TOK_LEN];

#[repr(C)]
#[derive(Clone, Copy)]
struct ShellParseComp {
    cmd: *const c_char,
    file: *const c_char,
    mode: i32,
    stop: i32,
}

// ---------- output ----------

unsafe fn kp(msg: &[u8], fg: u32) { kprint(msg.as_ptr() as *const c_char, fg) }

unsafe fn kp_c(s: *const c_char, fg: u32) { kprint(s, fg) }

#[no_mangle]
pub unsafe extern "C" fn shell_print(s: *const c_char) { kprint(s, SHELL_TOK_WHITE) }

#[no_mangle]
pub unsafe extern "C" fn shell_print_u64(value: u64) {
    if value == 0 {
        kputc(b'0', SHELL_TOK_WHITE);
        return;
    }
    let mut buf = [0u8; 20];
    let mut n: usize = 0;
    let mut v = value;
    while v != 0 {
        buf[n] = b'0' + ((v % 10) as u8);
        n += 1;
        v /= 10;
    }
    let mut i = n;
    while i > 0 {
        i -= 1;
        kputc(buf[i], SHELL_TOK_WHITE);
    }
}

#[no_mangle]
pub unsafe extern "C" fn shell_print_hex(value: u64) {
    let d = b"0123456789ABCDEF";
    kp(b"0x\0", SHELL_TOK_WHITE);
    let mut i: i32 = 15;
    while i >= 0 {
        let nib = ((value >> (i * 4)) & 0xF) as usize;
        kputc(d[nib], SHELL_TOK_WHITE);
        i -= 1;
    }
}

unsafe fn shell_serial_putc(c: u8) {
    core::arch::asm!("out dx, al", in("dx") 0x3F8u16, in("al") c, options(nomem, nostack, preserves_flags));
}

unsafe fn shell_serial_write(s: &[u8]) {
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        shell_serial_putc(s[i]);
        i += 1;
    }
}

// ---------- string helpers ----------

unsafe fn shell_copy(dst: *mut u8, capacity: usize, src: *const c_char) {
    if capacity == 0 {
        return;
    }
    let mut i: usize = 0;
    while *src.add(i) as u8 != 0 && i + 1 < capacity {
        *dst.add(i) = *src.add(i) as u8;
        i += 1;
    }
    *dst.add(i) = 0;
}

unsafe fn shell_copy_bytes(dst: *mut u8, capacity: usize, src: *const u8) {
    if capacity == 0 {
        return;
    }
    let mut i: usize = 0;
    while *src.add(i) as u8 != 0 && i + 1 < capacity {
        *dst.add(i) = *src.add(i);
        i += 1;
    }
    *dst.add(i) = 0;
}

fn shell_is_name_start(c: u8) -> bool { (c >= b'a' && c <= b'z') || (c >= b'A' && c <= b'Z') || c == b'_' }
fn shell_is_name_char(c: u8) -> bool { shell_is_name_start(c) || (c >= b'0' && c <= b'9') }

unsafe fn shell_valid_var_name(name: *const c_char) -> bool {
    if name.is_null() || !shell_is_name_start(*name as u8) {
        return false;
    }
    let mut i: usize = 1;
    while *name.add(i) as u8 != 0 {
        if !shell_is_name_char(*name.add(i) as u8) {
            return false;
        }
        i += 1;
    }
    true
}

unsafe fn shell_var_lookup(name: *const c_char) -> *const c_char {
    let names = &*core::ptr::addr_of!(SHELL_VAR_NAMES);
    let values = &*core::ptr::addr_of!(SHELL_VAR_VALUES);
    let mut i: usize = 0;
    while i < SHELL_VAR_COUNT as usize {
        if strcmp(names[i].as_ptr() as *const c_char, name) == 0 {
            return values[i].as_ptr() as *const c_char;
        }
        i += 1;
    }
    ptr::null()
}

unsafe fn shell_var_assign(name: *const c_char, value: *const c_char) -> bool {
    if !shell_valid_var_name(name) || value.is_null() {
        return false;
    }
    let names = &mut *core::ptr::addr_of_mut!(SHELL_VAR_NAMES);
    let values = &mut *core::ptr::addr_of_mut!(SHELL_VAR_VALUES);
    let mut i: usize = 0;
    while i < SHELL_VAR_COUNT as usize {
        if strcmp(names[i].as_ptr() as *const c_char, name) == 0 {
            shell_copy(values[i].as_mut_ptr() as *mut u8, SHELL_VAR_VALUE_LEN, value);
            return true;
        }
        i += 1;
    }
    if SHELL_VAR_COUNT as usize >= SHELL_MAX_VARS {
        return false;
    }
    shell_copy(names[SHELL_VAR_COUNT as usize].as_mut_ptr() as *mut u8, SHELL_VAR_NAME_LEN, name);
    shell_copy(values[SHELL_VAR_COUNT as usize].as_mut_ptr() as *mut u8, SHELL_VAR_VALUE_LEN, value);
    SHELL_VAR_COUNT += 1;
    true
}

unsafe fn shell_var_assign_bytes(name: &[u8], value: *const u8) -> bool {
    if value.is_null() {
        return false;
    }
    // reuse shell_var_assign on a temp C string name
    let mut nbuf = [0u8; SHELL_VAR_NAME_LEN];
    shell_copy_bytes(nbuf.as_mut_ptr(), nbuf.len(), name.as_ptr());
    // value is a NUL-terminated u8 C string already
    shell_var_assign(nbuf.as_ptr() as *const c_char, value as *const c_char)
}

unsafe fn shell_var_remove(name: *const c_char) -> bool {
    let names = &mut *core::ptr::addr_of_mut!(SHELL_VAR_NAMES);
    let values = &mut *core::ptr::addr_of_mut!(SHELL_VAR_VALUES);
    let mut i: usize = 0;
    while i < SHELL_VAR_COUNT as usize {
        if strcmp(names[i].as_ptr() as *const c_char, name) != 0 {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < SHELL_VAR_COUNT as usize {
            let mut k = 0;
            while k < SHELL_VAR_NAME_LEN {
                names[j][k] = names[j + 1][k];
                k += 1;
            }
            k = 0;
            while k < SHELL_VAR_VALUE_LEN {
                values[j][k] = values[j + 1][k];
                k += 1;
            }
            j += 1;
        }
        SHELL_VAR_COUNT -= 1;
        let cnt = SHELL_VAR_COUNT as usize;
        names[cnt][0] = 0;
        values[cnt][0] = 0;
        return true;
    }
    false
}

unsafe fn shell_expand(text: *const c_char, output: *mut u8, capacity: usize) -> bool {
    let mut i: usize = 0;
    let mut j: usize = 0;
    let names = &*core::ptr::addr_of!(SHELL_VAR_NAMES);
    let values = &*core::ptr::addr_of!(SHELL_VAR_VALUES);
    while *text.add(i) as u8 != 0 {
        if *text.add(i) as u8 != b'$' {
            if j + 1 >= capacity {
                return false;
            }
            *output.add(j) = *text.add(i) as u8;
            j += 1;
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while *text.add(end) as u8 != 0 && shell_is_name_char(*text.add(end) as u8) {
            end += 1;
        }
        if end == start {
            if j + 1 >= capacity {
                return false;
            }
            *output.add(j) = b'$';
            j += 1;
            i += 1;
            continue;
        }
        let mut length = end - start;
        if length >= SHELL_VAR_NAME_LEN {
            length = SHELL_VAR_NAME_LEN - 1;
        }
        let mut name = [0u8; SHELL_VAR_NAME_LEN];
        let mut k: usize = 0;
        while k < length {
            name[k] = *text.add(start + k) as u8;
            k += 1;
        }
        name[length] = 0;
        // lookup
        let mut vi = 0usize;
        while vi < SHELL_VAR_COUNT as usize {
            if strcmp(names[vi].as_ptr() as *const c_char, name.as_ptr() as *const c_char) == 0 {
                let mut k2 = 0usize;
                while values[vi][k2] != 0 {
                    if j + 1 >= capacity {
                        return false;
                    }
                    *output.add(j) = values[vi][k2];
                    j += 1;
                    k2 += 1;
                }
                break;
            }
            vi += 1;
        }
        i = end;
    }
    *output.add(j) = 0;
    true
}

// ---------- tokenizing ----------

unsafe fn shell_tokenize(line: *const c_char) -> i32 {
    let tokens = &mut *core::ptr::addr_of_mut!(SHELL_TOKENS);
    let mut n: usize = 0;
    let mut i: usize = 0;
    while *line.add(i) as u8 != 0 && n < SHELL_MAX_TOKENS {
        while *line.add(i) as u8 == b' ' || *line.add(i) as u8 == b'\t' {
            i += 1;
        }
        if *line.add(i) as u8 == 0 {
            break;
        }
        let mut len: usize = 0;
        let mut raw = [0u8; SHELL_TOK_LEN];
        while *line.add(i) as u8 != 0 && *line.add(i) as u8 != b' ' && *line.add(i) as u8 != b'\t' && len < SHELL_TOK_LEN - 1 {
            raw[len] = *line.add(i) as u8;
            len += 1;
            i += 1;
        }
        raw[len] = 0;
        let mut expanded = [0u8; SHELL_TOK_LEN * 2];
        if shell_expand(raw.as_ptr() as *const c_char, expanded.as_mut_ptr(), expanded.len()) {
            shell_copy(tokens[n].as_mut_ptr() as *mut u8, SHELL_TOK_LEN, expanded.as_ptr() as *const c_char);
        } else {
            shell_copy(tokens[n].as_mut_ptr() as *mut u8, SHELL_TOK_LEN, raw.as_ptr() as *const c_char);
        }
        n += 1;
    }
    n as i32
}

unsafe fn tok(i: i32) -> *const c_char {
    if i < 0 || i >= SHELL_MAX_TOKENS as i32 {
        return b"".as_ptr() as *const c_char;
    }
    let tokens = &*core::ptr::addr_of!(SHELL_TOKENS);
    tokens[i as usize].as_ptr() as *const c_char
}

unsafe fn shell_join_tokens(first: i32, count: i32, out: *mut u8, out_size: usize) -> bool {
    let mut used: usize = 0;
    let mut i: i32 = first;
    while i < count {
        if i != first {
            if used + 1 >= out_size {
                return false;
            }
            *out.add(used) = b' ';
            used += 1;
        }
        let t = tok(i);
        let len: usize = strlen(t);
        if len >= out_size - used {
            return false;
        }
        let mut j = 0usize;
        while j < len {
            *out.add(used + j) = *t.add(j) as u8;
            j += 1;
        }
        used += len;
        i += 1;
    }
    *out.add(used) = 0;
    true
}

// ---------- commands ----------

unsafe fn cmd_help() -> i32 {
    let lines: [&[u8]; 47] = [
        b"  help     - Display this menu\0",
        b"  clear    - Clear the screen\0",
        b"  version  - Show kernel version\0",
        b"  echo     - Print text (echo hello)\0",
        b"  mem      - Physical memory stats\0",
        b"  vmem     - Virtual memory stats\0",
        b"  heap     - Kernel heap stats\0",
        b"  selftest - Re-run all kernel self-tests\0",
        b"  panic    - Trigger a deliberate kernel panic\0",
        b"  pfault   - Trigger a deliberate page fault\0",
        b"  badalloc - Trigger out-of-memory (heap exhaustion)\0",
        b"  blkinfo  - List block devices\0",
        b"  lspci    - List PCI devices\0",
        b"  fsck     - Check ClonkFS metadata health\0",
        b"  nettest  - Run the e1000 loopback TX/RX self-test\0",
        b"  ip       - Show the IPv4 configuration\0",
        b"  arp      - Show the ARP cache\0",
        b"  ping IP  - ICMP-ping an IPv4 address (ping 10.0.2.2)\0",
        b"  dhcp     - Renew the DHCP lease\0",
        b"  dns NAME - Resolve an IPv4 address (dns example.com)\0",
        b"  http H P - Fetch http://H/P (http example.com /)\0",
        b"  wget H P F - Save http://H/P body to file F\0",
        b"  poweroff - Shut down the machine (ACPI S5)\0",
        b"  reboot   - Reboot the machine (ACPI reset)\0",
        b"  pwd      - Print current directory\0",
        b"  cd       - Change directory (cd or cd /dir)\0",
        b"  ls       - List directory (ls or ls /dir)\0",
        b"  cat      - Print a file (cat /file.txt)\0",
        b"  touch    - Create an empty file\0",
        b"  write    - Write text to a file (write /f.txt hello)\0",
        b"  rm       - Delete a file\0",
        b"  mkdir    - Create a directory\0",
        b"  rmdir    - Remove an empty directory\0",
        b"  history  - Show recent commands\0",
        b"  set      - Set/list variables (set NAME VALUE)\0",
        b"  unset    - Remove a variable (unset NAME)\0",
        b"  true     - Return success status\0",
        b"  false    - Return failure status\0",
        b"  test     - Evaluate EXPR (test -f FILE, test A = B)\0",
        b"  [ EXPR ] - Same as test\0",
        b"  if COND; then CMD; elif COND; then CMD; else CMD; fi\0",
        b"  while COND; do CMD; done\0",
        b"  for VAR in LIST; do CMD; done\0",
        b"Statements may be separated by ';' or newlines.\0",
        b"Variables are written $NAME and expanded per argument.\0",
        b"F1/F4    - Switch virtual consoles (tty1..tty4)\0",
        b"Paths may be relative to the current directory.\0",
    ];
    kp(b"Available commands:\n\0", SHELL_COL_HEAD);
    for l in lines.iter() {
        kprint(l.as_ptr() as *const c_char, SHELL_TOK_WHITE);
        kprint(b"\n\0".as_ptr() as *const c_char, SHELL_TOK_WHITE);
    }
    0
}

unsafe fn cmd_mem() -> i32 {
    if !pmm_is_initialized() {
        kp(b"Memory manager not initialized.\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"Clonk Memory Information\n\0", SHELL_COL_OK);
    kp(b"Page size:       \0", SHELL_TOK_WHITE);
    shell_print_u64(PMM_PAGE_SIZE);
    kp(b" bytes\n\0", SHELL_TOK_WHITE);
    kp(b"Total memory:    \0", SHELL_TOK_WHITE);
    shell_print_u64(pmm_get_total_memory() / (1024 * 1024));
    kp(b" MiB\n\0", SHELL_TOK_WHITE);
    kp(b"Usable memory:   \0", SHELL_TOK_WHITE);
    shell_print_u64(pmm_get_usable_memory() / (1024 * 1024));
    kp(b" MiB\n\0", SHELL_TOK_WHITE);
    kp(b"Free pages:      \0", SHELL_TOK_WHITE);
    shell_print_u64(pmm_get_free_pages());
    kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Used pages:      \0", SHELL_TOK_WHITE);
    shell_print_u64(pmm_get_used_pages());
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_vmem() -> i32 {
    if !vm_is_initialized() {
        kp(b"Virtual memory manager not initialized.\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"Virtual Memory\n\0", SHELL_COL_OK);
    kp(b"Page size:       \0", SHELL_TOK_WHITE);
    shell_print_u64(VMM_PAGE_SIZE);
    kp(b" bytes\n\0", SHELL_TOK_WHITE);
    kp(b"PML4:            0x\0", SHELL_TOK_WHITE);
    shell_print_u64(vm_get_active_pml4());
    kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Mapped pages:    \0", SHELL_TOK_WHITE);
    shell_print_u64(vm_get_mapped_pages());
    kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Page tables:     \0", SHELL_TOK_WHITE);
    shell_print_u64(vm_get_page_table_count());
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_heap() -> i32 {
    if !heap_is_initialized() {
        kp(b"Heap not initialized.\n\0", SHELL_COL_ERR);
        return 1;
    }
    let mut st: HeapStats = core::mem::zeroed();
    heap_get_stats(&mut st as *mut HeapStats);
    kp(b"Kernel Heap\n\0", SHELL_COL_OK);
    kp(b"Arena bytes: \0", SHELL_TOK_WHITE); shell_print_u64(st.arena_bytes); kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Mapped bytes:\0", SHELL_TOK_WHITE); shell_print_u64(st.mapped_bytes); kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Used bytes:  \0", SHELL_TOK_WHITE); shell_print_u64(st.used_bytes); kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Free bytes:  \0", SHELL_TOK_WHITE); shell_print_u64(st.free_bytes); kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Live allocs: \0", SHELL_TOK_WHITE); shell_print_u64(st.alloc_count); kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Free calls:  \0", SHELL_TOK_WHITE); shell_print_u64(st.free_count); kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"Peak bytes:  \0", SHELL_TOK_WHITE); shell_print_u64(st.peak_bytes); kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_selftest() -> i32 {
    kp(b"Running kernel self-tests...\n\0", SHELL_COL_HEAD);
    shell_serial_write(b"\nAPP Selftest:\n");
    pmm_self_test();
    shell_serial_write(b" APP: pmm ok\n");
    vm_self_test();
    shell_serial_write(b" APP: vmm ok\n");
    if !heap_is_initialized() {
        heap_init();
    }
    heap_self_test();
    shell_serial_write(b" APP: heap ok\n");
    kp(b"All self-tests passed.\n\0", SHELL_COL_OK);
    shell_serial_write(b"APP Selftest OK\n");
    0
}

unsafe fn cmd_panic() -> i32 {
    kernel_panic(b"panic command: manual kernel panic requested.\0".as_ptr() as *const c_char);
    0
}

unsafe fn cmd_pfault() -> i32 {
    kp(b"Triggering deliberate page fault...\n\0", SHELL_COL_HEAD);
    // Low memory is identity-mapped by the boot tables; use an unmapped supervisor address.
    let bad: *const u8 = 0x0000_5000_0000_0000u64 as *const u8;
    core::ptr::read_volatile(bad);
    kp(b"ERROR: page fault was not triggered.\n\0", SHELL_COL_ERR);
    1
}

unsafe fn cmd_badalloc() -> i32 {
    kp(b"Triggering out-of-memory...\n\0", SHELL_COL_HEAD);
    let p: *mut c_void = kmalloc((HEAP_ARENA_SIZE + 65536) as usize);
    if !p.is_null() {
        kfree(p);
        kp(b"ERROR: oversized allocation unexpectedly succeeded.\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"Allocation failed safely.\n\0", SHELL_COL_OK);
    0
}

unsafe fn shell_print_hex2(value: u8) {
    let d = b"0123456789ABCDEF";
    kputc(d[(value >> 4) as usize], SHELL_TOK_WHITE);
    kputc(d[(value & 0xF) as usize], SHELL_TOK_WHITE);
}

unsafe fn shell_print_hex4(value: u16) {
    shell_print_hex2((value >> 8) as u8);
    shell_print_hex2((value & 0xFF) as u8);
}

unsafe fn cmd_fsck() -> i32 {
    let mut health: ClonkfsHealth = core::mem::zeroed();
    if clonkfs_health(&mut health as *mut ClonkfsHealth) != 0 {
        kp(b"fsck: no ClonkFS mounted\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"ClonkFS health:\n\0", SHELL_COL_HEAD);
    kp(b"  metadata checksum: \0", SHELL_TOK_WHITE);
    if health.checksum_ok != 0 {
        kp(b"OK\n\0", SHELL_COL_OK);
    } else {
        kp(b"MISMATCH\n\0", SHELL_COL_ERR);
    }
    kp(b"  bitmap repairs:    \0", SHELL_TOK_WHITE);
    shell_print_u64(health.bitmap_repairs as u64);
    kp(b"\n  blocks:            \0", SHELL_TOK_WHITE);
    shell_print_u64(health.free_blocks as u64);
    kp(b" free / \0", SHELL_TOK_WHITE);
    shell_print_u64(health.total_blocks as u64);
    kp(b" total\n  inodes:            \0", SHELL_TOK_WHITE);
    shell_print_u64(health.free_inodes as u64);
    kp(b" free / \0", SHELL_TOK_WHITE);
    shell_print_u64(health.inode_count as u64);
    kp(b" total\n\0", SHELL_TOK_WHITE);
    serial_puts(b"FSCK: checksum=");
    serial_puts(if health.checksum_ok != 0 { b"ok" } else { b"bad" });
    serial_puts(b" repairs=");
    serial_put_dec(health.bitmap_repairs as u64);
    serial_puts(b" free_blocks=");
    serial_put_dec(health.free_blocks as u64);
    serial_puts(b" free_inodes=");
    serial_put_dec(health.free_inodes as u64);
    serial_putc(b'\n');
    if health.checksum_ok != 0 && health.bitmap_repairs == 0 {
        kp(b"  status: Fresh\n\0", SHELL_COL_OK);
        0
    } else {
        kp(b"  status: Moldy\n\0", SHELL_COL_ERR);
        1
    }
}

unsafe fn cmd_lspci() -> i32 {
    let count = pci_device_count();
    kp(b"PCI devices: \0", SHELL_COL_OK);
    shell_print_u64(count as u64);
    kp(b"\n\0", SHELL_TOK_WHITE);
    let mut i = 0usize;
    while i < count {
        let mut dev = core::mem::zeroed::<PciDevice>();
        if pci_device_at(i, &mut dev) == 0 {
            kp(b"  \0", SHELL_TOK_WHITE);
            shell_print_hex2(dev.bus);
            kp(b":\0", SHELL_TOK_WHITE);
            shell_print_hex2(dev.device);
            kp(b".\0", SHELL_TOK_WHITE);
            shell_print_hex2(dev.function);
            kp(b"  \0", SHELL_TOK_WHITE);
            shell_print_hex4(dev.vendor);
            kp(b":\0", SHELL_TOK_WHITE);
            shell_print_hex4(dev.device_id);
            kp(b"  class \0", SHELL_TOK_WHITE);
            shell_print_hex2(dev.class);
            kp(b":\0", SHELL_TOK_WHITE);
            shell_print_hex2(dev.subclass);
            kp(b"\n\0", SHELL_TOK_WHITE);
        }
        i += 1;
    }
    0
}

unsafe fn cmd_nettest() -> i32 {
    kp(b"NET: running e1000 loopback self-test...\n\0", SHELL_COL_HEAD);
    let rc = net_loopback_self_test();
    if rc == 0 {
        kp(b"NET: e1000 loopback TX/RX verified\n\0", SHELL_COL_OK);
        0
    } else {
        kp(b"NET: loopback self-test failed, rc=\0", SHELL_COL_ERR);
        shell_print_u64((-rc) as u64);
        kp(b"\n\0", SHELL_TOK_WHITE);
        1
    }
}

unsafe fn shell_print_ip4(ip: [u8; 4]) {
    let mut i = 0usize;
    while i < 4 {
        if i != 0 {
            kp(b".\0", SHELL_TOK_WHITE);
        }
        shell_print_u64(ip[i] as u64);
        i += 1;
    }
}

unsafe fn shell_print_mac(mac: [u8; 6]) {
    let mut i = 0usize;
    while i < 6 {
        if i != 0 {
            kp(b":\0", SHELL_TOK_WHITE);
        }
        shell_print_hex2(mac[i]);
        i += 1;
    }
}

unsafe fn parse_ipv4(s: *const c_char) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4];
    let mut part = 0usize;
    let mut value: u32 = 0;
    let mut digits = 0usize;
    let mut i = 0usize;
    loop {
        let c = *s.add(i) as u8;
        if c.is_ascii_digit() {
            value = value * 10 + (c - b'0') as u32;
            digits += 1;
            if value > 255 {
                return None;
            }
        } else if c == b'.' {
            if digits == 0 || part >= 3 {
                return None;
            }
            ip[part] = value as u8;
            part += 1;
            value = 0;
            digits = 0;
        } else if c == 0 {
            if digits == 0 || part != 3 {
                return None;
            }
            ip[3] = value as u8;
            return Some(ip);
        } else {
            return None;
        }
        i += 1;
        if i > 15 {
            return None;
        }
    }
}

unsafe fn parse_u32(s: *const c_char) -> Option<u32> {
    let mut value: u32 = 0;
    let mut digits = 0usize;
    let mut i = 0usize;
    loop {
        let c = *s.add(i) as u8;
        if c.is_ascii_digit() {
            value = value.saturating_mul(10).saturating_add((c - b'0') as u32);
            digits += 1;
        } else if c == 0 {
            return if digits == 0 { None } else { Some(value) };
        } else {
            return None;
        }
        i += 1;
        if i > 9 {
            return None;
        }
    }
}

unsafe fn cmd_ip() -> i32 {
    let (ip, gateway, mask, dns, mac) = netstack_config();
    kp(b"eth0  mac=\0", SHELL_COL_OK);
    shell_print_mac(mac);
    kp(b"\n      ip=\0", SHELL_TOK_WHITE);
    shell_print_ip4(ip);
    kp(b"  mask=\0", SHELL_TOK_WHITE);
    shell_print_ip4(mask);
    kp(b"\n      gw=\0", SHELL_TOK_WHITE);
    shell_print_ip4(gateway);
    kp(b"  dns=\0", SHELL_TOK_WHITE);
    shell_print_ip4(dns);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_dhcp() -> i32 {
    kp(b"DHCP: requesting a lease...\n\0", SHELL_COL_HEAD);
    let rc = netstack_dhcp();
    if rc == 0 {
        let (ip, gateway, mask, dns, _) = netstack_config();
        kp(b"DHCP: got \0", SHELL_COL_OK);
        shell_print_ip4(ip);
        kp(b"  mask=\0", SHELL_TOK_WHITE);
        shell_print_ip4(mask);
        kp(b"  gw=\0", SHELL_TOK_WHITE);
        shell_print_ip4(gateway);
        kp(b"  dns=\0", SHELL_TOK_WHITE);
        shell_print_ip4(dns);
        kp(b"\n\0", SHELL_TOK_WHITE);
        0
    } else {
        kp(b"DHCP: request failed (timeout)\n\0", SHELL_COL_ERR);
        1
    }
}

unsafe fn cmd_dns(n: i32) -> i32 {
    if n < 2 {
        kp(b"Usage: dns <name>\n\0", SHELL_COL_ERR);
        return 1;
    }
    let name = tok(1) as *const u8;
    kp(b"DNS: resolving...\n\0", SHELL_COL_HEAD);
    if let Some(addr) = netstack_dns(name) {
        kp(b"DNS: \0", SHELL_COL_OK);
        kp_c(tok(1), SHELL_TOK_WHITE);
        kp(b" -> \0", SHELL_TOK_WHITE);
        shell_print_ip4(addr);
        kp(b"\n\0", SHELL_TOK_WHITE);
        0
    } else {
        kp(b"DNS: lookup failed\n\0", SHELL_COL_ERR);
        1
    }
}

unsafe fn cmd_http(n: i32) -> i32 {
    if n < 2 {
        kp(b"Usage: http <host> [path]\n\0", SHELL_COL_ERR);
        return 1;
    }
    let host = tok(1) as *const u8;
    let path = if n >= 3 { tok(2) } else { b"/\0".as_ptr() as *const c_char };
    kp(b"HTTP: connecting to \0", SHELL_COL_HEAD);
    kp_c(tok(1), SHELL_TOK_WHITE);
    kp(b"...\n\0", SHELL_TOK_WHITE);
    let rc = netstack_http_get(host, path as *const u8);
    if rc <= 0 {
        kp(b"HTTP: request failed\n\0", SHELL_COL_ERR);
        return 1;
    }
    let body = http_body();
    let mut line = [0u8; 101];
    let mut len = 0usize;
    while len < 100 && len < rc as usize {
        let c = body[len];
        if c == b'\r' || c == b'\n' {
            break;
        }
        line[len] = c;
        len += 1;
    }
    line[len] = 0;
    kp(b"HTTP: \0", SHELL_COL_OK);
    kp_c(line.as_ptr() as *const c_char, SHELL_TOK_WHITE);
    kp(b"\nHTTP: response bytes=\0", SHELL_TOK_WHITE);
    shell_print_u64(rc as u64);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_wget(n: i32) -> i32 {
    if n < 2 {
        kp(b"Usage: wget <host> [path] [file]\n\0", SHELL_COL_ERR);
        return 1;
    }
    let host = tok(1) as *const u8;
    let path = if n >= 3 { tok(2) } else { b"/\0".as_ptr() as *const c_char };
    let file = if n >= 4 { tok(3) } else { b"/INDEX.HTM\0".as_ptr() as *const c_char };
    kp(b"wget: fetching...\n\0", SHELL_COL_HEAD);
    let rc = netstack_http_get(host, path as *const u8);
    if rc <= 0 {
        kp(b"wget: request failed\n\0", SHELL_COL_ERR);
        return 1;
    }
    let body = http_body();
    let total = rc as usize;
    let mut start = 0usize;
    while start + 3 < total {
        if body[start] == b'\r'
            && body[start + 1] == b'\n'
            && body[start + 2] == b'\r'
            && body[start + 3] == b'\n'
        {
            start += 4;
            break;
        }
        start += 1;
    }
    if start >= total {
        kp(b"wget: malformed HTTP response\n\0", SHELL_COL_ERR);
        return 1;
    }
    let len = (total - start) as u64;

    let mut resolved = [0u8; VFS_MAX_PATH];
    let mut f: VfsFile = core::mem::zeroed();
    if !shell_resolve_path(file, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_open(p, &mut f as *mut VfsFile) != 0 {
        if vfs_create(p) != 0 || vfs_open(p, &mut f as *mut VfsFile) != 0 {
            kp(b"wget: cannot create \0", SHELL_COL_ERR);
            kp_c(p, SHELL_COL_ERR);
            kp(b"\n\0", SHELL_COL_ERR);
            return 1;
        }
    }
    let _ = vfs_truncate(&mut f as *mut VfsFile, 0);
    let mut written: u64 = 0;
    let cr = vfs_write(
        &mut f as *mut VfsFile,
        0,
        len,
        body.as_ptr().add(start) as *const c_void,
        &mut written,
    );
    vfs_close(&mut f as *mut VfsFile);
    if cr != 0 || written != len {
        kp(b"wget: write failed (wrote \0", SHELL_COL_ERR);
        shell_print_u64(written);
        kp(b"/\0", SHELL_COL_ERR);
        shell_print_u64(len);
        kp(b" bytes)\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"wget: saved \0", SHELL_COL_OK);
    shell_print_u64(written);
    kp(b" bytes to \0", SHELL_TOK_WHITE);
    kp_c(p, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    serial_puts(b"WGET: saved ");
    serial_put_dec(written);
    serial_puts(b" bytes to ");
    let mut si = 0usize;
    while *p.add(si) != 0 {
        serial_putc(*p.add(si) as u8);
        si += 1;
    }
    serial_putc(b'\n');
    0
}

unsafe fn cmd_arp() -> i32 {
    kp(b"ARP cache:\n\0", SHELL_COL_OK);
    let count = arp_cache_len();
    let mut shown = 0u64;
    let mut i = 0usize;
    while i < count {
        if let Some((ip, mac)) = arp_cache_at(i) {
            kp(b"  \0", SHELL_TOK_WHITE);
            shell_print_ip4(ip);
            kp(b"  \0", SHELL_TOK_WHITE);
            shell_print_mac(mac);
            kp(b"\n\0", SHELL_TOK_WHITE);
            shown += 1;
        }
        i += 1;
    }
    if shown == 0 {
        kp(b"  (empty)\n\0", SHELL_TOK_WHITE);
    }
    0
}

unsafe fn cmd_ping(n: i32) -> i32 {
    if n < 2 {
        kp(b"Usage: ping <a.b.c.d> [count]\n\0", SHELL_COL_ERR);
        return 1;
    }
    let dst = match parse_ipv4(tok(1)) {
        Some(ip) => ip,
        None => {
            kp(b"ping: invalid IPv4 address\n\0", SHELL_COL_ERR);
            return 1;
        }
    };
    let count = if n >= 3 { parse_u32(tok(2)).unwrap_or(4) } else { 4 };
    if count == 0 || count > 100 {
        kp(b"ping: count must be 1..100\n\0", SHELL_COL_ERR);
        return 1;
    }

    kp(b"PING \0", SHELL_COL_OK);
    shell_print_ip4(dst);
    kp(b"\n\0", SHELL_TOK_WHITE);
    let received = netstack_ping(dst, count);
    kp(b"received \0", SHELL_TOK_WHITE);
    shell_print_u64(received as u64);
    kp(b"/\0", SHELL_TOK_WHITE);
    shell_print_u64(count as u64);
    kp(b"\n\0", SHELL_TOK_WHITE);
    if received > 0 { 0 } else { 1 }
}

unsafe fn cmd_blkinfo() -> i32 {
    let count: u64 = blockdev_get_count();
    kp(b"Block devices: \0", SHELL_COL_OK);
    shell_print_u64(count);
    kp(b"\n\0", SHELL_TOK_WHITE);
    let mut i: u64 = 0;
    while i < count {
        let dev: *mut BlockDevice = blockdev_get_by_index(i as i32);
        if !dev.is_null() {
            kp(b"  [\0", SHELL_TOK_WHITE);
            shell_print_u64(i);
            kp(b"] \0", SHELL_TOK_WHITE);
            kp_c((*dev).name, SHELL_TOK_WHITE);
            kp(b"  sectors=\0", SHELL_TOK_WHITE);
            shell_print_u64(blockdev_sector_count(dev));
            kp(b"  size=\0", SHELL_TOK_WHITE);
            shell_print_u64(blockdev_sector_size(dev) as u64);
            kp(b"\n\0", SHELL_TOK_WHITE);
        }
        i += 1;
    }
    0
}

unsafe fn shell_resolve_path(input: *const c_char, output: *mut u8, capacity: usize) -> bool {
    let cwd = core::ptr::addr_of_mut!(SHELL_CWD) as *const c_char;
    if vfs_resolve_path(input, cwd, output, capacity) != 0 {
        kp(b"invalid path: \0", SHELL_COL_ERR);
        if !input.is_null() {
            kp_c(input, SHELL_COL_ERR);
        }
        kp(b"\n\0", SHELL_COL_ERR);
        return false;
    }
    true
}

unsafe fn cmd_ls(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    let mut name = [0u8; VFS_NAME_MAX];
    let mut file_type: u32 = 0;
    let mut size: u64 = 0;
    let mut idx: i32 = 0;
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_stat(p, &mut size, &mut file_type) != 0 || file_type != VFS_TYPE_DIR {
        kp(b"ls: cannot read directory: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    while vfs_readdir(p, idx, name.as_mut_ptr() as *mut c_char, name.len(), &mut file_type) == 0 {
        if file_type == VFS_TYPE_DIR {
            kp_c(name.as_ptr() as *const c_char, SHELL_COL_HEAD);
            kp(b"/\n\0", SHELL_COL_HEAD);
        } else {
            kp_c(name.as_ptr() as *const c_char, SHELL_TOK_WHITE);
            kp(b"\n\0", SHELL_TOK_WHITE);
        }
        idx += 1;
    }
    if idx == 0 {
        kp(b"(empty)\n\0", SHELL_TOK_WHITE);
    }
    0
}

unsafe fn cmd_cat(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    let mut f: VfsFile = core::mem::zeroed();
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_open(p, &mut f as *mut VfsFile) != 0 {
        kp(b"cat: no such file: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    if f.file_type != VFS_TYPE_FILE {
        kp(b"cat: not a file: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        vfs_close(&mut f as *mut VfsFile);
        return 1;
    }
    let mut buf = [0u8; 513];
    let mut off: u64 = 0;
    while off < f.size {
        let mut chunk = f.size - off;
        if chunk > 512 {
            chunk = 512;
        }
        let mut got: u64 = 0;
        if vfs_read(&mut f as *mut VfsFile, off, chunk, buf.as_mut_ptr() as *mut c_void, &mut got) != 0 || got == 0 {
            break;
        }
        buf[got as usize] = 0;
        kp_c(buf.as_ptr() as *const c_char, SHELL_TOK_WHITE);
        off += got;
    }
    kp(b"\n\0", SHELL_TOK_WHITE);
    kp(b"[\0", SHELL_COL_HEAD);
    shell_print_u64(f.size);
    kp(b" bytes]\n\0", SHELL_COL_HEAD);
    vfs_close(&mut f as *mut VfsFile);
    0
}

unsafe fn cmd_touch(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_create(p) != 0 {
        kp(b"touch: cannot create: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"created \0", SHELL_COL_OK);
    kp_c(p, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_write(path: *const c_char, text: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    let mut f: VfsFile = core::mem::zeroed();
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_open(p, &mut f as *mut VfsFile) != 0 {
        if vfs_create(p) != 0 || vfs_open(p, &mut f as *mut VfsFile) != 0 {
            kp(b"write: cannot open: \0", SHELL_COL_ERR);
            kp_c(p, SHELL_COL_ERR);
            kp(b"\n\0", SHELL_COL_ERR);
            return 1;
        }
    }
    if f.file_type != VFS_TYPE_FILE {
        kp(b"write: not a file: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        vfs_close(&mut f as *mut VfsFile);
        return 1;
    }
    let mut written: u64 = 0;
    let len: u64 = strlen(text) as u64;
    let rc: i32 = vfs_write(&mut f as *mut VfsFile, 0, len, text as *const c_void, &mut written);
    vfs_close(&mut f as *mut VfsFile);
    if rc != 0 || written != len {
        kp(b"write: failed (wrote \0", SHELL_COL_ERR);
        shell_print_u64(written);
        kp(b"/\0", SHELL_COL_ERR);
        shell_print_u64(len);
        kp(b" bytes)\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"wrote \0", SHELL_COL_OK);
    shell_print_u64(written);
    kp(b" bytes to \0", SHELL_TOK_WHITE);
    kp_c(p, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_rm(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_unlink(p) != 0 {
        kp(b"rm: cannot remove: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"removed \0", SHELL_COL_OK);
    kp_c(p, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_mkdir(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_mkdir(p) != 0 {
        kp(b"mkdir: cannot create: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"created dir \0", SHELL_COL_OK);
    kp_c(p, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_rmdir(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    if !shell_resolve_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return 1;
    }
    let p: *const c_char = resolved.as_ptr() as *const c_char;
    if vfs_rmdir(p) != 0 {
        kp(b"rmdir: cannot remove: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    kp(b"removed directory \0", SHELL_COL_OK);
    kp_c(p, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_pwd() -> i32 {
    let cwd = core::ptr::addr_of!(SHELL_CWD) as *const c_char;
    kp_c(cwd, SHELL_TOK_WHITE);
    kp(b"\n\0", SHELL_TOK_WHITE);
    0
}

unsafe fn cmd_cd(path: *const c_char) -> i32 {
    let p = if path.is_null() { b"/".as_ptr() as *const c_char } else { path };
    let cwd = core::ptr::addr_of_mut!(SHELL_CWD) as *const c_char;
    let rc: i32 = vfs_chdir(p, cwd, core::ptr::addr_of_mut!(SHELL_CWD) as *mut u8, VFS_MAX_PATH);
    if rc == VFS_ERR_NOT_DIRECTORY {
        kp(b"cd: not a directory: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    if rc != 0 {
        kp(b"cd: cannot change directory: \0", SHELL_COL_ERR);
        kp_c(p, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    0
}

unsafe fn cmd_history() -> i32 {
    let hist = &*core::ptr::addr_of!(SHELL_HISTORY);
    let mut i = 0;
    while i < SHELL_HISTORY_COUNT as usize {
        kp_c(hist[i].as_ptr() as *const c_char, SHELL_TOK_WHITE);
        kp(b"\n\0", SHELL_TOK_WHITE);
        i += 1;
    }
    0
}

unsafe fn cmd_set(n: i32) -> i32 {
    let names = &*core::ptr::addr_of!(SHELL_VAR_NAMES);
    let values = &*core::ptr::addr_of!(SHELL_VAR_VALUES);
    if n == 1 {
        let mut i = 0usize;
        while i < SHELL_VAR_COUNT as usize {
            kp_c(names[i].as_ptr() as *const c_char, SHELL_COL_OK);
            kp(b"=\0", SHELL_TOK_WHITE);
            kp_c(values[i].as_ptr() as *const c_char, SHELL_TOK_WHITE);
            kp(b"\n\0", SHELL_TOK_WHITE);
            i += 1;
        }
        return 0;
    }
    let name = tok(1);
    if !shell_valid_var_name(name) {
        kp(b"set: invalid variable name: \0", SHELL_COL_ERR);
        kp_c(name, SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    if n == 2 {
        let value = shell_var_lookup(name);
        if value.is_null() {
            kp(b"set: not set: \0", SHELL_COL_ERR);
            kp_c(name, SHELL_COL_ERR);
            kp(b"\n\0", SHELL_COL_ERR);
            return 1;
        }
        kp_c(name, SHELL_COL_OK);
        kp(b"=\0", SHELL_TOK_WHITE);
        kp_c(value, SHELL_TOK_WHITE);
        kp(b"\n\0", SHELL_TOK_WHITE);
        return 0;
    }
    let shell_text_buffer = core::ptr::addr_of_mut!(SHELL_TEXT_BUFFER) as *mut u8;
    if !shell_join_tokens(2, n, shell_text_buffer, SHELL_MAX_TOKENS * SHELL_TOK_LEN) {
        kp(b"set: value is too long\n\0", SHELL_COL_ERR);
        return 1;
    }
    if !shell_var_assign(name, shell_text_buffer as *const c_char) {
        kp(b"set: too many variables\n\0", SHELL_COL_ERR);
        return 1;
    }
    0
}

unsafe fn cmd_unset(n: i32) -> i32 {
    if n < 2 {
        kp(b"Usage: unset NAME\n\0", SHELL_COL_ERR);
        return 1;
    }
    if !shell_valid_var_name(tok(1)) {
        kp(b"unset: invalid variable name: \0", SHELL_COL_ERR);
        kp_c(tok(1), SHELL_COL_ERR);
        kp(b"\n\0", SHELL_COL_ERR);
        return 1;
    }
    shell_var_remove(tok(1));
    0
}

unsafe fn shell_test_path_kind(path: *const c_char) -> i32 {
    let mut resolved = [0u8; VFS_MAX_PATH];
    let mut size: u64 = 0;
    let mut file_type: u32 = 0;
    let cwd = core::ptr::addr_of_mut!(SHELL_CWD) as *const c_char;
    if vfs_resolve_path(path, cwd, resolved.as_mut_ptr(), resolved.len()) != 0 {
        return -1;
    }
    if vfs_stat(resolved.as_ptr() as *const c_char, &mut size, &mut file_type) != 0 {
        return -1;
    }
    if file_type == VFS_TYPE_DIR { 1 } else { 0 }
}

unsafe fn shell_parse_int(text: *const c_char, out: *mut i64) -> bool {
    if text.is_null() || *text as u8 == 0 {
        return false;
    }
    let mut i: usize = 0;
    let mut negative = false;
    if *text as u8 == b'-' {
        negative = true;
        i = 1;
    } else if *text as u8 == b'+' {
        i = 1;
    }
    if *text.add(i) as u8 == 0 {
        return false;
    }
    let mut value: i64 = 0;
    while *text.add(i) as u8 != 0 {
        let c = *text.add(i) as u8;
        if c < b'0' || c > b'9' {
            return false;
        }
        value = value * 10 + (c - b'0') as i64;
        i += 1;
    }
    *out = if negative { -value } else { value };
    true
}

unsafe fn shell_eval_test(args: &[*const c_char], count: i32) -> bool {
    if count <= 0 {
        return false;
    }
    if strcmp(args[0], b"!\0".as_ptr() as *const c_char) == 0 {
        return !shell_eval_test(&args[1..], count - 1);
    }
    if count == 1 {
        return *args[0] != 0;
    }
    if count == 2 {
        let op = args[0];
        if strcmp(op, b"-e\0".as_ptr() as *const c_char) == 0 { return shell_test_path_kind(args[1]) >= 0; }
        if strcmp(op, b"-f\0".as_ptr() as *const c_char) == 0 { return shell_test_path_kind(args[1]) == 0; }
        if strcmp(op, b"-d\0".as_ptr() as *const c_char) == 0 { return shell_test_path_kind(args[1]) == 1; }
        if strcmp(op, b"-z\0".as_ptr() as *const c_char) == 0 { return *args[1] == 0; }
        if strcmp(op, b"-n\0".as_ptr() as *const c_char) == 0 { return *args[1] != 0; }
        return false;
    }
    if count == 3 {
        let left = args[0];
        let op = args[1];
        let right = args[2];
        if strcmp(op, b"=\0".as_ptr() as *const c_char) == 0 || strcmp(op, b"==\0".as_ptr() as *const c_char) == 0 {
            return strcmp(left, right) == 0;
        }
        if strcmp(op, b"!=\0".as_ptr() as *const c_char) == 0 {
            return strcmp(left, right) != 0;
        }
        let mut left_value: i64 = 0;
        let mut right_value: i64 = 0;
        if !shell_parse_int(left, &mut left_value) || !shell_parse_int(right, &mut right_value) {
            return false;
        }
        if strcmp(op, b"-eq\0".as_ptr() as *const c_char) == 0 { return left_value == right_value; }
        if strcmp(op, b"-ne\0".as_ptr() as *const c_char) == 0 { return left_value != right_value; }
        if strcmp(op, b"-lt\0".as_ptr() as *const c_char) == 0 { return left_value < right_value; }
        if strcmp(op, b"-le\0".as_ptr() as *const c_char) == 0 { return left_value <= right_value; }
        if strcmp(op, b"-gt\0".as_ptr() as *const c_char) == 0 { return left_value > right_value; }
        if strcmp(op, b"-ge\0".as_ptr() as *const c_char) == 0 { return left_value >= right_value; }
        return false;
    }
    false
}

unsafe fn cmd_test(n: i32, bracket: bool) -> i32 {
    let mut args = [b"".as_ptr() as *const c_char; SHELL_MAX_TOKENS];
    let mut count: usize = 0;
    let mut i = 1;
    while i < n {
        args[count] = tok(i);
        count += 1;
        i += 1;
    }
    if bracket {
        if count == 0 || strcmp(args[count - 1], b"]\0".as_ptr() as *const c_char) != 0 {
            kp(b"[: missing closing ]\n\0", SHELL_COL_ERR);
            return 1;
        }
        count -= 1;
    }
    if shell_eval_test(&args, count as i32) { 0 } else { 1 }
}

#[no_mangle]
pub unsafe extern "C" fn shell_history_size() -> i32 { SHELL_HISTORY_COUNT }

#[no_mangle]
pub unsafe extern "C" fn shell_history_entry(index_from_newest: i32) -> *const c_char {
    if index_from_newest < 0 || index_from_newest >= SHELL_HISTORY_COUNT {
        return b"".as_ptr() as *const c_char;
    }
    let hist = &*core::ptr::addr_of!(SHELL_HISTORY);
    let idx = (SHELL_HISTORY_COUNT - 1 - index_from_newest) as usize;
    hist[idx].as_ptr() as *const c_char
}

// ---------- shell language ----------

unsafe fn shell_split_statements(text: *mut u8, out: *mut *mut c_char, capacity: usize) -> usize {
    let mut cursor = text;
    while *cursor as u8 != 0 {
        if *cursor as u8 == b'\n' {
            *cursor = b';';
        }
        cursor = cursor.add(1);
    }
    let mut count: usize = 0;
    let mut cursor = text;
    loop {
        while *cursor as u8 == b';' || *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor as u8 == 0 {
            break;
        }
        if count == capacity {
            return capacity + 1;
        }
        *out.add(count) = cursor as *mut c_char;
        count += 1;
        while *cursor as u8 != 0 && *cursor as u8 != b';' {
            cursor = cursor.add(1);
        }
        if *cursor as u8 == b';' {
            *cursor = 0;
            cursor = cursor.add(1);
        }
    }
    count
}

unsafe fn shell_control_keyword(text: *const c_char) -> usize {
    let words: [&[u8]; 9] = [b"if\0", b"then\0", b"else\0", b"elif\0", b"fi\0", b"while\0", b"do\0", b"done\0", b"for\0"];
    let mut i = 0usize;
    while i < words.len() {
        let w = words[i];
        let wstr = w.as_ptr() as *const c_char;
        let length = strlen(wstr);
        let mut j = 0usize;
        while j < length && *text.add(j) == *wstr.add(j) {
            j += 1;
        }
        if j == length {
            let nc = *text.add(length) as u8;
            if nc == 0 || nc == b' ' || nc == b'\t' || nc == b';' || nc == b'\n' {
                return length;
            }
        }
        i += 1;
    }
    0
}

unsafe fn shell_word_is(text: *const c_char, word: *const c_char) -> bool {
    let length: usize = strlen(word);
    if strncmp(text, word, length) != 0 {
        return false;
    }
    let next = *text.add(length) as u8;
    next == 0 || next == b' ' || next == b'\t' || next == b';' || next == b'\n'
}

unsafe fn shell_normalize_statements(input: *mut *mut c_char, count: usize, output: *mut *mut c_char, capacity: usize) -> usize {
    let mut out_count: usize = 0;
    let mut i = 0usize;
    while i < count {
        let mut statement: *mut c_char = *input.add(i);
        loop {
            let keyword = shell_control_keyword(statement as *const c_char);
            if keyword == 0 || *statement.add(keyword) as u8 == 0 {
                if out_count >= capacity {
                    return capacity + 1;
                }
                *output.add(out_count) = statement;
                out_count += 1;
                break;
            }
            *statement.add(keyword) = 0;
            if out_count >= capacity {
                return capacity + 1;
            }
            *output.add(out_count) = statement;
            out_count += 1;
            statement = statement.add(keyword + 1);
            while *statement as u8 == b' ' || *statement as u8 == b'\t' {
                statement = statement.add(1);
            }
            if *statement as u8 == 0 {
                break;
            }
        }
        i += 1;
    }
    out_count
}

unsafe fn shell_execute_simple(line: *const c_char) -> i32 {
    let n = shell_tokenize(line);
    if n == 0 {
        return 0;
    }
    shell_dispatch_tokens(n)
}

unsafe fn shell_execute_if(statements: *mut *mut c_char, count: usize, mut index: usize, execute: bool) -> usize {
    let mut taken = false;
    loop {
        index += 1;
        if index >= count {
            kp(b"if: missing condition\n\0", SHELL_COL_ERR);
            return count;
        }
        let condition: *const c_char = *statements.add(index) as *const c_char;
        index += 1;
        let eligible = execute && !taken;
        let mut matched = false;
        if eligible {
            matched = shell_execute_simple(condition) == 0;
        }
        if matched {
            taken = true;
        }
        if index >= count || !shell_word_is(*statements.add(index) as *const c_char, b"then\0".as_ptr() as *const c_char) {
            kp(b"if: expected then\n\0", SHELL_COL_ERR);
            return count;
        }
        index += 1;
        let mut body_stop: i32 = SHELL_STOP_NONE;
        index = shell_execute_list(statements, count, index, execute && matched, &mut body_stop);
        if body_stop == SHELL_STOP_ELSE {
            index += 1;
            index = shell_execute_list(statements, count, index, execute && !taken, &mut body_stop);
            if body_stop != SHELL_STOP_FI {
                kp(b"if: missing fi\n\0", SHELL_COL_ERR);
                return count;
            }
            return index + 1;
        }
        if body_stop == SHELL_STOP_ELIF {
            continue;
        }
        if body_stop == SHELL_STOP_FI {
            return index + 1;
        }
        kp(b"if: missing fi\n\0", SHELL_COL_ERR);
        return count;
    }
}

unsafe fn shell_execute_while(statements: *mut *mut c_char, count: usize, mut index: usize, execute: bool) -> usize {
    index += 1;
    if index >= count {
        kp(b"while: missing condition\n\0", SHELL_COL_ERR);
        return count;
    }
    let condition: *const c_char = *statements.add(index) as *const c_char;
    index += 1;
    if index >= count || !shell_word_is(*statements.add(index) as *const c_char, b"do\0".as_ptr() as *const c_char) {
        kp(b"while: expected do\n\0", SHELL_COL_ERR);
        return count;
    }
    index += 1;
    let body_start = index;
    let mut body_stop: i32 = SHELL_STOP_NONE;
    let body_end = shell_execute_list(statements, count, body_start, false, &mut body_stop);
    if body_stop != SHELL_STOP_DONE {
        kp(b"while: missing done\n\0", SHELL_COL_ERR);
        return count;
    }
    let after = body_end + 1;
    if !execute {
        return after;
    }
    let mut iterations: u32 = 0;
    while shell_execute_simple(condition) == 0 {
        if iterations >= SHELL_LOOP_LIMIT {
            kp(b"while: iteration limit reached\n\0", SHELL_COL_ERR);
            break;
        }
        let mut iteration_stop: i32 = SHELL_STOP_NONE;
        shell_execute_list(statements, count, body_start, true, &mut iteration_stop);
        iterations += 1;
    }
    after
}

unsafe fn shell_parse_for_spec(spec: *mut c_char, var: *mut u8, var_capacity: usize, list: *mut u8, list_capacity: usize) -> bool {
    let mut cursor: *mut c_char = spec;
    while *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
        cursor = cursor.add(1);
    }
    let name: *mut c_char = cursor;
    while *cursor as u8 != 0 && *cursor as u8 != b' ' && *cursor as u8 != b'\t' {
        cursor = cursor.add(1);
    }
    let name_length = (cursor as usize) - (name as usize);
    if name_length == 0 || name_length >= var_capacity {
        return false;
    }
    let mut i = 0usize;
    while i < name_length {
        *var.add(i) = *name.add(i) as u8;
        i += 1;
    }
    *var.add(name_length) = 0;
    if !shell_valid_var_name(var as *const c_char) {
        return false;
    }
    while *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
        cursor = cursor.add(1);
    }
    if *cursor as u8 != b'i' || *cursor.add(1) as u8 != b'n' || (*cursor.add(2) as u8 != 0 && *cursor.add(2) as u8 != b' ' && *cursor.add(2) as u8 != b'\t') {
        return false;
    }
    cursor = cursor.add(2);
    while *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
        cursor = cursor.add(1);
    }
    shell_expand(cursor as *const c_char, list, list_capacity)
}

unsafe fn shell_execute_for(statements: *mut *mut c_char, count: usize, mut index: usize, execute: bool) -> usize {
    index += 1;
    if index >= count {
        kp(b"for: missing variable\n\0", SHELL_COL_ERR);
        return count;
    }
    let spec: *mut c_char = *statements.add(index);
    index += 1;
    let mut var = [0u8; SHELL_VAR_NAME_LEN];
    let mut list = [0u8; SHELL_VAR_VALUE_LEN];
    if !shell_parse_for_spec(spec, var.as_mut_ptr(), var.len(), list.as_mut_ptr(), list.len()) {
        kp(b"for: expected 'for VAR in LIST'\n\0", SHELL_COL_ERR);
        return count;
    }
    if index >= count || !shell_word_is(*statements.add(index) as *const c_char, b"do\0".as_ptr() as *const c_char) {
        kp(b"for: expected do\n\0", SHELL_COL_ERR);
        return count;
    }
    index += 1;
    let body_start = index;
    let mut body_stop: i32 = SHELL_STOP_NONE;
    let body_end = shell_execute_list(statements, count, body_start, false, &mut body_stop);
    if body_stop != SHELL_STOP_DONE {
        kp(b"for: missing done\n\0", SHELL_COL_ERR);
        return count;
    }
    let after = body_end + 1;
    if !execute {
        return after;
    }
    let mut cursor: *mut u8 = list.as_mut_ptr();
    let mut iterations: u32 = 0;
    while *cursor as u8 != 0 {
        while *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor as u8 == 0 {
            break;
        }
        let word: *mut u8 = cursor;
        while *cursor as u8 != 0 && *cursor as u8 != b' ' && *cursor as u8 != b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor as u8 != 0 {
            *cursor = 0;
            cursor = cursor.add(1);
        }
        if iterations >= SHELL_LOOP_LIMIT {
            kp(b"for: iteration limit reached\n\0", SHELL_COL_ERR);
            break;
        }
        shell_var_assign(var.as_ptr() as *const c_char, word as *const c_char);
        let mut iteration_stop: i32 = SHELL_STOP_NONE;
        shell_execute_list(statements, count, body_start, true, &mut iteration_stop);
        iterations += 1;
    }
    after
}

unsafe fn shell_parse_operators(statement: *const c_char, comps: *mut ShellParseComp, capacity: usize) -> usize {
    let mut n: usize = 0;
    let mut cursor: *const c_char = statement;
    while *cursor as u8 != 0 && n + 1 < capacity {
        while *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor as u8 == 0 {
            break;
        }
        if *cursor as u8 == b'|' && *cursor.add(1) as u8 == b'|' {
            cursor = cursor.add(2);
            continue;
        }
        if *cursor as u8 == b'|' && *cursor.add(1) as u8 != b'|' {
            if n < capacity {
                let c = comps.add(n);
                (*c).cmd = statement;
                (*c).file = ptr::null();
                (*c).mode = 0;
                (*c).stop = SHELL_STOP_NONE;
            }
            n += 1;
            cursor = cursor.add(1);
            continue;
        }
        if *cursor as u8 == b'>' {
            if *cursor.add(1) as u8 == b'>' {
                let mut file_start = cursor.add(2);
                while *file_start as u8 == b' ' || *file_start as u8 == b'\t' {
                    file_start = file_start.add(1);
                }
                (*comps.add(n)).file = file_start;
                (*comps.add(n)).mode = 2;
                let mut fn_ptr = file_start;
                while *fn_ptr as u8 != 0 && *fn_ptr as u8 != b' ' && *fn_ptr as u8 != b'\t' {
                    fn_ptr = fn_ptr.add(1);
                }
                cursor = fn_ptr;
                if n < capacity {
                    (*comps.add(n)).cmd = statement;
                    (*comps.add(n)).stop = SHELL_STOP_NONE;
                }
                n += 1;
                continue;
            } else {
                let mut file_start = cursor.add(1);
                while *file_start as u8 == b' ' || *file_start as u8 == b'\t' {
                    file_start = file_start.add(1);
                }
                (*comps.add(n)).file = file_start;
                (*comps.add(n)).mode = 1;
                cursor = file_start;
                if n < capacity {
                    (*comps.add(n)).cmd = statement;
                    (*comps.add(n)).stop = SHELL_STOP_NONE;
                }
                n += 1;
                continue;
            }
        }
        if *cursor as u8 == b'<' {
            let mut file_start = cursor.add(1);
            while *file_start as u8 == b' ' || *file_start as u8 == b'\t' {
                file_start = file_start.add(1);
            }
            (*comps.add(n)).file = file_start;
            (*comps.add(n)).mode = 3;
            cursor = file_start;
            if n < capacity {
                (*comps.add(n)).cmd = statement;
                (*comps.add(n)).stop = SHELL_STOP_NONE;
            }
            n += 1;
            continue;
        }
        if n == 0 {
            let op_start = cursor;
            while *cursor as u8 != 0 && *cursor as u8 != b'|' && *cursor as u8 != b'>' && *cursor as u8 != b'<' && *cursor as u8 != b'&' && *cursor as u8 != b';' && *cursor as u8 != b'\n' {
                cursor = cursor.add(1);
            }
            if n < capacity {
                let c = comps.add(n);
                (*c).cmd = op_start;
                (*c).file = ptr::null();
                (*c).mode = 0;
                (*c).stop = SHELL_STOP_NONE;
            }
            n += 1;
            continue;
        }
        break;
    }
    n
}

unsafe fn shell_execute_parsed(statement: *const c_char, execute: bool) -> i32 {
    let mut comps = [ShellParseComp { cmd: ptr::null(), file: ptr::null(), mode: 0, stop: SHELL_STOP_NONE }; SHELL_PARSE_MAX_COMPS];
    let ncomps = shell_parse_operators(statement, comps.as_mut_ptr(), SHELL_PARSE_MAX_COMPS);
    if ncomps == 0 {
        return 0;
    }
    let mut status = 0i32;
    if execute {
        if ncomps == 1 {
            let cmd = comps[0].cmd;
            let redirect_mode = comps[0].mode;
            let redirect_file = comps[0].file;
            if redirect_mode == 1 {
                let mut f: VfsFile = core::mem::zeroed();
                let mut opened = vfs_open(redirect_file, &mut f as *mut VfsFile);
                if opened != 0 {
                    vfs_create(redirect_file);
                    opened = vfs_open(redirect_file, &mut f as *mut VfsFile);
                }
                let _ = opened;
                vfs_close(&mut f as *mut VfsFile);
            } else if redirect_mode == 2 {
                let mut f: VfsFile = core::mem::zeroed();
                if vfs_open(redirect_file, &mut f as *mut VfsFile) != 0 {
                    vfs_create(redirect_file);
                }
                if vfs_open(redirect_file, &mut f as *mut VfsFile) == 0 {
                    vfs_close(&mut f as *mut VfsFile);
                }
            } else if redirect_mode == 3 {
            } else if redirect_mode == 4 {
            }
            status = shell_execute_simple(cmd);
        } else {
            let mut i = 0usize;
            while i < ncomps {
                let cmd = comps[i].cmd;
                let rmode = comps[i].mode;
                let rfile = comps[i].file;
                let _ = (rmode, rfile);
                status = shell_execute_simple(cmd);
                i += 1;
            }
        }
    }
    status
}

unsafe fn shell_execute_chain(statement: *mut c_char, execute: bool) -> i32 {
    if !execute {
        return 0;
    }
    let mut cursor = statement;
    let mut status = 0i32;
    let mut run = true;
    loop {
        let mut scan = cursor;
        while *scan as u8 != 0 {
            if *scan as u8 == b'&' && *scan.add(1) as u8 == b'&' {
                break;
            }
            if *scan as u8 == b'|' && *scan.add(1) as u8 == b'|' {
                break;
            }
            scan = scan.add(1);
        }
        let op = if *scan as u8 == 0 { 0 } else if *scan as u8 == b'&' { 1 } else { 2 };
        let saved = *scan;
        let saved2 = if op != 0 { *scan.add(1) } else { 0 };
        if op != 0 {
            *scan = 0;
            *scan.add(1) = 0;
        }
        if run {
            status = shell_execute_parsed(cursor, true);
        }
        if op == 0 {
            break;
        }
        *scan = saved;
        *scan.add(1) = saved2;
        run = if op == 1 { status == 0 } else { status != 0 };
        cursor = scan.add(2);
        while *cursor as u8 == b' ' || *cursor as u8 == b'\t' {
            cursor = cursor.add(1);
        }
    }
    status
}

unsafe fn shell_execute_list(statements: *mut *mut c_char, count: usize, mut index: usize, execute: bool, stop: *mut i32) -> usize {
    while index < count {
        let statement_mut: *mut c_char = *statements.add(index);
        let statement: *const c_char = statement_mut as *const c_char;
        if shell_word_is(statement, b"fi\0".as_ptr() as *const c_char) {
            *stop = SHELL_STOP_FI;
            return index;
        }
        if shell_word_is(statement, b"else\0".as_ptr() as *const c_char) {
            *stop = SHELL_STOP_ELSE;
            return index;
        }
        if shell_word_is(statement, b"elif\0".as_ptr() as *const c_char) {
            *stop = SHELL_STOP_ELIF;
            return index;
        }
        if shell_word_is(statement, b"done\0".as_ptr() as *const c_char) {
            *stop = SHELL_STOP_DONE;
            return index;
        }
        if shell_word_is(statement, b"if\0".as_ptr() as *const c_char) {
            index = shell_execute_if(statements, count, index, execute);
            continue;
        }
        if shell_word_is(statement, b"while\0".as_ptr() as *const c_char) {
            index = shell_execute_while(statements, count, index, execute);
            continue;
        }
        if shell_word_is(statement, b"for\0".as_ptr() as *const c_char) {
            index = shell_execute_for(statements, count, index, execute);
            continue;
        }
        if shell_word_is(statement, b"then\0".as_ptr() as *const c_char) {
            kp(b"if: unexpected then\n\0", SHELL_COL_ERR);
            *stop = SHELL_STOP_NONE;
            return count;
        }
        let _ = shell_execute_chain(statement_mut, execute);
        index += 1;
    }
    *stop = SHELL_STOP_NONE;
    count
}

unsafe fn shell_path_find(cmd: *const c_char, found_path: *mut u8, capacity: usize) -> bool {
    let cmd_len = strlen(cmd);
    let mut i = 0usize;
    while i < SHELL_PATH_ENTRIES {
        let dir = SHELL_PATH_DIRS[i];
        let dir_len = strlen(dir.as_ptr() as *const c_char);
        if dir_len == 0 {
            i += 1;
            continue;
        }
        let len = if *dir.as_ptr().add(dir_len - 1) == b'/' { dir_len - 1 } else { dir_len };
        if len + 1 + cmd_len >= capacity {
            i += 1;
            continue;
        }
        let mut buf = found_path;
        let mut j = 0usize;
        while j < len {
            *buf = *dir.as_ptr().add(j);
            buf = buf.add(1);
            j += 1;
        }
        *buf = b'/';
        buf = buf.add(1);
        let mut k = 0usize;
        while k < cmd_len {
            *buf = *cmd.add(k) as u8;
            buf = buf.add(1);
            k += 1;
        }
        *buf = 0;
        let mut f: VfsFile = core::mem::zeroed();
        if vfs_open(found_path as *const c_char, &mut f as *mut VfsFile) == 0 {
            vfs_close(&mut f as *mut VfsFile);
            return true;
        }
        i += 1;
    }
    false
}

unsafe fn shell_dispatch_tokens(n: i32) -> i32 {
    let cmd = tok(0);
    if strcmp(cmd, b"help\0".as_ptr() as *const c_char) == 0 {
        return cmd_help();
    } else if strcmp(cmd, b"clear\0".as_ptr() as *const c_char) == 0 {
        kclear();
        return 0;
    } else if strcmp(cmd, b"version\0".as_ptr() as *const c_char) == 0 {
        kp(b"Clonk v0.1.1 (x86_64 Long Mode Bare-Metal)\n\0", SHELL_COL_OK);
        return 0;
    } else if strcmp(cmd, b"poweroff\0".as_ptr() as *const c_char) == 0 {
        crate::drivers::acpi::acpi_shutdown();
    } else if strcmp(cmd, b"reboot\0".as_ptr() as *const c_char) == 0 {
        crate::drivers::acpi::acpi_reboot();
    } else if strcmp(cmd, b"echo\0".as_ptr() as *const c_char) == 0 {
        let mut i = 1;
        while i < n {
            if i != 1 {
                kp(b" \0", SHELL_TOK_WHITE);
            }
            kp_c(tok(i), SHELL_TOK_WHITE);
            i += 1;
        }
        kp(b"\n\0", SHELL_TOK_WHITE);
        return 0;
    } else if strcmp(cmd, b"mem\0".as_ptr() as *const c_char) == 0 {
        return cmd_mem();
    } else if strcmp(cmd, b"vmem\0".as_ptr() as *const c_char) == 0 {
        return cmd_vmem();
    } else if strcmp(cmd, b"heap\0".as_ptr() as *const c_char) == 0 {
        return cmd_heap();
    } else if strcmp(cmd, b"selftest\0".as_ptr() as *const c_char) == 0 {
        return cmd_selftest();
    } else if strcmp(cmd, b"panic\0".as_ptr() as *const c_char) == 0 {
        return cmd_panic();
    } else if strcmp(cmd, b"pfault\0".as_ptr() as *const c_char) == 0 {
        return cmd_pfault();
    } else if strcmp(cmd, b"badalloc\0".as_ptr() as *const c_char) == 0 {
        return cmd_badalloc();
    } else if strcmp(cmd, b"blkinfo\0".as_ptr() as *const c_char) == 0 {
        return cmd_blkinfo();
    } else if strcmp(cmd, b"lspci\0".as_ptr() as *const c_char) == 0 {
        return cmd_lspci();
    } else if strcmp(cmd, b"fsck\0".as_ptr() as *const c_char) == 0 {
        return cmd_fsck();
    } else if strcmp(cmd, b"nettest\0".as_ptr() as *const c_char) == 0 {
        return cmd_nettest();
    } else if strcmp(cmd, b"ip\0".as_ptr() as *const c_char) == 0 {
        return cmd_ip();
    } else if strcmp(cmd, b"arp\0".as_ptr() as *const c_char) == 0 {
        return cmd_arp();
    } else if strcmp(cmd, b"ping\0".as_ptr() as *const c_char) == 0 {
        return cmd_ping(n);
    } else if strcmp(cmd, b"dhcp\0".as_ptr() as *const c_char) == 0 {
        return cmd_dhcp();
    } else if strcmp(cmd, b"dns\0".as_ptr() as *const c_char) == 0 {
        return cmd_dns(n);
    } else if strcmp(cmd, b"http\0".as_ptr() as *const c_char) == 0 {
        return cmd_http(n);
    } else if strcmp(cmd, b"wget\0".as_ptr() as *const c_char) == 0 {
        return cmd_wget(n);
    } else if strcmp(cmd, b"pwd\0".as_ptr() as *const c_char) == 0 {
        return cmd_pwd();
    } else if strcmp(cmd, b"cd\0".as_ptr() as *const c_char) == 0 {
        return cmd_cd(if n >= 2 { tok(1) } else { b"/\0".as_ptr() as *const c_char });
    } else if strcmp(cmd, b"ls\0".as_ptr() as *const c_char) == 0 {
        return cmd_ls(if n >= 2 { tok(1) } else { core::ptr::addr_of!(SHELL_CWD) as *const c_char });
    } else if strcmp(cmd, b"cat\0".as_ptr() as *const c_char) == 0 {
        if n >= 2 {
            return cmd_cat(tok(1));
        }
        kp(b"Usage: cat <path>\n\0", SHELL_COL_ERR);
        return 1;
    } else if strcmp(cmd, b"touch\0".as_ptr() as *const c_char) == 0 {
        if n >= 2 {
            return cmd_touch(tok(1));
        }
        kp(b"Usage: touch <path>\n\0", SHELL_COL_ERR);
        return 1;
    } else if strcmp(cmd, b"write\0".as_ptr() as *const c_char) == 0 {
        if n < 3 {
            kp(b"Usage: write <path> <text>\n\0", SHELL_COL_ERR);
            return 1;
        }
        let shell_text_buffer = core::ptr::addr_of_mut!(SHELL_TEXT_BUFFER) as *mut u8;
        if !shell_join_tokens(2, n, shell_text_buffer, SHELL_MAX_TOKENS * SHELL_TOK_LEN) {
            kp(b"write: text is too long\n\0", SHELL_COL_ERR);
            return 1;
        }
        return cmd_write(tok(1), shell_text_buffer as *const c_char);
    } else if strcmp(cmd, b"rm\0".as_ptr() as *const c_char) == 0 {
        if n >= 2 {
            return cmd_rm(tok(1));
        }
        kp(b"Usage: rm <path>\n\0", SHELL_COL_ERR);
        return 1;
    } else if strcmp(cmd, b"mkdir\0".as_ptr() as *const c_char) == 0 {
        if n >= 2 {
            return cmd_mkdir(tok(1));
        }
        kp(b"Usage: mkdir <path>\n\0", SHELL_COL_ERR);
        return 1;
    } else if strcmp(cmd, b"rmdir\0".as_ptr() as *const c_char) == 0 {
        if n >= 2 {
            return cmd_rmdir(tok(1));
        }
        kp(b"Usage: rmdir <path>\n\0", SHELL_COL_ERR);
        return 1;
    } else if strcmp(cmd, b"history\0".as_ptr() as *const c_char) == 0 {
        return cmd_history();
    } else if strcmp(cmd, b"set\0".as_ptr() as *const c_char) == 0 {
        return cmd_set(n);
    } else if strcmp(cmd, b"unset\0".as_ptr() as *const c_char) == 0 {
        return cmd_unset(n);
    } else if strcmp(cmd, b"true\0".as_ptr() as *const c_char) == 0 {
        return 0;
    } else if strcmp(cmd, b"false\0".as_ptr() as *const c_char) == 0 {
        return 1;
    } else if strcmp(cmd, b"test\0".as_ptr() as *const c_char) == 0 {
        return cmd_test(n, false);
    } else if strcmp(cmd, b"[\0".as_ptr() as *const c_char) == 0 {
        return cmd_test(n, true);
    } else if strcmp(cmd, b"which\0".as_ptr() as *const c_char) == 0 {
        if n < 2 {
            kp(b"Usage: which COMMAND\n\0", SHELL_COL_ERR);
            return 1;
        }
        let mut found = [0u8; SHELL_PATH_MAX_LEN];
        if shell_path_find(tok(1), found.as_mut_ptr(), found.len()) {
            kp(b"which: \0", SHELL_COL_OK);
            kp_c(found.as_ptr() as *const c_char, SHELL_COL_OK);
            kp(b"\n\0", SHELL_COL_OK);
        } else {
            kp(b"which: not found\n\0", SHELL_COL_ERR);
        }
        return 0;
    }
    {
        let mut found = [0u8; SHELL_PATH_MAX_LEN];
        if shell_path_find(cmd, found.as_mut_ptr(), found.len()) {
            return shell_execute_simple(found.as_ptr() as *const c_char);
        }
    }
    kp(b"Unknown command: \0", SHELL_COL_ERR);
    kp_c(cmd, SHELL_COL_ERR);
    kp(b"\n\0", SHELL_COL_ERR);
    1
}

unsafe fn shell_record_history(line: *const c_char) {
    if line.is_null() || *line as u8 == 0 {
        return;
    }
    let hist = &mut *core::ptr::addr_of_mut!(SHELL_HISTORY);
    if SHELL_HISTORY_COUNT == SHELL_HISTORY_LIMIT as i32 {
        let mut i = 1;
        while i < SHELL_HISTORY_LIMIT {
            let mut k = 0;
            while k < SHELL_LINE_LEN {
                hist[i - 1][k] = hist[i][k];
                k += 1;
            }
            i += 1;
        }
        SHELL_HISTORY_COUNT = SHELL_HISTORY_LIMIT as i32 - 1;
    }
    shell_copy(hist[SHELL_HISTORY_COUNT as usize].as_mut_ptr() as *mut u8, SHELL_LINE_LEN, line);
    SHELL_HISTORY_COUNT += 1;
}

#[no_mangle]
pub unsafe extern "C" fn shell_handle_command(cmdline: *const c_char) {
    if cmdline.is_null() || *cmdline as u8 == 0 {
        return;
    }
    shell_record_history(cmdline);
    let length: usize = strlen(cmdline);
    if length >= SHELL_CONTROL_LEN {
        kp(b"shell: command too long\n\0", SHELL_COL_ERR);
        return;
    }
    let shell_control_buffer = core::ptr::addr_of_mut!(SHELL_CONTROL_BUFFER) as *mut u8;
    let mut i = 0usize;
    while i <= length {
        *shell_control_buffer.add(i) = *cmdline.add(i) as u8;
        i += 1;
    }
    let raw_statements = core::ptr::addr_of_mut!(SHELL_RAW_STATEMENTS) as *mut *mut c_char;
    let statements = core::ptr::addr_of_mut!(SHELL_STATEMENTS) as *mut *mut c_char;
    let raw_count = shell_split_statements(shell_control_buffer, raw_statements, SHELL_MAX_STATEMENTS);
    if raw_count > SHELL_MAX_STATEMENTS {
        kp(b"shell: too many statements\n\0", SHELL_COL_ERR);
        return;
    }
    let count = shell_normalize_statements(raw_statements, raw_count, statements, 2 * SHELL_MAX_STATEMENTS);
    if count > 2 * SHELL_MAX_STATEMENTS {
        kp(b"shell: too many statements\n\0", SHELL_COL_ERR);
        return;
    }
    let mut stop: i32 = SHELL_STOP_NONE;
    shell_execute_list(statements, count, 0, true, &mut stop);
    if stop != SHELL_STOP_NONE {
        kp(b"shell: unexpected control keyword\n\0", SHELL_COL_ERR);
    }
}
