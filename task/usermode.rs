//! Ring-3 entry and syscall dispatch.
//!
//! Rust port of `src/kernel/usermode.c`.  Owns the init-process bootstrap
//! (`usermode_run_init`), the syscall dispatcher called from the assembly
//! stub, and the user-fault handler that terminates the faulting process.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use crate::elf::elf_load_user;
use crate::heap::kmalloc;
use crate::kpanic::kernel_panic;
use crate::mem::{memcpy, memset};
use crate::vmm::{
    vm_destroy_address_space, vm_get_active_pml4, vm_get_page_flags_in, vm_switch_address_space,
    vm_user_range_valid, vm_user_range_writable,
};

const USER_OUTPUT_COLOR: u32 = 0x00FF_FFFF;

const CLONK_SYS_WRITE: u64 = 1;
const CLONK_SYS_EXIT: u64 = 2;
const CLONK_SYS_READ: u64 = 3;
const CLONK_SYS_CLEAR: u64 = 4;
const CLONK_SYS_SPAWN: u64 = 13;
const CLONK_SYS_WAIT: u64 = 14;
const CLONK_SYS_YIELD: u64 = 15;
const CLONK_SYS_GETPID: u64 = 16;
const CLONK_SYS_GETCWD: u64 = 17;
const CLONK_SYS_CHDIR: u64 = 18;
const CLONK_SYS_GETPROCS: u64 = 23;
const CLONK_SYS_KILL: u64 = 24;
const CLONK_SYS_GETTIME: u64 = 25;
const CLONK_SYS_PANIC: u64 = 26;

const CLONK_PROCESS_ERR_INVALID: i64 = -1;
const CLONK_PROCESS_ERR_PATH: i64 = -2;
const CLONK_PROCESS_ERR_NOT_FOUND: i64 = -3;
const CLONK_PROCESS_ERR_IS_DIRECTORY: i64 = -4;
const CLONK_PROCESS_ERR_NO_MEMORY: i64 = -8;
const CLONK_PROCESS_ERR_IO: i64 = -12;
const CLONK_PROCESS_ERR_IMAGE_LIMIT: i64 = -14;

const CLONK_FS_MAX_PATH: usize = 256;
const CLONK_FS_MAX_TRANSFER: u64 = 512;
const CLONK_FS_ERR_INVALID: i64 = -1;
const CLONK_FS_ERR_PATH: i64 = -2;
const CLONK_FS_ERR_LIMIT: i64 = -11;

const VFS_TYPE_FILE: u32 = 0;
const VFS_ERR_INVALID: i32 = -1;
const VFS_ERR_NOT_FOUND: i32 = -2;
const VFS_ERR_NOT_DIRECTORY: i32 = -3;
const VFS_ERR_IS_DIRECTORY: i32 = -4;
const VFS_ERR_NO_MEMORY: i32 = -6;

const CLONK_SPAWN_MAX_ARGC: usize = 32;
const CLONK_SPAWN_MAX_ARG_LEN: usize = 255;
const CLONK_SPAWN_MAX_ARG_BYTES: usize = 4096;
const PROCESS_EXECUTABLE_MAX_SIZE: u64 = 1024 * 1024;
const CLONK_PROCESS_INFO_LIMIT: u64 = 8;
const VMM_PAGE_USER: u64 = 0x004;

#[repr(C)]
#[derive(Clone, Copy)]
struct ClonkProcessInfo {
    pid: u64,
    parent_pid: u64,
    state: u32,
    tty: u32,
    exit_status: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ClonkTimeInfo {
    unix_seconds: i64,
    nanoseconds: u64,
    boot_timestamp: i64,
    uptime_ticks: u64,
    tick_rate_hz: u32,
    _pad: u32,
}

#[repr(C)]
struct VfsFile {
    mount: *mut c_void,
    fs_handle: *mut c_void,
    size: u64,
    file_type: u32,
    _pad: u32,
}

#[repr(C)]
#[repr(C)]
pub struct LimineFile {
    pub revision: u64,
    pub address: *mut c_void,
    pub size: u64,
    pub path: *mut c_char,
    pub string: *mut c_char,
    pub media_type: u32,
    pub unused: u32,
    pub tftp_ip: u32,
    pub tftp_port: u32,
    pub partition_index: u32,
    pub mbr_disk_id: u32,
    pub gpt_disk_uuid: *mut c_void,
    pub gpt_part_uuid: *mut c_void,
    pub part_uuid: *mut c_void,
}

#[repr(C)]
pub struct LimineModuleResponse {
    pub revision: u64,
    pub module_count: u64,
    pub modules: *mut *mut LimineFile,
}

#[repr(C)]
pub struct LimineModuleRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut LimineModuleResponse,
    pub internal_module_count: u64,
    pub internal_modules: *mut *mut LimineFile,
}

