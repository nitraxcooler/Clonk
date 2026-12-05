//! Per-process userspace filesystem/pipe/console handle layer.
//! Rust port of `src/kernel/userfs.c`.

use core::ffi::{c_char, c_void};
use core::ptr;

use crate::heap::{kfree, kmalloc};
use crate::mem::memset;
use crate::vmm::vm_user_range_writable;

const USERFS_CONSOLE_COLOR: u32 = 0x00FF_FFFF;
const CLONK_FS_MAX_PATH: usize = 256;
const CLONK_FS_MAX_TRANSFER: u64 = 512;
const CLONK_FS_HANDLE_LIMIT: usize = 16;
const CLONK_FS_DIRENT_NAME_MAX: usize = 64;
const CLONK_FD_RESERVED: usize = 3;
const CLONK_FD_MAX: u64 = 16;
const CLONK_PIPE_CAPACITY: usize = 4096;
const CLONK_FD_STDIN: u64 = 1;
const CLONK_FD_STDOUT: u64 = 2;
const CLONK_FD_STDERR: u64 = 3;

const CLONK_FS_OPEN_READ: u32 = 0x01;
const CLONK_FS_OPEN_WRITE: u32 = 0x02;
const CLONK_FS_OPEN_CREATE: u32 = 0x04;
const CLONK_FS_OPEN_TRUNCATE: u32 = 0x08;
const CLONK_FS_OPEN_APPEND: u32 = 0x10;

const CLONK_FS_ERR_INVALID: i64 = -1;
const CLONK_FS_ERR_PATH: i64 = -2;
const CLONK_FS_ERR_NOT_FOUND: i64 = -3;
const CLONK_FS_ERR_NOT_DIRECTORY: i64 = -4;
const CLONK_FS_ERR_IS_DIRECTORY: i64 = -5;
const CLONK_FS_ERR_EXISTS: i64 = -6;
const CLONK_FS_ERR_READ_ONLY: i64 = -7;
const CLONK_FS_ERR_NO_MEMORY: i64 = -8;
const CLONK_FS_ERR_NO_SPACE: i64 = -9;
const CLONK_FS_ERR_BAD_HANDLE: i64 = -10;
const CLONK_FS_ERR_LIMIT: i64 = -11;
const CLONK_FS_ERR_IO: i64 = -12;
const CLONK_FS_ERR_OPERATION: i64 = -13;
const CLONK_FS_ERR_NOT_EMPTY: i64 = -14;

const VFS_TYPE_FILE: u32 = 0;
const VFS_TYPE_DIR: u32 = 1;
const VFS_READDIR_EOF: i32 = 1;
const VFS_ERR_INVALID: i32 = -1;
const VFS_ERR_NOT_FOUND: i32 = -2;
const VFS_ERR_NOT_DIRECTORY: i32 = -3;
const VFS_ERR_IS_DIRECTORY: i32 = -4;
const VFS_ERR_EXISTS: i32 = -5;
const VFS_ERR_NO_MEMORY: i32 = -6;
const VFS_ERR_NO_SPACE: i32 = -7;
const VFS_ERR_READ_ONLY: i32 = -8;
const VFS_ERR_IO: i32 = -9;
const VFS_ERR_LIMIT: i32 = -11;
const VFS_ERR_NOT_EMPTY: i32 = -12;

const CLONK_SYS_FS_OPEN: u64 = 5;
const CLONK_SYS_FS_READ: u64 = 6;
const CLONK_SYS_FS_WRITE: u64 = 7;
const CLONK_SYS_FS_READDIR: u64 = 8;
const CLONK_SYS_FS_CLOSE: u64 = 9;
const CLONK_SYS_FS_MKDIR: u64 = 10;
const CLONK_SYS_FS_UNLINK: u64 = 11;
const CLONK_SYS_FS_RMDIR: u64 = 12;
const CLONK_SYS_PIPE: u64 = 19;
const CLONK_SYS_DUP2: u64 = 20;
const CLONK_SYS_READ_FD: u64 = 21;
const CLONK_SYS_WRITE_FD: u64 = 22;

#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum HandleKind { None = 0, File = 1, PipeRead = 2, PipeWrite = 3, Console = 4 }

#[repr(C)]
struct VfsFile {
    mount: *mut c_void,
    fs_handle: *mut c_void,
    size: u64,
    file_type: u32,
    _pad: u32,
}