extern "C" {
    static _binary_build_userspace_init_elf_start: u8;
    static _binary_build_userspace_init_elf_end: u8;
    pub static limine_module_request: LimineModuleRequest;

    fn arch_enter_user(entry_point: u64, stack_pointer: u64);
    fn arch_return_to_kernel() -> !;
    fn arch_set_kernel_stack(stack_top: u64);
    fn arch_kernel_stack_top() -> u64;

    fn keyboard_set_user_mode(active: bool);
    fn keyboard_try_read_char(tty: u32, character_out: *mut c_char) -> bool;

    fn vt_putc(tty: u32, c: c_char, fg_color: u32);
    fn vt_backspace(tty: u32);
    fn vt_clear(tty: u32);

    fn time_now(out: *mut ClonkTimeInfo);

    fn userfs_copy_path(address_space: u64, user_path: u64, path: *mut c_char) -> i32;
    fn userfs_map_vfs_error(error: i32) -> i64;
    fn userfs_handle_syscall(context: *mut c_void, number: u64, arg1: u64, arg2: u64,
                             arg3: u64, address_space: u64, result: *mut i64) -> bool;

    fn process_current_address_space() -> u64;
    fn process_current_pid() -> u64;
    fn process_current_tty() -> u32;
    fn process_current_userfs() -> *mut c_void;
    fn process_current_cwd() -> *mut c_char;
    fn process_manager_start_init(address_space: u64) -> bool;
    fn process_spawn_image_with_argv(image: *const c_void, image_size: usize,
                                     argv: *const *const c_char, argc: i32) -> i64;
    fn process_wait(pid: u64, status_address: u64) -> i64;
    fn process_snapshot(entries: *mut ClonkProcessInfo, capacity: usize) -> usize;
    fn process_kill(pid: u64, signal: u64) -> i64;
    fn process_request_yield();
    fn process_block_current_on_keyboard_wait(user_buffer: u64, frame: *mut u64) -> bool;
    fn process_exit_current(status: i64) -> bool;
    fn process_prepare_init_exit() -> bool;
    fn process_terminate_current(status: i64) -> *mut u64;
    fn process_reap_deferred_stacks();

    fn vfs_open(path: *const c_char, out: *mut VfsFile) -> i32;
    fn vfs_close(f: *mut VfsFile);
    fn vfs_read(f: *mut VfsFile, offset: u64, size: u64, buf: *mut c_void, got: *mut u64) -> i32;
    fn vfs_chdir(path: *const c_char, cwd: *const c_char, new_cwd: *mut c_char,
                 cap: usize) -> i32;
}

#[no_mangle]
pub static mut arch_saved_kernel_rsp: u64 = 0;
#[no_mangle]
pub static mut arch_saved_kernel_rflags: u64 = 0;

#[inline]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                     options(nomem, nostack, preserves_flags));
}

unsafe fn serial_write(text: *const c_char) {
    let mut p = text as *const u8;
    while ptr::read(p) != 0 {
        outb(0x3F8, ptr::read(p));
        p = p.add(1);
    }
}

unsafe fn serial_decimal(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 { break; }
    }
    while count != 0 {
        count -= 1;
        outb(0x3F8, digits[count]);
    }
}


unsafe fn string_contains(text: *const c_char, needle: *const c_char) -> bool {
    if text.is_null() || needle.is_null() { return false; }
    let text = text as *const u8;
    let needle = needle as *const u8;
    let mut t = 0usize;
    while ptr::read(text.add(t)) != 0 {
        let mut a = t;
        let mut b = 0usize;
        while ptr::read(text.add(a)) != 0 && ptr::read(needle.add(b)) != 0
            && ptr::read(text.add(a)) == ptr::read(needle.add(b))
        {
            a += 1;
            b += 1;
        }
        if ptr::read(needle.add(b)) == 0 { return true; }
        t += 1;
    }
    false
}

unsafe fn find_module(name: *const c_char) -> *mut LimineFile {
    let req = ptr::addr_of!(limine_module_request);
    let response = ptr::read_volatile(ptr::addr_of!((*req).response));
    if response.is_null() { return ptr::null_mut(); }
    let count = (*response).module_count;
    let mut i = 0u64;
    while i < count {
        let module = *(*response).modules.add(i as usize);
        if !module.is_null()
            && (string_contains((*module).path, name)
                || string_contains((*module).string, name))
        {
            return module;
        }
        i += 1;
    }
    ptr::null_mut()
}

unsafe fn find_init_module() -> *mut LimineFile {
    find_module(b"init.elf\0".as_ptr() as *const c_char)
}

struct SpawnArgvStorage {
    argc: usize,
    strings: [*mut c_char; CLONK_SPAWN_MAX_ARGC],
}

unsafe fn free_spawn_argv(argv_store: *mut SpawnArgvStorage) {
    if argv_store.is_null() { return; }
    let mut i = 0usize;
    while i < (*argv_store).argc {
        let p = (*argv_store).strings[i];
        if !p.is_null() {
            crate::heap::kfree(p as *mut c_void);
            (*argv_store).strings[i] = ptr::null_mut();
        }
        i += 1;
    }
    (*argv_store).argc = 0;
}

unsafe fn strlen_c(s: *const c_char) -> usize {
    let mut n = 0usize;
    while ptr::read(s.add(n)) != 0 { n += 1; }
    n
}