#[repr(C)]
struct ClonkFsDirent {
    name: [u8; CLONK_FS_DIRENT_NAME_MAX],
    file_type: u32,
}

#[repr(C)]
struct FileDesc {
    file: VfsFile,
    offset: u64,
    directory_index: u32,
    references: u32,
    path: [u8; CLONK_FS_MAX_PATH],
}

#[repr(C)]
struct Pipe {
    data: [u8; CLONK_PIPE_CAPACITY],
    head: u64,
    tail: u64,
    count: u64,
    readers: usize,
    writers: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Handle {
    in_use: bool,
    kind: u32,
    _pad: [u8; 3],
    flags: u32,
    file: *mut FileDesc,
    pipe: *mut Pipe,
}

#[repr(C)]
pub struct UserfsContext {
    handles: [Handle; CLONK_FS_HANDLE_LIMIT],
}

extern "C" {
    fn vfs_open(path: *const c_char, out: *mut VfsFile) -> i32;
    fn vfs_close(f: *mut VfsFile);
    fn vfs_read(f: *mut VfsFile, offset: u64, size: u64, buf: *mut c_void, got: *mut u64) -> i32;
    fn vfs_write(f: *mut VfsFile, offset: u64, size: u64, buf: *const c_void, written: *mut u64) -> i32;
    fn vfs_truncate(f: *mut VfsFile, size: u64) -> i32;
    fn vfs_readdir(path: *const c_char, idx: i32, name: *mut c_char, name_cap: usize, file_type: *mut u32) -> i32;
    fn vfs_create(path: *const c_char) -> i32;
    fn vfs_unlink(path: *const c_char) -> i32;
    fn vfs_mkdir(path: *const c_char) -> i32;
    fn vfs_rmdir(path: *const c_char) -> i32;
    fn keyboard_try_read_char(tty: u32, character_out: *mut c_char) -> bool;
    fn process_current_tty() -> u32;
    fn vt_putc(tty: u32, c: c_char, fg_color: u32);
    fn vt_backspace(tty: u32);
}

#[inline]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
}

unsafe fn short_name_valid(name: *const u8, length: usize) -> bool {
    let mut base_length = 0usize;
    let mut extension_length = 0usize;
    let mut in_extension = false;
    if length == 0 { return false; }
    let mut i = 0usize;
    while i < length {
        let c = ptr::read(name.add(i)) as char;
        if c == '.' {
            if in_extension || base_length == 0 { return false; }
            in_extension = true;
            i += 1;
            continue;
        }
        let allowed = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_' || c == '-' || c == '~';
        if !allowed { return false; }
        if in_extension { extension_length += 1; if extension_length > 3 { return false; } }
        else { base_length += 1; if base_length > 8 { return false; } }
        i += 1;
    }
    base_length != 0 && (!in_extension || extension_length != 0)
}

unsafe fn normalize_user_path(path: *mut u8) -> bool {
    let mut length = 0usize;
    while length < CLONK_FS_MAX_PATH && ptr::read(path.add(length)) != 0 { length += 1; }
    if length == 0 || length == CLONK_FS_MAX_PATH { return false; }
    if ptr::read(path) != b'/' {
        if length + 1 >= CLONK_FS_MAX_PATH { return false; }
        let mut i = length + 1;
        while i > 0 { ptr::write(path.add(i), ptr::read(path.add(i - 1))); i -= 1; }
        ptr::write(path, b'/');
        length += 1;
    }
    let mut read = 1usize;
    let mut write = 1usize;
    while read < length {
        while read < length && ptr::read(path.add(read)) == b'/' { read += 1; }
        if read == length { break; }
        let start = read;
        while read < length && ptr::read(path.add(read)) != b'/' { read += 1; }
        let component_length = read - start;
        if component_length == 1 && ptr::read(path.add(start)) == b'.' { return false; }
        if component_length == 2 && ptr::read(path.add(start)) == b'.' && ptr::read(path.add(start + 1)) == b'.' { return false; }
        if component_length > 12 || !short_name_valid(path.add(start), component_length) { return false; }
        if write > 1 { ptr::write(path.add(write), b'/'); write += 1; }
        let mut i = 0usize;
        while i < component_length { ptr::write(path.add(write), ptr::read(path.add(start + i))); write += 1; i += 1; }
    }
    ptr::write(path.add(write), 0);
    true
}

#[no_mangle]
pub unsafe extern "C" fn userfs_copy_path(address_space: u64, user_path: u64, path: *mut c_char) -> i32 {
    if path.is_null() { return CLONK_FS_ERR_PATH as i32; }
    let user_limit: u64 = 0x0000_8000_0000_0000;
    if user_path >= user_limit { return CLONK_FS_ERR_PATH as i32; }
    let mut i = 0usize;
    while i < CLONK_FS_MAX_PATH {
        if (i as u64) > user_limit - user_path
            || !crate::usercopy::user_copy_from(address_space, path.add(i) as *mut c_void, user_path + i as u64, 1) {
            return CLONK_FS_ERR_PATH as i32;
        }
        let value = ptr::read(path.add(i));
        if value == 0 {
            return if normalize_user_path(path as *mut u8) { 0 } else { CLONK_FS_ERR_PATH as i32 };
        }
        i += 1;
    }
    CLONK_FS_ERR_PATH as i32
}

#[no_mangle]
pub unsafe extern "C" fn userfs_map_vfs_error(error: i32) -> i64 {
    match error {
        0 => 0,
        VFS_ERR_INVALID => CLONK_FS_ERR_INVALID,
        VFS_ERR_NOT_FOUND => CLONK_FS_ERR_NOT_FOUND,
        VFS_ERR_NOT_DIRECTORY => CLONK_FS_ERR_NOT_DIRECTORY,
        VFS_ERR_IS_DIRECTORY => CLONK_FS_ERR_IS_DIRECTORY,
        VFS_ERR_EXISTS => CLONK_FS_ERR_EXISTS,
        VFS_ERR_READ_ONLY => CLONK_FS_ERR_READ_ONLY,
        VFS_ERR_NO_MEMORY => CLONK_FS_ERR_NO_MEMORY,
        VFS_ERR_NO_SPACE => CLONK_FS_ERR_NO_SPACE,
        VFS_ERR_LIMIT => CLONK_FS_ERR_LIMIT,
        VFS_ERR_IO => CLONK_FS_ERR_IO,
        VFS_ERR_NOT_EMPTY => CLONK_FS_ERR_NOT_EMPTY,
        _ => CLONK_FS_ERR_OPERATION,
    }
}

unsafe fn get_handle(context: *mut UserfsContext, descriptor: u64) -> *mut Handle {
    if context.is_null() || descriptor == 0 || descriptor > CLONK_FD_MAX { return ptr::null_mut(); }
    let handle = &mut (*context).handles[(descriptor - 1) as usize] as *mut Handle;
    if (*handle).in_use { handle } else { ptr::null_mut() }
}

unsafe fn find_free_handle(context: *const UserfsContext) -> usize {
    if context.is_null() { return CLONK_FS_HANDLE_LIMIT; }
    let mut i = CLONK_FD_RESERVED;
    while i < CLONK_FS_HANDLE_LIMIT {
        if !(*context).handles[i].in_use { return i; }
        i += 1;
    }
    CLONK_FS_HANDLE_LIMIT
}

unsafe fn release_file_description(description: *mut FileDesc) {
    if description.is_null() { return; }
    if (*description).references > 0 { (*description).references -= 1; }
    if (*description).references != 0 { return; }
    vfs_close(&mut (*description).file);
    kfree(description as *mut c_void);
}

unsafe fn release_handle(handle: *mut Handle) {
    if handle.is_null() || !(*handle).in_use { return; }
    let kind = (*handle).kind;
    if kind == HandleKind::File as u32 {
        release_file_description((*handle).file);
    } else if kind == HandleKind::PipeRead as u32 {
        let pipe = (*handle).pipe;
        if !pipe.is_null() && (*pipe).readers > 0 { (*pipe).readers -= 1; }
        if !pipe.is_null() && (*pipe).readers == 0 && (*pipe).writers == 0 { kfree(pipe as *mut c_void); }
    } else if kind == HandleKind::PipeWrite as u32 {
        let pipe = (*handle).pipe;
        if !pipe.is_null() && (*pipe).writers > 0 { (*pipe).writers -= 1; }
        if !pipe.is_null() && (*pipe).readers == 0 && (*pipe).writers == 0 { kfree(pipe as *mut c_void); }
    }
    ptr::write_bytes(handle as *mut Handle as *mut u8, 0, core::mem::size_of::<Handle>());
}