unsafe fn copy_argv_from_user(address_space: u64, user_argv: u64, user_argc: u64,
                              path: *const c_char, argv_store: *mut SpawnArgvStorage) -> i64 {
    if argv_store.is_null() { return CLONK_PROCESS_ERR_INVALID; }
    memset(argv_store as *mut c_void, 0, size_of::<SpawnArgvStorage>());

    let argc: usize = if user_argc == 0 { 1 } else { user_argc as usize };
    if user_argc > CLONK_SPAWN_MAX_ARGC as u64 { return CLONK_PROCESS_ERR_PATH; }
    if user_argc == 0 && user_argv != 0 { return CLONK_PROCESS_ERR_PATH; }

    if user_argc == 0 {
        let path_len = strlen_c(path);
        if path_len == 0 || path_len > CLONK_SPAWN_MAX_ARG_LEN {
            return CLONK_PROCESS_ERR_PATH;
        }
        let buf = kmalloc(path_len + 1) as *mut c_char;
        if buf.is_null() { return CLONK_PROCESS_ERR_NO_MEMORY; }
        memcpy(buf as *mut c_void, path as *const c_void, path_len + 1);
        (*argv_store).strings[0] = buf;
        (*argv_store).argc = 1;
        return 0;
    }

    let argv_ptrs = kmalloc(size_of::<u64>() * argc) as *mut u64;
    if argv_ptrs.is_null() { return CLONK_PROCESS_ERR_NO_MEMORY; }
    if !crate::usercopy::user_copy_from(address_space, argv_ptrs as *mut c_void, user_argv,
                                        size_of::<u64>() * argc) {
        crate::heap::kfree(argv_ptrs as *mut c_void);
        return CLONK_PROCESS_ERR_PATH;
    }

    let mut total_bytes: usize = 0;
    let mut i = 0usize;
    while i < argc {
        let pointer = *argv_ptrs.add(i);
        if pointer == 0 || pointer >= 0x0000_8000_0000_0000 {
            crate::heap::kfree(argv_ptrs as *mut c_void);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_PATH;
        }

        let mut length: usize = 0;
        while length < CLONK_SPAWN_MAX_ARG_LEN {
            let mut ch: u8 = 0;
            if !crate::usercopy::user_copy_from(address_space, (&mut ch as *mut u8).cast(),
                                                pointer + length as u64, 1) {
                crate::heap::kfree(argv_ptrs as *mut c_void);
                free_spawn_argv(argv_store);
                return CLONK_PROCESS_ERR_PATH;
            }
            if ch == 0 { break; }
            length += 1;
        }
        if length == 0 || length > CLONK_SPAWN_MAX_ARG_LEN {
            crate::heap::kfree(argv_ptrs as *mut c_void);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_PATH;
        }
        if total_bytes + length + 1 > CLONK_SPAWN_MAX_ARG_BYTES {
            crate::heap::kfree(argv_ptrs as *mut c_void);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_PATH;
        }

        let buf = kmalloc(length + 1) as *mut c_char;
        if buf.is_null() {
            crate::heap::kfree(argv_ptrs as *mut c_void);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_NO_MEMORY;
        }
        let mut copied: usize = 0;
        while copied < length {
            let mut ch: u8 = 0;
            if !crate::usercopy::user_copy_from(address_space, (&mut ch as *mut u8).cast(),
                                                pointer + copied as u64, 1) {
                crate::heap::kfree(argv_ptrs as *mut c_void);
                free_spawn_argv(argv_store);
                return CLONK_PROCESS_ERR_PATH;
            }
            *buf.add(copied) = ch as c_char;
            copied += 1;
        }
        *buf.add(length) = 0;
        (*argv_store).strings[i] = buf;
        total_bytes += length + 1;
        i += 1;
    }
    (*argv_store).argc = argc;
    crate::heap::kfree(argv_ptrs as *mut c_void);
    0
}unsafe fn spawn_vfs_file(address_space: u64, user_path: u64, user_argv: u64,
                         user_argc: u64) -> i64 {
    let mut path = [0 as c_char; CLONK_FS_MAX_PATH];
    if userfs_copy_path(address_space, user_path, path.as_mut_ptr()) != 0 {
        return CLONK_PROCESS_ERR_PATH;
    }

    let mut argv_store = SpawnArgvStorage { argc: 0, strings: [ptr::null_mut(); CLONK_SPAWN_MAX_ARGC] };
    let has_args = user_argv != 0 || user_argc != 0;
    if has_args {
        let rc = copy_argv_from_user(address_space, user_argv, user_argc,
                                     path.as_ptr(), &mut argv_store);
        if rc != 0 { return rc; }
    } else {
        let rc = copy_argv_from_user(address_space, 0, 0, path.as_ptr(), &mut argv_store);
        if rc != 0 { return rc; }
    }

    let mut argv: [*const c_char; CLONK_SPAWN_MAX_ARGC + 1] = [ptr::null(); CLONK_SPAWN_MAX_ARGC + 1];
    let mut i = 0usize;
    while i < argv_store.argc {
        argv[i] = argv_store.strings[i] as *const c_char;
        i += 1;
    }
    argv[argv_store.argc] = ptr::null();

    let mut file: VfsFile = core::mem::zeroed();
    let rc = vfs_open(path.as_ptr(), &mut file);
    if rc != 0 {
        free_spawn_argv(&mut argv_store);
        return match rc {
            VFS_ERR_NOT_FOUND => CLONK_PROCESS_ERR_NOT_FOUND,
            VFS_ERR_INVALID => CLONK_PROCESS_ERR_PATH,
            VFS_ERR_IS_DIRECTORY => CLONK_PROCESS_ERR_IS_DIRECTORY,
            VFS_ERR_NOT_DIRECTORY => CLONK_PROCESS_ERR_PATH,
            VFS_ERR_NO_MEMORY => CLONK_PROCESS_ERR_NO_MEMORY,
            _ => CLONK_PROCESS_ERR_IO,
        };
    }

    if file.file_type != VFS_TYPE_FILE {
        vfs_close(&mut file);
        free_spawn_argv(&mut argv_store);
        return CLONK_PROCESS_ERR_IS_DIRECTORY;
    }
    if file.size == 0 {
        vfs_close(&mut file);
        free_spawn_argv(&mut argv_store);
        return CLONK_PROCESS_ERR_INVALID;
    }
    if file.size > PROCESS_EXECUTABLE_MAX_SIZE || file.size > (usize::MAX as u64) {
        vfs_close(&mut file);
        free_spawn_argv(&mut argv_store);
        return CLONK_PROCESS_ERR_IMAGE_LIMIT;
    }

    let image_size = file.size as usize;
    let image = kmalloc(image_size) as *mut u8;
    if image.is_null() {
        vfs_close(&mut file);
        free_spawn_argv(&mut argv_store);
        return CLONK_PROCESS_ERR_NO_MEMORY;
    }

    let mut offset = 0u64;
    let mut read_ok = true;
    while offset < file.size {
        let mut request = file.size - offset;
        if request > CLONK_FS_MAX_TRANSFER { request = CLONK_FS_MAX_TRANSFER; }
        let mut received = 0u64;
        let r = vfs_read(&mut file, offset, request, image.add(offset as usize) as *mut c_void,
                         &mut received);
        if r != 0 || received == 0 || received > request || received > file.size - offset {
            read_ok = false;
            break;
        }
        offset += received;
    }

    vfs_close(&mut file);
    if !read_ok || offset != image_size as u64 {
        crate::heap::kfree(image as *mut c_void);
        free_spawn_argv(&mut argv_store);
        return CLONK_PROCESS_ERR_IO;
    }

    let result = process_spawn_image_with_argv(image as *const c_void, image_size,
                                               argv.as_ptr(), argv_store.argc as i32);
    crate::heap::kfree(image as *mut c_void);
    free_spawn_argv(&mut argv_store);
    result
}