unsafe fn duplicate_handle(source: *const Handle, target: *mut Handle) -> bool {
    if source.is_null() || target.is_null() || !(*source).in_use { return false; }
    let kind = (*source).kind;
    if kind == HandleKind::File as u32 {
        if (*source).file.is_null() || (*(*source).file).references == u32::MAX { return false; }
        (*(*source).file).references += 1;
    } else if kind == HandleKind::PipeRead as u32 {
        if (*source).pipe.is_null() { return false; }
        (*(*source).pipe).readers += 1;
    } else if kind == HandleKind::PipeWrite as u32 {
        if (*source).pipe.is_null() { return false; }
        (*(*source).pipe).writers += 1;
    }
    ptr::copy_nonoverlapping(source as *const u8, target as *mut u8, core::mem::size_of::<Handle>());
    (*target).in_use = true;
    true
}

unsafe fn initialize_console_handle(handle: *mut Handle, flags: u32) {
    ptr::write_bytes(handle as *mut Handle as *mut u8, 0, core::mem::size_of::<Handle>());
    (*handle).in_use = true;
    (*handle).kind = HandleKind::Console as u32;
    (*handle).flags = flags;
}

#[no_mangle]
pub unsafe extern "C" fn userfs_create_context() -> *mut UserfsContext {
    let context = kmalloc(core::mem::size_of::<UserfsContext>()) as *mut UserfsContext;
    if context.is_null() { return ptr::null_mut(); }
    ptr::write_bytes(context as *mut u8, 0, core::mem::size_of::<UserfsContext>());
    initialize_console_handle(&mut (*context).handles[(CLONK_FD_STDIN - 1) as usize], CLONK_FS_OPEN_READ);
    initialize_console_handle(&mut (*context).handles[(CLONK_FD_STDOUT - 1) as usize], CLONK_FS_OPEN_WRITE);
    initialize_console_handle(&mut (*context).handles[(CLONK_FD_STDERR - 1) as usize], CLONK_FS_OPEN_WRITE);
    context
}

#[no_mangle]
pub unsafe extern "C" fn userfs_inherit_context(parent: *mut UserfsContext) -> *mut UserfsContext {
    let context = userfs_create_context();
    if context.is_null() || parent.is_null() { return context; }
    let mut i = CLONK_FD_RESERVED;
    while i < CLONK_FS_HANDLE_LIMIT {
        if (*parent).handles[i].in_use {
            if !duplicate_handle(&(*parent).handles[i] as *const Handle, &mut (*context).handles[i] as *mut Handle) {
                userfs_destroy_context(context);
                return ptr::null_mut();
            }
        }
        i += 1;
    }
    context
}

#[no_mangle]
pub unsafe extern "C" fn userfs_destroy_context(context: *mut UserfsContext) {
    if context.is_null() { return; }
    let mut i = 0usize;
    while i < CLONK_FS_HANDLE_LIMIT { release_handle(&mut (*context).handles[i]); i += 1; }
    kfree(context as *mut c_void);
}

unsafe fn syscall_open(context: *mut UserfsContext, address_space: u64, user_path: u64, user_flags: u64) -> i64 {
    let valid_flags = CLONK_FS_OPEN_READ | CLONK_FS_OPEN_WRITE | CLONK_FS_OPEN_CREATE | CLONK_FS_OPEN_TRUNCATE | CLONK_FS_OPEN_APPEND;
    if user_flags > u32::MAX as u64 { return CLONK_FS_ERR_INVALID; }
    let flags = user_flags as u32;
    if (flags & !valid_flags) != 0
        || (flags & (CLONK_FS_OPEN_READ | CLONK_FS_OPEN_WRITE)) == 0
        || ((flags & (CLONK_FS_OPEN_CREATE | CLONK_FS_OPEN_TRUNCATE | CLONK_FS_OPEN_APPEND)) != 0 && (flags & CLONK_FS_OPEN_WRITE) == 0)
        || ((flags & CLONK_FS_OPEN_TRUNCATE) != 0 && (flags & CLONK_FS_OPEN_APPEND) != 0) {
        return CLONK_FS_ERR_INVALID;
    }
    let mut path = [0 as c_char; CLONK_FS_MAX_PATH];
    let path_rc = userfs_copy_path(address_space, user_path, path.as_mut_ptr());
    if path_rc != 0 { return path_rc as i64; }
    let free_slot = find_free_handle(context);
    if free_slot == CLONK_FS_HANDLE_LIMIT { return CLONK_FS_ERR_LIMIT; }

    let mut file: VfsFile = core::mem::zeroed();
    let mut rc = vfs_open(path.as_ptr(), &mut file);
    if rc == VFS_ERR_NOT_FOUND && (flags & CLONK_FS_OPEN_CREATE) != 0 {
        rc = vfs_create(path.as_ptr());
        if rc == 0 { rc = vfs_open(path.as_ptr(), &mut file); }
    }
    if rc != 0 { return userfs_map_vfs_error(rc); }
    if file.file_type != VFS_TYPE_FILE && file.file_type != VFS_TYPE_DIR {
        vfs_close(&mut file); return CLONK_FS_ERR_OPERATION;
    }
    if file.file_type == VFS_TYPE_DIR && (flags & CLONK_FS_OPEN_WRITE) != 0 {
        vfs_close(&mut file); return CLONK_FS_ERR_IS_DIRECTORY;
    }
    if (flags & CLONK_FS_OPEN_TRUNCATE) != 0 {
        rc = vfs_truncate(&mut file, 0);
        if rc != 0 { vfs_close(&mut file); return userfs_map_vfs_error(rc); }
    }
    let description = kmalloc(core::mem::size_of::<FileDesc>()) as *mut FileDesc;
    if description.is_null() { vfs_close(&mut file); return CLONK_FS_ERR_NO_MEMORY; }
    ptr::write_bytes(description as *mut u8, 0, core::mem::size_of::<FileDesc>());
    let file_size = file.size;
    (*description).file = file;
    (*description).offset = if (flags & CLONK_FS_OPEN_APPEND) != 0 { file_size } else { 0 };
    (*description).directory_index = 0;
    (*description).references = 1;
    // copy path
    let mut n = 0usize;
    while n < CLONK_FS_MAX_PATH {
        let b = * (path.as_ptr() as *const u8).add(n);
        (*description).path[n] = b;
        if b == 0 { break; }
        n += 1;
    }
    let handle = &mut (*context).handles[free_slot];
    ptr::write_bytes(handle as *mut Handle as *mut u8, 0, core::mem::size_of::<Handle>());
    handle.in_use = true;
    handle.kind = HandleKind::File as u32;
    handle.flags = flags;
    handle.file = description;
    (free_slot as i64) + 1
}

unsafe fn syscall_file_read(context: *mut UserfsContext, address_space: u64, descriptor: u64, user_buffer: u64, length: u64) -> i64 {
    let handle = get_handle(context, descriptor);
    if handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    if (*handle).kind != HandleKind::File as u32 { return CLONK_FS_ERR_OPERATION; }
    if ((*handle).flags & CLONK_FS_OPEN_READ) == 0 { return CLONK_FS_ERR_OPERATION; }
    if length > CLONK_FS_MAX_TRANSFER { return CLONK_FS_ERR_LIMIT; }
    if length == 0 { return 0; }
    if !vm_user_range_writable(address_space, user_buffer, length) { return CLONK_FS_ERR_INVALID; }
    let description = (*handle).file;
    if description.is_null() { return CLONK_FS_ERR_OPERATION; }
    if (*description).offset > u64::MAX - length { return CLONK_FS_ERR_LIMIT; }
    let mut buffer = [0u8; CLONK_FS_MAX_TRANSFER as usize];
    let mut got = 0u64;
    let rc = vfs_read(&mut (*description).file, (*description).offset, length, buffer.as_mut_ptr() as *mut c_void, &mut got);
    if got > length { return CLONK_FS_ERR_OPERATION; }
    if got == 0 { return if rc == 0 { 0 } else { userfs_map_vfs_error(rc) }; }
    if !crate::usercopy::user_copy_to(address_space, user_buffer, buffer.as_ptr() as *const c_void, got as usize) { return CLONK_FS_ERR_INVALID; }
    (*description).offset += got;
    got as i64
}