#[no_mangle]
pub unsafe extern "C" fn process_return_to_kernel() {
    arch_return_to_kernel();
}

#[no_mangle]
pub unsafe extern "C" fn usermode_run_init() {
    let module = find_init_module();
    let init_addr: *const c_void;
    let init_size: usize;
    if !module.is_null() && !(*module).address.is_null() && (*module).size > 0 {
        init_addr = (*module).address as *const c_void;
        init_size = (*module).size as usize;
    } else {
        init_addr = ptr::addr_of!(_binary_build_userspace_init_elf_start) as *const c_void;
        let start = ptr::addr_of!(_binary_build_userspace_init_elf_start) as usize;
        let end = ptr::addr_of!(_binary_build_userspace_init_elf_end) as usize;
        init_size = end - start;
    }
    if init_addr.is_null() || init_size == 0 {
        kernel_panic(b"INIT_MODULE_MISSING\0".as_ptr() as *const c_char);
    }

    let mut entry_point = 0u64;
    let mut stack_pointer = 0u64;
    let mut address_space = 0u64;
    if !elf_load_user(init_addr, init_size, &mut address_space, &mut entry_point, &mut stack_pointer) {
        kernel_panic(b"INIT_ELF_INVALID\0".as_ptr() as *const c_char);
    }
    if !process_manager_start_init(address_space) {
        let _ = vm_destroy_address_space(address_space);
        kernel_panic(b"INIT_PROCESS_CREATE_FAILED\0".as_ptr() as *const c_char);
    }

    keyboard_set_user_mode(true);
    serial_write(b"USER: entering /init\n\0".as_ptr() as *const c_char);
    vm_switch_address_space(address_space);
    arch_set_kernel_stack(arch_kernel_stack_top());
    arch_enter_user(entry_point, stack_pointer);
    keyboard_set_user_mode(false);
    serial_write(b"USER: /init exited; kernel resumed\n\0".as_ptr() as *const c_char);
    process_reap_deferred_stacks();
}
#[no_mangle]
pub unsafe extern "C" fn syscall_dispatch(saved_registers: *const u64) -> i64 {
    let number = *saved_registers.add(14);
    let arg1 = *saved_registers.add(9);
    let arg2 = *saved_registers.add(10);
    let arg3 = *saved_registers.add(11);
    let address_space = process_current_address_space();

    if address_space == 0 || vm_get_active_pml4() != address_space {
        kernel_panic(b"SYSCALL_WITHOUT_CURRENT_PROCESS\0".as_ptr() as *const c_char);
    }

    if number == CLONK_SYS_WRITE {
        if arg2 > 256 || !vm_user_range_valid(address_space, arg1, arg2) {
            return -1;
        }
        let mut text = [0u8; 256];
        if !crate::usercopy::user_copy_from(address_space, text.as_mut_ptr() as *mut c_void,
                                            arg1, arg2 as usize) {
            return -1;
        }
        let tty = process_current_tty();
        let mut i = 0u64;
        while i < arg2 {
            let ch = text[i as usize];
            if ch == b'\x08' {
                outb(0x3F8, b'\x08');
                vt_backspace(tty);
            } else {
                outb(0x3F8, ch);
                vt_putc(tty, ch as c_char, USER_OUTPUT_COLOR);
            }
            i += 1;
        }
        return 0;
    }

    if number == CLONK_SYS_READ {
        let mut flags = 0u64;
        if arg2 != 1 || !vm_user_range_valid(address_space, arg1, 1)
            || !vm_user_range_writable(address_space, arg1, 1)
            || !vm_get_page_flags_in(address_space, arg1, &mut flags)
            || (flags & VMM_PAGE_USER) == 0
        {
            return -1;
        }
        let mut character: c_char = 0;
        if keyboard_try_read_char(process_current_tty(), &mut character) {
            if !crate::usercopy::user_copy_to(address_space, arg1,
                                              (&character as *const c_char).cast(), 1) {
                return -1;
            }
            return 1;
        }
        if !process_block_current_on_keyboard_wait(arg1, saved_registers as *mut u64) {
            return -1;
        }
        return 0;
    }

    if number == CLONK_SYS_CLEAR {
        if arg1 != 0 || arg2 != 0 { return -1; }
        vt_clear(process_current_tty());
        return 0;
    }

    if number == CLONK_SYS_EXIT {
        if process_current_pid() == 1 {
            if !process_prepare_init_exit() { return -1; }
            keyboard_set_user_mode(false);
            process_return_to_kernel();
        }
        if !process_exit_current(arg1 as i64) { return -1; }
        return 0;
    }

    if number == CLONK_SYS_SPAWN {
        if arg3 > CLONK_SPAWN_MAX_ARGC as u64 { return CLONK_PROCESS_ERR_PATH; }
        if arg3 == 0 {
            if arg2 != 0 { return CLONK_PROCESS_ERR_PATH; }
            return spawn_vfs_file(address_space, arg1, 0, 0);
        }
        return spawn_vfs_file(address_space, arg1, arg2, arg3);
    }

    if number == CLONK_SYS_WAIT {
        if arg3 != 0 { return -1; }
        return process_wait(arg1, arg2);
    }

    if number == CLONK_SYS_YIELD {
        if arg1 != 0 || arg2 != 0 || arg3 != 0 { return -1; }
        process_request_yield();
        return 0;
    }

    if number == CLONK_SYS_GETPID {
        if arg1 != 0 || arg2 != 0 || arg3 != 0 { return -1; }
        return process_current_pid() as i64;
    }

    if number == CLONK_SYS_GETCWD {
        if arg2 == 0 || arg2 > CLONK_FS_MAX_PATH as u64
            || !vm_user_range_valid(address_space, arg1, arg2)
            || !vm_user_range_writable(address_space, arg1, arg2)
        {
            return CLONK_FS_ERR_INVALID;
        }
        let cwd = process_current_cwd();
        if cwd.is_null() { return CLONK_FS_ERR_INVALID; }
        let mut length: usize = 0;
        while ptr::read(cwd.add(length)) != 0 { length += 1; }
        if length + 1 > arg2 as usize { return CLONK_FS_ERR_LIMIT; }
        if !crate::usercopy::user_copy_to(address_space, arg1, cwd as *const c_void, length + 1) {
            return CLONK_FS_ERR_INVALID;
        }
        return 0;
    }

    if number == CLONK_SYS_CHDIR {
        if arg2 != 0 || arg3 != 0 { return -1; }
        let mut path = [0 as c_char; CLONK_FS_MAX_PATH];
        let user_limit: u64 = 0x0000_8000_0000_0000;
        if arg1 >= user_limit { return CLONK_FS_ERR_PATH; }
        let mut i: usize = 0;
        while i < CLONK_FS_MAX_PATH {
            if (i as u64) > user_limit - arg1
                || !crate::usercopy::user_copy_from(address_space,
                    (&mut path[i] as *mut c_char).cast(), arg1 + i as u64, 1)
            {
                return CLONK_FS_ERR_PATH;
            }
            if path[i] == 0 { break; }
            if i + 1 == CLONK_FS_MAX_PATH { return CLONK_FS_ERR_PATH; }
            i += 1;
        }
        let cwd = process_current_cwd();
        if cwd.is_null() { return CLONK_FS_ERR_INVALID; }
        return userfs_map_vfs_error(vfs_chdir(path.as_ptr(), cwd as *const c_char, cwd,
                                              CLONK_FS_MAX_PATH));
    }

    if number == CLONK_SYS_GETPROCS {
        if arg3 != 0 || arg2 > CLONK_PROCESS_INFO_LIMIT {
            return CLONK_FS_ERR_INVALID;
        }
        let capacity = arg2 as usize;
        let bytes = capacity * size_of::<ClonkProcessInfo>();
        if bytes != 0 && !vm_user_range_writable(address_space, arg1, bytes as u64) {
            return CLONK_FS_ERR_INVALID;
        }
        let mut entries: [ClonkProcessInfo; CLONK_PROCESS_INFO_LIMIT as usize] = core::mem::zeroed();
        let count = process_snapshot(entries.as_mut_ptr(), capacity);
        if bytes != 0 && !crate::usercopy::user_copy_to(address_space, arg1,
                                                         entries.as_ptr() as *const c_void, bytes) {
            return CLONK_FS_ERR_INVALID;
        }
        return count as i64;
    }

    if number == CLONK_SYS_KILL {
        if arg3 != 0 { return CLONK_PROCESS_ERR_INVALID; }
        return process_kill(arg1, arg2);
    }

    if number == CLONK_SYS_GETTIME {
        if arg2 != 0 || arg3 != 0
            || !vm_user_range_writable(address_space, arg1, size_of::<ClonkTimeInfo>() as u64)
        {
            return CLONK_FS_ERR_INVALID;
        }
        let mut info: ClonkTimeInfo = core::mem::zeroed();
        time_now(&mut info);
        if !crate::usercopy::user_copy_to(address_space, arg1,
                                          (&info as *const ClonkTimeInfo).cast(),
                                          size_of::<ClonkTimeInfo>()) {
            return CLONK_FS_ERR_INVALID;
        }
        return 0;
    }

    if number == CLONK_SYS_PANIC {
        let default_reason = b"Kernel Panic\0".as_ptr() as *const c_char;
        let mut reason_buf = [0u8; 256];
        let mut reason = default_reason;
        if arg1 != 0 && vm_user_range_valid(address_space, arg1, 1) {
            let mut i = 0usize;
            let mut copied = true;
            while i + 1 < reason_buf.len() {
                let mut byte: u8 = 0;
                if !crate::usercopy::user_copy_from(
                    address_space,
                    (&mut byte as *mut u8).cast(),
                    arg1 + i as u64,
                    1,
                ) {
                    copied = false;
                    break;
                }
                if byte == 0 {
                    break;
                }
                reason_buf[i] = byte;
                i += 1;
            }
            if copied && i > 0 {
                reason_buf[i] = 0;
                reason = reason_buf.as_ptr() as *const c_char;
            }
        }
        kernel_panic(reason);
        return -1;
    }

    let mut filesystem_result: i64 = 0;
    if userfs_handle_syscall(process_current_userfs(), number, arg1, arg2, arg3,
                             address_space, &mut filesystem_result) {
        return filesystem_result;
    }
    -1
}

#[no_mangle]
pub unsafe extern "C" fn user_process_fault(saved_registers: *mut u64, vector: u64,
                                            rip: u64, error_code: u64) -> *mut u64 {
    let _ = (saved_registers, rip, error_code);
    let pid = process_current_pid();
    if pid == 0 {
        kernel_panic(b"USER_EXCEPTION_WITHOUT_PROCESS\0".as_ptr() as *const c_char);
    }
    serial_write(b"USER: process \0".as_ptr() as *const c_char);
    serial_decimal(pid);
    serial_write(b" terminated by exception \0".as_ptr() as *const c_char);
    serial_decimal(vector);
    serial_write(b"\n\0".as_ptr() as *const c_char);
    process_terminate_current(-((vector as i64) + 128))
}