unsafe fn syscall_file_write(context: *mut UserfsContext, address_space: u64, descriptor: u64, user_buffer: u64, length: u64) -> i64 {
    let handle = get_handle(context, descriptor);
    if handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    if (*handle).kind != HandleKind::File as u32 { return CLONK_FS_ERR_OPERATION; }
    if ((*handle).flags & CLONK_FS_OPEN_WRITE) == 0 { return CLONK_FS_ERR_OPERATION; }
    if length > CLONK_FS_MAX_TRANSFER { return CLONK_FS_ERR_LIMIT; }
    if length == 0 { return 0; }
    let description = (*handle).file;
    if description.is_null() { return CLONK_FS_ERR_OPERATION; }
    if (*description).offset > u32::MAX as u64 || length > (u32::MAX as u64) - (*description).offset { return CLONK_FS_ERR_LIMIT; }
    let mut buffer = [0u8; CLONK_FS_MAX_TRANSFER as usize];
    if !crate::usercopy::user_copy_from(address_space, buffer.as_mut_ptr() as *mut c_void, user_buffer, length as usize) { return CLONK_FS_ERR_INVALID; }
    let mut written = 0u64;
    let rc = vfs_write(&mut (*description).file, (*description).offset, length, buffer.as_ptr() as *const c_void, &mut written);
    if written > length { return CLONK_FS_ERR_OPERATION; }
    (*description).offset += written;
    if rc != 0 { return userfs_map_vfs_error(rc); }
    written as i64
}

unsafe fn syscall_readdir(context: *mut UserfsContext, address_space: u64, descriptor: u64, user_entry: u64) -> i64 {
    let handle = get_handle(context, descriptor);
    if handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    if (*handle).kind != HandleKind::File as u32 || (*handle).file.is_null() || (*(*handle).file).file.file_type != VFS_TYPE_DIR {
        return CLONK_FS_ERR_NOT_DIRECTORY;
    }
    if (*(*handle).file).directory_index > i32::MAX as u32 { return CLONK_FS_ERR_LIMIT; }
    if !vm_user_range_writable(address_space, user_entry, core::mem::size_of::<ClonkFsDirent>() as u64) { return CLONK_FS_ERR_INVALID; }
    let mut entry: ClonkFsDirent = core::mem::zeroed();
    let mut file_type = 0u32;
    let rc = vfs_readdir((*(*handle).file).path.as_ptr() as *const c_char,
                         (*(*handle).file).directory_index as i32,
                         entry.name.as_mut_ptr() as *mut c_char,
                         entry.name.len(), &mut file_type);
    if rc == VFS_READDIR_EOF { return 0; }
    if rc != 0 { return userfs_map_vfs_error(rc); }
    entry.file_type = file_type;
    if !crate::usercopy::user_copy_to(address_space, user_entry, (&entry as *const ClonkFsDirent) as *const c_void, core::mem::size_of::<ClonkFsDirent>()) {
        return CLONK_FS_ERR_INVALID;
    }
    (*(*handle).file).directory_index += 1;
    1
}

unsafe fn syscall_close(context: *mut UserfsContext, descriptor: u64) -> i64 {
    let handle = get_handle(context, descriptor);
    if handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    release_handle(handle);
    0
}

unsafe fn syscall_path_operation(address_space: u64, user_path: u64, operation: u32) -> i64 {
    let mut path = [0 as c_char; CLONK_FS_MAX_PATH];
    let rc0 = userfs_copy_path(address_space, user_path, path.as_mut_ptr());
    if rc0 != 0 { return rc0 as i64; }
    let rc = if operation == 0 { vfs_unlink(path.as_ptr()) } else if operation == 1 { vfs_mkdir(path.as_ptr()) } else { vfs_rmdir(path.as_ptr()) };
    if rc == 0 { 0 } else { userfs_map_vfs_error(rc) }
}

unsafe fn syscall_pipe(context: *mut UserfsContext, address_space: u64, user_fds: u64) -> i64 {
    if !vm_user_range_writable(address_space, user_fds, (core::mem::size_of::<u64>() * 2) as u64) { return CLONK_FS_ERR_INVALID; }
    let read_slot = find_free_handle(context);
    if read_slot == CLONK_FS_HANDLE_LIMIT { return CLONK_FS_ERR_LIMIT; }
    (*context).handles[read_slot].in_use = true;
    let write_slot = find_free_handle(context);
    if write_slot == CLONK_FS_HANDLE_LIMIT { (*context).handles[read_slot].in_use = false; return CLONK_FS_ERR_LIMIT; }
    let pipe = kmalloc(core::mem::size_of::<Pipe>()) as *mut Pipe;
    if pipe.is_null() { (*context).handles[read_slot].in_use = false; return CLONK_FS_ERR_NO_MEMORY; }
    ptr::write_bytes(pipe as *mut u8, 0, core::mem::size_of::<Pipe>());
    (*pipe).readers = 1;
    (*pipe).writers = 1;
    let read_handle = &mut (*context).handles[read_slot];
    let write_handle = &mut (*context).handles[write_slot];
    ptr::write_bytes(read_handle as *mut Handle as *mut u8, 0, core::mem::size_of::<Handle>());
    ptr::write_bytes(write_handle as *mut Handle as *mut u8, 0, core::mem::size_of::<Handle>());
    read_handle.in_use = true; read_handle.kind = HandleKind::PipeRead as u32; read_handle.flags = CLONK_FS_OPEN_READ; read_handle.pipe = pipe;
    write_handle.in_use = true; write_handle.kind = HandleKind::PipeWrite as u32; write_handle.flags = CLONK_FS_OPEN_WRITE; write_handle.pipe = pipe;
    let fds: [u64; 2] = [(read_slot as u64) + 1, (write_slot as u64) + 1];
    if !crate::usercopy::user_copy_to(address_space, user_fds, fds.as_ptr() as *const c_void, core::mem::size_of::<[u64;2]>()) {
        release_handle(read_handle as *mut Handle);
        release_handle(write_handle as *mut Handle);
        return CLONK_FS_ERR_INVALID;
    }
    0
}

unsafe fn syscall_dup2(context: *mut UserfsContext, old_descriptor: u64, new_descriptor: u64) -> i64 {
    let old_handle = get_handle(context, old_descriptor);
    if old_handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    if new_descriptor == 0 || new_descriptor > CLONK_FD_MAX { return CLONK_FS_ERR_INVALID; }
    if new_descriptor == old_descriptor { return new_descriptor as i64; }
    let new_handle = &mut (*context).handles[(new_descriptor - 1) as usize] as *mut Handle;
    release_handle(new_handle);
    if !duplicate_handle(old_handle, new_handle) { return CLONK_FS_ERR_OPERATION; }
    new_descriptor as i64
}

unsafe fn syscall_console_read(address_space: u64, user_buffer: u64, length: u64) -> i64 {
    if length == 0 { return 0; }
    if !vm_user_range_writable(address_space, user_buffer, 1) { return CLONK_FS_ERR_INVALID; }
    let mut character: c_char = 0;
    if !keyboard_try_read_char(process_current_tty(), &mut character) { return 0; }
    if !crate::usercopy::user_copy_to(address_space, user_buffer, (&character as *const c_char) as *const c_void, 1) { return CLONK_FS_ERR_INVALID; }
    1
}

unsafe fn syscall_console_write(address_space: u64, user_buffer: u64, length: u64) -> i64 {
    if length > CLONK_FS_MAX_TRANSFER { return CLONK_FS_ERR_LIMIT; }
    if length == 0 { return 0; }
    let mut buffer = [0u8; CLONK_FS_MAX_TRANSFER as usize];
    if !crate::usercopy::user_copy_from(address_space, buffer.as_mut_ptr() as *mut c_void, user_buffer, length as usize) { return CLONK_FS_ERR_INVALID; }
    let tty = process_current_tty();
    let mut i = 0u64;
    while i < length {
        let b = buffer[i as usize];
        if b == b'\x08' { outb(0x3F8, b'\x08'); vt_backspace(tty); }
        else { outb(0x3F8, b); vt_putc(tty, b as c_char, USERFS_CONSOLE_COLOR); }
        i += 1;
    }
    length as i64
}

unsafe fn syscall_pipe_read(pipe: *mut Pipe, address_space: u64, user_buffer: u64, length: u64) -> i64 {
    if length == 0 { return 0; }
    if length > CLONK_FS_MAX_TRANSFER { return CLONK_FS_ERR_LIMIT; }
    if !vm_user_range_writable(address_space, user_buffer, length) { return CLONK_FS_ERR_INVALID; }
    if (*pipe).count == 0 { return 0; }
    let mut buffer = [0u8; CLONK_FS_MAX_TRANSFER as usize];
    let mut amount = length;
    if amount > (*pipe).count { amount = (*pipe).count; }
    let mut i = 0u64;
    while i < amount {
        buffer[i as usize] = (*pipe).data[(*pipe).tail as usize];
        (*pipe).tail = ((*pipe).tail + 1) % (CLONK_PIPE_CAPACITY as u64);
        (*pipe).count -= 1;
        i += 1;
    }
    if !crate::usercopy::user_copy_to(address_space, user_buffer, buffer.as_ptr() as *const c_void, amount as usize) { return CLONK_FS_ERR_INVALID; }
    amount as i64
}

unsafe fn syscall_pipe_write(pipe: *mut Pipe, address_space: u64, user_buffer: u64, length: u64) -> i64 {
    if length > CLONK_FS_MAX_TRANSFER { return CLONK_FS_ERR_LIMIT; }
    if length == 0 { return 0; }
    if (*pipe).readers == 0 { return CLONK_FS_ERR_OPERATION; }
    if length > (CLONK_PIPE_CAPACITY as u64) - (*pipe).count { return CLONK_FS_ERR_LIMIT; }
    let mut buffer = [0u8; CLONK_FS_MAX_TRANSFER as usize];
    if !crate::usercopy::user_copy_from(address_space, buffer.as_mut_ptr() as *mut c_void, user_buffer, length as usize) { return CLONK_FS_ERR_INVALID; }
    let mut i = 0u64;
    while i < length {
        (*pipe).data[(*pipe).head as usize] = buffer[i as usize];
        (*pipe).head = ((*pipe).head + 1) % (CLONK_PIPE_CAPACITY as u64);
        (*pipe).count += 1;
        i += 1;
    }
    length as i64
}

unsafe fn syscall_fd_read(context: *mut UserfsContext, address_space: u64, descriptor: u64, user_buffer: u64, length: u64) -> i64 {
    let handle = get_handle(context, descriptor);
    if handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    match (*handle).kind {
        x if x == HandleKind::File as u32 => syscall_file_read(context, address_space, descriptor, user_buffer, length),
        x if x == HandleKind::PipeRead as u32 => {
            if (*handle).pipe.is_null() { return CLONK_FS_ERR_OPERATION; }
            syscall_pipe_read((*handle).pipe, address_space, user_buffer, length)
        }
        x if x == HandleKind::Console as u32 && ((*handle).flags & CLONK_FS_OPEN_READ) != 0 => syscall_console_read(address_space, user_buffer, length),
        _ => CLONK_FS_ERR_OPERATION,
    }
}

unsafe fn syscall_fd_write(context: *mut UserfsContext, address_space: u64, descriptor: u64, user_buffer: u64, length: u64) -> i64 {
    let handle = get_handle(context, descriptor);
    if handle.is_null() { return CLONK_FS_ERR_BAD_HANDLE; }
    match (*handle).kind {
        x if x == HandleKind::File as u32 => syscall_file_write(context, address_space, descriptor, user_buffer, length),
        x if x == HandleKind::PipeWrite as u32 => {
            if (*handle).pipe.is_null() { return CLONK_FS_ERR_OPERATION; }
            syscall_pipe_write((*handle).pipe, address_space, user_buffer, length)
        }
        x if x == HandleKind::Console as u32 && ((*handle).flags & CLONK_FS_OPEN_WRITE) != 0 => syscall_console_write(address_space, user_buffer, length),
        _ => CLONK_FS_ERR_OPERATION,
    }
}

#[no_mangle]
pub unsafe extern "C" fn userfs_handle_syscall(context: *mut UserfsContext, number: u64,
                                                arg1: u64, arg2: u64, arg3: u64,
                                                address_space: u64, result: *mut i64) -> bool {
    if context.is_null() || result.is_null() { return false; }
    let r = match number {
        CLONK_SYS_FS_OPEN => syscall_open(context, address_space, arg1, arg2),
        CLONK_SYS_FS_READ => syscall_file_read(context, address_space, arg1, arg2, arg3),
        CLONK_SYS_FS_WRITE => syscall_file_write(context, address_space, arg1, arg2, arg3),
        CLONK_SYS_FS_READDIR => syscall_readdir(context, address_space, arg1, arg2),
        CLONK_SYS_FS_CLOSE => syscall_close(context, arg1),
        CLONK_SYS_FS_MKDIR => syscall_path_operation(address_space, arg1, 1),
        CLONK_SYS_FS_UNLINK => syscall_path_operation(address_space, arg1, 0),
        CLONK_SYS_FS_RMDIR => syscall_path_operation(address_space, arg1, 2),
        CLONK_SYS_PIPE => syscall_pipe(context, address_space, arg1),
        CLONK_SYS_DUP2 => syscall_dup2(context, arg1, arg2),
        CLONK_SYS_READ_FD => syscall_fd_read(context, address_space, arg1, arg2, arg3),
        CLONK_SYS_WRITE_FD => syscall_fd_write(context, address_space, arg1, arg2, arg3),
        _ => return false,
    };
    *result = r;
    true
}
