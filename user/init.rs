//! Clonk userspace shell. Rust port of `user/init.c`.
#![no_std]
#![no_main]

use core::ffi::c_char;
use core::ffi::c_void;
use core::ptr;

#[path = "sys.rs"]
mod sys_base; // syscall helpers + panic handler + libc routines

// ---- syscall numbers ----
const SYS_WRITE: u64 = 1;
const SYS_EXIT: u64 = 2;
const SYS_READ: u64 = 3;
const SYS_CLEAR: u64 = 4;
const SYS_FS_OPEN: u64 = 5;
const SYS_FS_READ: u64 = 6;
const SYS_FS_WRITE: u64 = 7;
const SYS_FS_READDIR: u64 = 8;
const SYS_FS_CLOSE: u64 = 9;
const SYS_FS_MKDIR: u64 = 10;
const SYS_FS_UNLINK: u64 = 11;
const SYS_FS_RMDIR: u64 = 12;
const SYS_SPAWN: u64 = 13;
const SYS_WAIT: u64 = 14;
const SYS_YIELD: u64 = 15;
const SYS_GETPID: u64 = 16;
const SYS_GETCWD: u64 = 17;
const SYS_CHDIR: u64 = 18;
const SYS_PIPE: u64 = 19;
const SYS_DUP2: u64 = 20;
const SYS_READ_FD: u64 = 21;
const SYS_WRITE_FD: u64 = 22;
const SYS_GETPROCS: u64 = 23;
const SYS_KILL: u64 = 24;
const SYS_GETTIME: u64 = 25;
const SYS_PANIC: u64 = 26;

// ---- ABI constants ----
const FD_STDIN: u64 = 1;
const FD_STDOUT: u64 = 2;
const FD_RESERVED: u64 = 3;
const FD_MAX: u64 = 16;
const FS_MAX_PATH: usize = 256;
const FS_MAX_TRANSFER: usize = 512;
const FS_HANDLE_LIMIT: usize = 16;
const FS_DIRENT_NAME_MAX: usize = 64;

const FS_OPEN_READ: u32 = 0x01;
const FS_OPEN_WRITE: u32 = 0x02;
const FS_OPEN_CREATE: u32 = 0x04;
const FS_OPEN_TRUNCATE: u32 = 0x08;
const FS_OPEN_APPEND: u32 = 0x10;

const FS_TYPE_DIR: u32 = 1;

const FS_ERR_INVALID: i64 = -1;
const FS_ERR_PATH: i64 = -2;
const FS_ERR_NOT_FOUND: i64 = -3;
const FS_ERR_NOT_DIRECTORY: i64 = -4;
const FS_ERR_IS_DIRECTORY: i64 = -5;
const FS_ERR_EXISTS: i64 = -6;
const FS_ERR_READ_ONLY: i64 = -7;
const FS_ERR_NO_MEMORY: i64 = -8;
const FS_ERR_NO_SPACE: i64 = -9;
const FS_ERR_BAD_HANDLE: i64 = -10;
const FS_ERR_LIMIT: i64 = -11;
const FS_ERR_IO: i64 = -12;
const FS_ERR_OPERATION: i64 = -13;
const FS_ERR_NOT_EMPTY: i64 = -14;

const PROCESS_ERR_INVALID: i64 = -1;
const PROCESS_ERR_PATH: i64 = -2;
const PROCESS_ERR_NOT_FOUND: i64 = -3;
const PROCESS_ERR_IS_DIRECTORY: i64 = -4;
const PROCESS_ERR_NO_MEMORY: i64 = -8;
const PROCESS_ERR_LIMIT: i64 = -11;
const PROCESS_ERR_IO: i64 = -12;
const PROCESS_ERR_IMAGE_LIMIT: i64 = -14;

const SIG_TERM: u64 = 15;
const PROC_STATE_READY: u32 = 1;
const PROC_STATE_RUNNING: u32 = 2;
const PROC_STATE_BLOCKED: u32 = 3;
const PROC_STATE_ZOMBIE: u32 = 4;
const PROCESS_INFO_LIMIT: usize = 8;
const SPAWN_MAX_ARGC: usize = 32;

// ---- shell sizing ----
const INPUT_BUFFER_SIZE: usize = 512;
const TEXT_BUFFER_SIZE: usize = 16384;
const MAX_LINE_RECORDS: usize = 1024;
const HISTORY_LIMIT: usize = 20;
const MAX_COMMAND_TOKENS: usize = 16;
const MAX_COMMAND_PATHS: usize = 8;
const MAX_REMOVE_ENTRIES: usize = 64;
const MAX_PIPELINE_STAGES: usize = 8;
const MAX_CUT_FIELDS: usize = 256;
const CONTROL_BUFFER_SIZE: usize = 2048;
const MAX_CONTROL_STATEMENTS: usize = 64;
const MAX_SHELL_VARS: usize = 32;
const MAX_VAR_NAME: usize = 64;
const MAX_VAR_VALUE: usize = FS_MAX_PATH;
const MAX_LOOP_ITERATIONS: usize = 1000;
const MAX_EXECUTE_NESTING: usize = 16;

#[repr(C)]
pub struct ClonkFsDirent {
    pub name: [u8; FS_DIRENT_NAME_MAX],
    pub type_: u32,
}

#[repr(C)]
pub struct ClonkProcessInfo {
    pub pid: u64,
    pub parent_pid: u64,
    pub state: u32,
    pub tty: u32,
    pub exit_status: i64,
}

#[repr(C)]
pub struct ClonkTimeInfo {
    pub unix_seconds: i64,
    pub nanoseconds: u64,
    pub boot_timestamp: i64,
    pub uptime_ticks: u64,
    pub tick_rate_hz: u32,
}

// ---- syscall helpers ----

unsafe fn syscall2(number: u64, arg1: u64, arg2: u64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "int 0x80",
        inlateout("rax") number as i64 => ret,
        in("rdi") arg1,
        in("rsi") arg2,
        in("rdx") 0u64,
        options(nostack, preserves_flags),
    );
    ret
}

unsafe fn syscall3(number: u64, arg1: u64, arg2: u64, arg3: u64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "int 0x80",
        inlateout("rax") number as i64 => ret,
        in("rdi") arg1,
        in("rsi") arg2,
        in("rdx") arg3,
        options(nostack, preserves_flags),
    );
    ret
}

unsafe fn syscall0(number: u64) -> i64 {
    syscall2(number, 0, 0)
}

unsafe fn fd_read(descriptor: u64, buffer: *mut u8, length: usize) -> i64 {
    syscall3(SYS_READ_FD, descriptor, buffer as u64, length as u64)
}

unsafe fn fd_write(descriptor: u64, buffer: *const u8, length: usize) -> i64 {
    syscall3(SYS_WRITE_FD, descriptor, buffer as u64, length as u64)
}

unsafe fn fd_pipe(fds: *mut u64) -> i64 {
    syscall2(SYS_PIPE, fds as u64, 0)
}

unsafe fn fd_dup2(old: u64, new: u64) -> i64 {
    syscall2(SYS_DUP2, old, new)
}

unsafe fn fs_open(path: *const u8, flags: u32) -> i64 {
    syscall2(SYS_FS_OPEN, path as u64, flags as u64)
}
unsafe fn fs_read(descriptor: u64, buffer: *mut u8, length: usize) -> i64 {
    syscall3(SYS_FS_READ, descriptor, buffer as u64, length as u64)
}
unsafe fn fs_write(descriptor: u64, buffer: *const u8, length: usize) -> i64 {
    syscall3(SYS_FS_WRITE, descriptor, buffer as u64, length as u64)
}
unsafe fn fs_readdir(descriptor: u64, entry: *mut ClonkFsDirent) -> i64 {
    syscall2(SYS_FS_READDIR, descriptor, entry as u64)
}
unsafe fn fs_close(descriptor: u64) -> i64 {
    syscall2(SYS_FS_CLOSE, descriptor, 0)
}
unsafe fn fs_mkdir(path: *const u8) -> i64 {
    syscall2(SYS_FS_MKDIR, path as u64, 0)
}
unsafe fn fs_unlink(path: *const u8) -> i64 {
    syscall2(SYS_FS_UNLINK, path as u64, 0)
}
unsafe fn fs_rmdir(path: *const u8) -> i64 {
    syscall2(SYS_FS_RMDIR, path as u64, 0)
}
unsafe fn sys_getcwd(buffer: *mut u8, capacity: usize) -> i64 {
    syscall2(SYS_GETCWD, buffer as u64, capacity as u64)
}
unsafe fn sys_chdir(path: *const u8) -> i64 {
    syscall2(SYS_CHDIR, path as u64, 0)
}
unsafe fn sys_getprocs(entries: *mut ClonkProcessInfo, capacity: usize) -> i64 {
    syscall2(SYS_GETPROCS, entries as u64, capacity as u64)
}
unsafe fn sys_kill(pid: u64, signal: u64) -> i64 {
    syscall2(SYS_KILL, pid, signal)
}
unsafe fn sys_gettime(info: *mut ClonkTimeInfo) -> i64 {
    syscall2(SYS_GETTIME, info as u64, 0)
}
unsafe fn sys_spawn(path: *const u8, argv: *const u64, argc: usize) -> i64 {
    syscall3(SYS_SPAWN, path as u64, argv as u64, argc as u64)
}
unsafe fn sys_wait(pid: u64, status_address: u64) -> i64 {
    syscall2(SYS_WAIT, pid, status_address)
}
unsafe fn sys_yield() -> i64 {
    syscall2(SYS_YIELD, 0, 0)
}
unsafe fn sys_getpid() -> i64 {
    syscall2(SYS_GETPID, 0, 0)
}

// ---- globals ----

static mut SHELL_VAR_NAMES: [[u8; MAX_VAR_NAME]; MAX_SHELL_VARS] = [[0; MAX_VAR_NAME]; MAX_SHELL_VARS];
static mut SHELL_VAR_VALUES: [[u8; MAX_VAR_VALUE]; MAX_SHELL_VARS] = [[0; MAX_VAR_VALUE]; MAX_SHELL_VARS];
static mut SHELL_VAR_COUNT: u8 = 0;

static mut INPUT_BUFFER: [u8; INPUT_BUFFER_SIZE] = [0; INPUT_BUFFER_SIZE];
static mut COMMAND_TOKENS: [*mut u8; MAX_COMMAND_TOKENS] = [ptr::null_mut(); MAX_COMMAND_TOKENS];
static mut COMMAND_PATHS: [[u8; FS_MAX_PATH]; MAX_COMMAND_PATHS] = [[0; FS_MAX_PATH]; MAX_COMMAND_PATHS];
static mut TEXT_BUFFER: [u8; TEXT_BUFFER_SIZE] = [0; TEXT_BUFFER_SIZE];
static mut TEXT_BUFFER2: [u8; TEXT_BUFFER_SIZE] = [0; TEXT_BUFFER_SIZE];
static mut TRANSFER_BUFFER: [u8; FS_MAX_TRANSFER] = [0; FS_MAX_TRANSFER];
static mut LINE_OFFSETS: [usize; MAX_LINE_RECORDS] = [0; MAX_LINE_RECORDS];
static mut LINE_LENGTHS: [usize; MAX_LINE_RECORDS] = [0; MAX_LINE_RECORDS];
static mut HISTORY_LINES: [[u8; INPUT_BUFFER_SIZE]; HISTORY_LIMIT] = [[0; INPUT_BUFFER_SIZE]; HISTORY_LIMIT];
static mut HISTORY_COUNT: usize = 0;
static mut HISTORY_NAV_INDEX: usize = 0;
static mut HISTORY_NAV_ACTIVE: bool = false;
static mut HISTORY_NAV_BUFFER: [u8; INPUT_BUFFER_SIZE] = [0; INPUT_BUFFER_SIZE];
static mut HISTORY_DRAFT_BUFFER: [u8; INPUT_BUFFER_SIZE] = [0; INPUT_BUFFER_SIZE];
static mut PREVIOUS_CWD: [u8; FS_MAX_PATH] = [0; FS_MAX_PATH];
static mut PREVIOUS_CWD_VALID: bool = false;
static mut READ_VALIDATION_BUFFER: u8 = 0;
static mut FILESYSTEM_VALIDATION_BUFFER: [u8; FS_MAX_PATH + 1] = [0; FS_MAX_PATH + 1];
#[repr(align(4096))]
struct AlignedBuf([u8; 2 * 4096]);
static mut FILESYSTEM_BOUNDARY_BUFFER: AlignedBuf = AlignedBuf([0; 2 * 4096]);
static READ_ONLY_ENTRY: ClonkFsDirent = ClonkFsDirent { name: [0; FS_DIRENT_NAME_MAX], type_: 0 };
static mut CONTROL_BUFFER: [u8; CONTROL_BUFFER_SIZE] = [0; CONTROL_BUFFER_SIZE];
static mut CONTROL_SCRATCH: [u8; CONTROL_BUFFER_SIZE] = [0; CONTROL_BUFFER_SIZE];
static mut CONTROL_STATEMENTS: [*mut u8; 2 * MAX_CONTROL_STATEMENTS] = [ptr::null_mut(); 2 * MAX_CONTROL_STATEMENTS];
static mut EXECUTE_LINE_BUFFERS: [[u8; CONTROL_BUFFER_SIZE]; MAX_EXECUTE_NESTING] = [[0; CONTROL_BUFFER_SIZE]; MAX_EXECUTE_NESTING];
static mut EXECUTE_LINE_DEPTH: usize = 0;
static mut COMMAND_STATUS: i32 = 0;
static mut REDIRECT_INPUT_PATH: [u8; FS_MAX_PATH] = [0; FS_MAX_PATH];
static mut REDIRECT_OUTPUT_PATH: [u8; FS_MAX_PATH] = [0; FS_MAX_PATH];

// ---- basic text helpers ----

unsafe fn text_length(text: *const u8) -> usize {
    let mut length = 0;
    while *text.add(length) != 0 {
        length += 1;
    }
    length
}

unsafe fn strings_equal(left: *const u8, left_length: usize, right: *const u8) -> bool {
    let mut i = 0;
    while i < left_length && *right.add(i) != 0 && *left.add(i) == *right.add(i) {
        i += 1;
    }
    i == left_length && *right.add(i) == 0
}

unsafe fn shell_strings_equal(left: *const u8, right: *const u8) -> bool {
    let mut i = 0;
    while *left.add(i) != 0 && *right.add(i) != 0 && *left.add(i) == *right.add(i) {
        i += 1;
    }
    *left.add(i) == 0 && *right.add(i) == 0
}

unsafe fn texts_equal(mut left: *const u8, mut right: *const u8) -> bool {
    if left.is_null() || right.is_null() {
        return false;
    }
    while *left != 0 && *right != 0 {
        if *left != *right {
            return false;
        }
        left = left.add(1);
        right = right.add(1);
    }
    *left == 0 && *right == 0
}

fn cstr(s: &[u8]) -> *const u8 {
    // NUL-terminated byte strings already include the trailing 0.
    s.as_ptr()
}

// ---- shell variables ----

fn shell_var_name_valid(name: *const u8) -> bool {
    unsafe {
        if name.is_null() || *name == 0 {
            return false;
        }
        let is_start = |c: u8| (c >= b'a' && c <= b'z') || (c >= b'A' && c <= b'Z') || c == b'_';
        let is_char = |c: u8| is_start(c) || (c >= b'0' && c <= b'9');
        if !is_start(*name) {
            return false;
        }
        let mut i = 1;
        while *name.add(i) != 0 {
            if !is_char(*name.add(i)) {
                return false;
            }
            i += 1;
        }
        true
    }
}

unsafe fn shell_var_set(name: *const u8, value: *const u8) -> bool {
    if !shell_var_name_valid(name) || value.is_null() {
        return false;
    }
    let count = SHELL_VAR_COUNT as usize;
    for i in 0..count {
        if !shell_strings_equal(SHELL_VAR_NAMES[i].as_ptr(), name) {
            continue;
        }
        let mut j = 0;
        while *value.add(j) != 0 && j + 1 < MAX_VAR_VALUE {
            SHELL_VAR_VALUES[i][j] = *value.add(j);
            j += 1;
        }
        SHELL_VAR_VALUES[i][j] = 0;
        return true;
    }
    if count >= MAX_SHELL_VARS {
        return false;
    }
    let mut j = 0;
    while *name.add(j) != 0 && j + 1 < MAX_VAR_NAME {
        SHELL_VAR_NAMES[count][j] = *name.add(j);
        j += 1;
    }
    SHELL_VAR_NAMES[count][j] = 0;
    j = 0;
    while *value.add(j) != 0 && j + 1 < MAX_VAR_VALUE {
        SHELL_VAR_VALUES[count][j] = *value.add(j);
        j += 1;
    }
    SHELL_VAR_VALUES[count][j] = 0;
    SHELL_VAR_COUNT += 1;
    true
}

unsafe fn shell_var_unset(name: *const u8) -> bool {
    let count = SHELL_VAR_COUNT as usize;
    for i in 0..count {
        if !shell_strings_equal(SHELL_VAR_NAMES[i].as_ptr(), name) {
            continue;
        }
        let mut j = i;
        while j + 1 < count {
            let mut k = 0;
            while SHELL_VAR_NAMES[j + 1][k] != 0 && k + 1 < MAX_VAR_NAME {
                SHELL_VAR_NAMES[j][k] = SHELL_VAR_NAMES[j + 1][k];
                k += 1;
            }
            SHELL_VAR_NAMES[j][k] = 0;
            k = 0;
            while SHELL_VAR_VALUES[j + 1][k] != 0 && k + 1 < MAX_VAR_VALUE {
                SHELL_VAR_VALUES[j][k] = SHELL_VAR_VALUES[j + 1][k];
                k += 1;
            }
            SHELL_VAR_VALUES[j][k] = 0;
            j += 1;
        }
        SHELL_VAR_COUNT -= 1;
        SHELL_VAR_NAMES[SHELL_VAR_COUNT as usize][0] = 0;
        SHELL_VAR_VALUES[SHELL_VAR_COUNT as usize][0] = 0;
        return true;
    }
    false
}

unsafe fn shvar_substitute(text: *const u8, output: *mut u8, capacity: usize) -> usize {
    if output.is_null() || capacity == 0 {
        return 0;
    }
    if text.is_null() {
        *output = 0;
        return 0;
    }
    let is_char = |c: u8| (c >= b'a' && c <= b'z') || (c >= b'A' && c <= b'Z') || (c >= b'0' && c <= b'9') || c == b'_';
    let mut i = 0;
    let mut j = 0;
    while *text.add(i) != 0 && j + 1 < capacity {
        if *text.add(i) != b'$' {
            *output.add(j) = *text.add(i);
            j += 1;
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        if *text.add(end) != 0 && is_char(*text.add(end)) {
            end += 1;
            while *text.add(end) != 0 && is_char(*text.add(end)) {
                end += 1;
            }
        }
        if end == start {
            *output.add(j) = b'$';
            j += 1;
            i += 1;
            continue;
        }
        let mut var_name = [0u8; MAX_VAR_NAME];
        let mut name_length = end - start;
        if name_length >= MAX_VAR_NAME {
            name_length = MAX_VAR_NAME - 1;
        }
        let mut m = 0;
        while m < name_length {
            var_name[m] = *text.add(start + m);
            m += 1;
        }
        var_name[name_length] = 0;
        let mut value: *const u8 = ptr::null();
        for k in 0..SHELL_VAR_COUNT as usize {
            if shell_strings_equal(SHELL_VAR_NAMES[k].as_ptr(), var_name.as_ptr()) {
                value = SHELL_VAR_VALUES[k].as_ptr();
                break;
            }
        }
        if !value.is_null() {
            let mut m = 0;
            while *value.add(m) != 0 && j + 1 < capacity {
                *output.add(j) = *value.add(m);
                j += 1;
                m += 1;
            }
        }
        i = end;
    }
    *output.add(j) = 0;
    j
}

unsafe fn word_at_start(mut text: *const u8, word: *const u8, rest: *mut *const u8) -> bool {
    while *text == b' ' || *text == b'\t' {
        text = text.add(1);
    }
    let length = text_length(word);
    for i in 0..length {
        if *text.add(i) != *word.add(i) {
            return false;
        }
    }
    let term = *text.add(length);
    if term != 0 && term != b' ' && term != b'\t' && term != b'\n' && term != b';' {
        return false;
    }
    if !rest.is_null() {
        let mut cursor = text.add(length);
        while *cursor == b' ' || *cursor == b'\t' {
            cursor = cursor.add(1);
        }
        *rest = cursor;
    }
    true
}

// ---- output ----

unsafe fn write_text(text: *const u8) -> bool {
    let length = text_length(text);
    let mut written = 0;
    while written < length {
        let mut amount = length - written;
        if amount > 256 {
            amount = 256;
        }
        if fd_write(FD_STDOUT, text.add(written), amount) != amount as i64 {
            return false;
        }
        written += amount;
    }
    true
}

unsafe fn write_bytes(buffer: *const u8, length: usize) -> bool {
    let mut written = 0;
    while written < length {
        let mut amount = length - written;
        if amount > 256 {
            amount = 256;
        }
        if fd_write(FD_STDOUT, buffer.add(written), amount) != amount as i64 {
            return false;
        }
        written += amount;
    }
    true
}

unsafe fn write_character(character: u8) -> bool {
    fd_write(FD_STDOUT, &character, 1) == 1
}

unsafe fn write_signed_number(number: i64) {
    let mut digits = [0u8; 20];
    let mut count = 0;
    let value: u64;
    if number < 0 {
        write_character(b'-');
        value = (-(number + 1)) as u64 + 1;
    } else {
        value = number as u64;
    }
    let mut v = value;
    loop {
        digits[count] = b'0' + (v % 10) as u8;
        count += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        write_character(digits[count]);
    }
}

unsafe fn write_unsigned_number(mut number: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (number % 10) as u8;
        count += 1;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        write_character(digits[count]);
    }
}

// ---- validation self-tests ----

unsafe fn syscall_validation_self_test() -> i32 {
    let user_limit: u64 = 0x0000_8000_0000_0000;
    let stack_top: u64 = 0x0000_7FFF_FFFF_E000;
    let readable = b"valid\0";
    if syscall2(SYS_WRITE, 0xFFFF_FFFF_8000_0000, 1) != -1
        || syscall2(SYS_WRITE, 0x0000_0000_0050_0000, 1) != -1
        || syscall2(SYS_WRITE, user_limit - 1, 2) != -1
        || syscall2(SYS_WRITE, user_limit - 1, u64::MAX) != -1
        || syscall2(SYS_WRITE, stack_top - 1, 2) != -1
        || syscall2(SYS_WRITE, readable.as_ptr() as u64, 257) != -1
        || syscall2(SYS_WRITE, 0x0000_0000_0050_0000, 0) != 0
        || syscall2(SYS_READ, 0x0000_0000_0050_0000, 1) != -1
        || syscall2(SYS_READ, readable.as_ptr() as u64, 1) != -1
        || syscall2(SYS_READ, ptr::addr_of_mut!(READ_VALIDATION_BUFFER) as u64, 0) != -1
        || syscall2(SYS_CLEAR, 1, 0) != -1
        || syscall2(0xFFFF_FFFF, 0, 0) != -1
    {
        return -1;
    }
    0
}

unsafe fn filesystem_syscall_self_test() -> i32 {
    let test_path = b"/USRCHK.TMP\0";
    let missing_path = b"/NOFILEZZ.TXT\0";
    let traversal_path = b"/../USRCHK.TMP\0";
    let test_directory = b"/USRCHK.DIR\0";
    let test_child = b"/USRCHK.DIR/CHILD.TMP\0";
    let read_only_buffer = b"ro\0";
    let mut descriptors = [0i64; FS_HANDLE_LIMIT];
    let mut descriptor: i64 = 0;
    let mut directory: i64 = 0;
    let mut result: i32 = -1;

    let fb = FILESYSTEM_BOUNDARY_BUFFER.0.as_mut_ptr();
    FILESYSTEM_VALIDATION_BUFFER[0] = b'/';
    for i in 1..FS_MAX_PATH {
        FILESYSTEM_VALIDATION_BUFFER[i] = b'A';
    }
    FILESYSTEM_VALIDATION_BUFFER[FS_MAX_PATH] = 0;

    if fs_open(0xFFFF_FFFF_8000_0000 as *const u8, FS_OPEN_READ) != FS_ERR_PATH
        || fs_open(0x0050_0000 as *const u8, FS_OPEN_READ) != FS_ERR_PATH
        || fs_open(FILESYSTEM_VALIDATION_BUFFER.as_ptr(), FS_OPEN_READ) != FS_ERR_PATH
        || fs_open(traversal_path.as_ptr(), FS_OPEN_READ) != FS_ERR_PATH
        || fs_open(b"RELATIVE.TXT\0".as_ptr(), FS_OPEN_READ) != FS_ERR_NOT_FOUND
        || fs_open(test_path.as_ptr(), 0) != FS_ERR_INVALID
        || fs_open(missing_path.as_ptr(), FS_OPEN_READ) != FS_ERR_NOT_FOUND
        || fs_read(0, fb, 1) != FS_ERR_BAD_HANDLE
        || fs_write(0, fb, 1) != FS_ERR_BAD_HANDLE
        || fs_readdir(0, fb as *mut ClonkFsDirent) != FS_ERR_BAD_HANDLE
        || fs_close(0) != FS_ERR_BAD_HANDLE
        || fs_mkdir(0xFFFF_FFFF_8000_0000 as *const u8) != FS_ERR_PATH
        || fs_unlink(missing_path.as_ptr()) != FS_ERR_NOT_FOUND
    {
        return -1;
    }

    descriptor = fs_open(test_path.as_ptr(), FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNCATE);
    if descriptor <= 0 {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    *fb.add(4095) = b'A';
    *fb.add(4096) = b'B';
    if fs_write(descriptor as u64, 0xFFFF_FFFF_8000_0000 as *const u8, 1) != FS_ERR_INVALID
        || fs_write(descriptor as u64, fb.add(4095), FS_MAX_TRANSFER + 1) != FS_ERR_LIMIT
        || fs_write(descriptor as u64, fb.add(4095), 2) != 2
        || fs_close(descriptor as u64) != 0
    {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    descriptor = 0;

    descriptor = fs_open(test_path.as_ptr(), FS_OPEN_READ);
    if descriptor <= 0 {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    if fs_read(descriptor as u64, 0xFFFF_FFFF_8000_0000 as *mut u8, 1) != FS_ERR_INVALID
        || fs_read(descriptor as u64, read_only_buffer.as_ptr() as *mut u8, 1) != FS_ERR_INVALID
        || fs_read(descriptor as u64, fb, FS_MAX_TRANSFER + 1) != FS_ERR_LIMIT
        || fs_readdir(descriptor as u64, fb as *mut ClonkFsDirent) != FS_ERR_NOT_DIRECTORY
        || fs_read(descriptor as u64, fb.add(4095), 2) != 2
        || *fb.add(4095) != b'A'
        || *fb.add(4096) != b'B'
        || fs_read(descriptor as u64, fb, 2) != 0
        || fs_close(descriptor as u64) != 0
    {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    if fs_close(descriptor as u64) != FS_ERR_BAD_HANDLE {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    descriptor = 0;

    directory = fs_open(b"///\0".as_ptr(), FS_OPEN_READ);
    let ro_entry = &READ_ONLY_ENTRY as *const ClonkFsDirent as *mut ClonkFsDirent;
    if directory <= 0
        || fs_readdir(directory as u64, ro_entry) != FS_ERR_INVALID
        || fs_readdir(directory as u64, fb.add(4096 - core::mem::size_of::<ClonkFsDirent>() / 2) as *mut ClonkFsDirent) != 1
        || fs_close(directory as u64) != 0
    {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    directory = 0;

    for i in 0..(FS_HANDLE_LIMIT - FD_RESERVED as usize) {
        descriptors[i] = fs_open(test_path.as_ptr(), FS_OPEN_READ);
        if descriptors[i] <= 0 {
            return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
        }
    }
    if fs_open(test_path.as_ptr(), FS_OPEN_READ) != FS_ERR_LIMIT {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    for i in 0..(FS_HANDLE_LIMIT - FD_RESERVED as usize) {
        if fs_close(descriptors[i] as u64) != 0 {
            return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
        }
        descriptors[i] = 0;
    }

    if fs_unlink(test_path.as_ptr()) != 0 || fs_open(test_path.as_ptr(), FS_OPEN_READ) != FS_ERR_NOT_FOUND {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    if fs_mkdir(test_directory.as_ptr()) != 0 {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    descriptor = fs_open(test_child.as_ptr(), FS_OPEN_WRITE | FS_OPEN_CREATE);
    if descriptor <= 0 || fs_close(descriptor as u64) != 0 {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    descriptor = 0;
    if fs_rmdir(test_directory.as_ptr()) != FS_ERR_NOT_EMPTY
        || fs_unlink(test_child.as_ptr()) != 0
        || fs_rmdir(test_directory.as_ptr()) != 0
    {
        return cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory);
    }
    result = 0;
    cleanup_fs_test(descriptor, directory, &descriptors, result, test_path, test_child, test_directory)
}

unsafe fn cleanup_fs_test(
    descriptor: i64,
    directory: i64,
    descriptors: &[i64; FS_HANDLE_LIMIT],
    result: i32,
    test_path: &[u8],
    test_child: &[u8],
    test_directory: &[u8],
) -> i32 {
    if descriptor > 0 {
        fs_close(descriptor as u64);
    }
    if directory > 0 {
        fs_close(directory as u64);
    }
    for &d in descriptors.iter() {
        if d > 0 {
            fs_close(d as u64);
        }
    }
    if result != 0 {
        fs_unlink(test_path.as_ptr());
        fs_unlink(test_child.as_ptr());
        fs_rmdir(test_directory.as_ptr());
    }
    result
}

// ---- help ----

unsafe fn print_help() {
    let help = b"Commands:\n\
  help             Show this help\n\
  panic            Trigger a kernel panic (for testing)\n\
  echo [-n] TEXT   Print TEXT\n\
  printf FORMAT [ARG...]  Print formatted text\n\
  clear            Clear the console\n\
  version          Show the Clonk version\n\
  uname [-s|-n|-r|-m|-a]  Show system information\n\
  pwd              Print the current directory\n\
  cd [PATH|-]      Change the current directory\n\
  ls [PATH]        List a directory\n\
  cat FILE...      Print files\n\
  touch PATH       Create an empty file\n\
  write PATH TEXT  Replace a file with TEXT\n\
  cp SOURCE DEST   Copy a file\n\
  mv SOURCE DEST   Move a file\n\
  mkdir PATH       Create a directory\n\
  mkdir -p PATH    Create a directory and missing parents\n\
  rm PATH          Remove a file\n\
  rm -r PATH       Remove a file or directory tree\n\
  unlink FILE      Remove a single file\n\
  rmdir PATH       Remove an empty directory\n\
  seq [START [INCREMENT]] END  Print a sequence\n\
  factor NUMBER... / expr A OP B  Factor numbers or evaluate integers\n\
  wc [-lwc] FILE...  Count lines, words and bytes\n\
  head [-n N] FILE / tail [-n N] FILE  Print file ends\n\
  grep [-ivncl] PATTERN FILE...  Print matching lines\n\
  sort [-nruf] [FILE] / uniq [-cdui] [FILE]\n\
  rev FILE / nl FILE / strings FILE / tr SET1 SET2 FILE\n\
  cut [-s] [-d DELIM] -f LIST [FILE]  Select fields\n\
  diff FILE1 FILE2 / basename PATH / dirname PATH\n\
  realpath PATH...  Print normalized absolute paths\n\
  history          Show recent commands\n\
  ps               List processes\n\
  kill PID [SIGNAL]  Send a terminate signal (default 15)\n\
  wait PID         Wait for a process to exit\n\
  date             Print the current UTC time\n\
  uptime           Show time since boot\n\
  pid              Show the current process ID\n\
  sleep SECONDS    Wait for SECONDS ticks-based seconds\n\
  tee [-a] FILE...  Write standard input to files and output\n\
  hexdump [FILE]   Show bytes and ASCII (reads stdin if no FILE)\n\
  od [-c] [FILE]   Dump bytes in octal or as characters\n\
  comm FILE1 FILE2 / join FILE1 FILE2  Compare or join sorted files\n\
  fold [-w WIDTH] [FILE] / expand [-t TABSTOP] [FILE]\n\
  tac [FILE] / paste FILE1 FILE2 / unexpand [-t TABSTOP] [FILE]\n\
  true / false     Return success or failure status\n\
  test EXPR / [ EXPR ]  Evaluate a conditional expression\n\
  if COND; then CMD; elif COND; then CMD; else CMD; fi\n\
  while COND; do BODY; done\n\
  for VAR in LIST; do BODY; done\n\
  set VAR VALUE      Set a shell variable\n\
  unset VAR          Unset a shell variable\n\
  export VAR         Mark a variable for export to child processes\n\
                   Conditional block; supports elif and nested if\n\
                   Multi-line form uses the > continuation prompt\n\
  exec PATH [ARG...]\n\
                   Load and run a filesystem ELF program\n\
  spawn PATH [ARG...]  Start an ELF program without waiting\n\
  run              Run the bundled process scheduler tests\n\
  exit             Return to the kernel shell\n\
F1/F4 switch virtual consoles (tty1..tty4).\n\
Paths may be relative to the current directory.\n\
Pipelines (|) and <, >, >> redirection are supported.\n\
Control operators ;, && and || chain commands by exit status.\n\0";
    write_text(help.as_ptr());
}

// ---- tokenizing ----

unsafe fn next_token(cursor: *mut *mut u8) -> *mut u8 {
    let mut r: *mut u8 = *cursor;
    while *r == b' ' || *r == b'\t' {
        r = r.add(1);
    }
    if *r == 0 {
        *cursor = r;
        return ptr::null_mut();
    }
    let token: *mut u8 = r;
    let mut w: *mut u8 = r;
    while *r != 0 {
        let ch = *r;
        if ch == b'\'' || ch == b'"' {
            let quote = ch;
            r = r.add(1);
            while *r != 0 && *r != quote {
                *w = *r;
                w = w.add(1);
                r = r.add(1);
            }
            if *r == quote {
                r = r.add(1);
            }
            continue;
        }
        if ch == b' ' || ch == b'\t' {
            break;
        }
        *w = ch;
        w = w.add(1);
        r = r.add(1);
    }
    if *r != 0 {
        r = r.add(1);
        while *r == b' ' || *r == b'\t' {
            r = r.add(1);
        }
    }
    *w = 0;
    *cursor = r;
    token
}

unsafe fn collect_tokens(mut cursor: *mut u8, tokens: *mut *mut u8, capacity: usize, count: *mut usize) -> bool {
    let mut total = 0;
    loop {
        let token = next_token(&mut cursor);
        if token.is_null() {
            break;
        }
        if total == capacity {
            return false;
        }
        *tokens.add(total) = token;
        total += 1;
    }
    *count = total;
    true
}

unsafe fn append_stage_token(clean: *mut u8, capacity: usize, length: *mut usize, token: *const u8) -> bool {
    let token_length = text_length(token);
    let needed = token_length + if *length == 0 { 1 } else { 2 };
    if needed >= capacity - *length {
        return false;
    }
    if *length != 0 {
        *clean.add(*length) = b' ';
        *length += 1;
    }
    for i in 0..token_length {
        *clean.add(*length) = *token.add(i);
        *length += 1;
    }
    *clean.add(*length) = 0;
    true
}

unsafe fn copy_redirect_path(token: *const u8, destination: *mut u8) -> bool {
    let length = text_length(token);
    if length == 0 || length >= FS_MAX_PATH {
        return false;
    }
    for i in 0..=length {
        *destination.add(i) = *token.add(i);
    }
    true
}

unsafe fn parse_stage_redirections(stage: *mut u8, input_path: *mut *const u8, output_path: *mut *const u8, append: *mut bool) -> bool {
    let mut clean = [0u8; INPUT_BUFFER_SIZE];
    let mut clean_length = 0;
    let mut cursor = stage;
    let mut have_input = false;
    let mut have_output = false;
    clean[0] = 0;
    *input_path = ptr::null();
    *output_path = ptr::null();
    *append = false;

    loop {
        while *cursor == b' ' || *cursor == b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor == 0 {
            break;
        }
        let mut token = cursor;
        while *cursor != 0 && *cursor != b' ' && *cursor != b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor != 0 {
            *cursor = 0;
            cursor = cursor.add(1);
        }
        if *token != b'<' && *token != b'>' {
            if !append_stage_token(clean.as_mut_ptr(), clean.len(), &mut clean_length, token) {
                return false;
            }
            continue;
        }
        let operator = *token;
        token = token.add(1);
        let mut append_mode = false;
        if operator == b'>' && *token == b'>' {
            append_mode = true;
            token = token.add(1);
        }
        let mut path = token;
        if *path == 0 {
            while *cursor == b' ' || *cursor == b'\t' {
                cursor = cursor.add(1);
            }
            if *cursor == 0 {
                return false;
            }
            path = cursor;
            while *cursor != 0 && *cursor != b' ' && *cursor != b'\t' {
                cursor = cursor.add(1);
            }
            if *cursor != 0 {
                *cursor = 0;
                cursor = cursor.add(1);
            }
        }
        if operator == b'<' {
            if have_input || !copy_redirect_path(path, REDIRECT_INPUT_PATH.as_mut_ptr()) {
                return false;
            }
            have_input = true;
        } else {
            if have_output || !copy_redirect_path(path, REDIRECT_OUTPUT_PATH.as_mut_ptr()) {
                return false;
            }
            have_output = true;
            *append = append_mode;
        }
    }

    for i in 0..=clean_length {
        *stage.add(i) = clean[i];
    }
    if have_input {
        *input_path = REDIRECT_INPUT_PATH.as_ptr();
    }
    if have_output {
        *output_path = REDIRECT_OUTPUT_PATH.as_ptr();
    }
    true
}

unsafe fn resolve_shell_path(input: *const u8, output: *mut u8, capacity: usize) -> bool {
    if input.is_null() || output.is_null() || capacity == 0 {
        return false;
    }
    let mut expanded = [0u8; FS_MAX_PATH];
    shvar_substitute(input, expanded.as_mut_ptr(), expanded.len());
    let input = expanded.as_ptr();

    let mut joined = [0u8; FS_MAX_PATH];
    let length = text_length(input);
    if length == 0 || length >= joined.len() {
        return false;
    }
    if *input == b'/' {
        for i in 0..=length {
            joined[i] = *input.add(i);
        }
    } else {
        let mut cwd = [0u8; FS_MAX_PATH];
        if sys_getcwd(cwd.as_mut_ptr(), cwd.len()) != 0 {
            return false;
        }
        let cwd_length = text_length(cwd.as_ptr());
        if cwd_length + 1 + length >= joined.len() {
            return false;
        }
        let mut at = 0;
        for i in 0..cwd_length {
            joined[at] = cwd[i];
            at += 1;
        }
        joined[at] = b'/';
        at += 1;
        for i in 0..length {
            joined[at] = *input.add(i);
            at += 1;
        }
        joined[at] = 0;
    }

    let mut starts = [0usize; FS_MAX_PATH / 2];
    let mut depth = 0;
    let mut pos = 1;
    *output = b'/';

    let mut i = 1;
    while joined[i] != 0 {
        while joined[i] == b'/' {
            i += 1;
        }
        if joined[i] == 0 {
            break;
        }
        let start = i;
        while joined[i] != 0 && joined[i] != b'/' {
            i += 1;
        }
        let component = i - start;
        if component == 1 && joined[start] == b'.' {
            continue;
        }
        if component == 2 && joined[start] == b'.' && joined[start + 1] == b'.' {
            if depth > 0 {
                depth -= 1;
                pos = starts[depth];
                while pos > 1 && *output.add(pos - 1) == b'/' {
                    pos -= 1;
                }
            }
            continue;
        }
        if depth >= FS_MAX_PATH / 2 {
            return false;
        }
        if pos + (if pos > 1 { 1 } else { 0 }) + component + 1 > capacity {
            return false;
        }
        if pos > 1 {
            *output.add(pos) = b'/';
            pos += 1;
        }
        starts[depth] = pos;
        depth += 1;
        for j in 0..component {
            *output.add(pos) = joined[start + j];
            pos += 1;
        }
    }
    *output.add(pos) = 0;
    true
}

unsafe fn apply_input_redirection(path: *const u8) -> bool {
    let mut resolved = [0u8; FS_MAX_PATH];
    if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
        write_text(b"redirection: invalid input path\n\0".as_ptr());
        return false;
    }
    let descriptor = fs_open(resolved.as_ptr(), FS_OPEN_READ);
    if descriptor <= 0 {
        print_filesystem_error(b"redirection\0".as_ptr(), descriptor);
        return false;
    }
    if fd_dup2(descriptor as u64, FD_STDIN) != FD_STDIN as i64 {
        fs_close(descriptor as u64);
        write_text(b"redirection: could not attach input\n\0".as_ptr());
        return false;
    }
    fs_close(descriptor as u64);
    true
}

unsafe fn apply_output_redirection(path: *const u8, append: bool) -> bool {
    let mut resolved = [0u8; FS_MAX_PATH];
    if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
        write_text(b"redirection: invalid output path\n\0".as_ptr());
        return false;
    }
    let flags = FS_OPEN_WRITE | FS_OPEN_CREATE | if append { FS_OPEN_APPEND } else { FS_OPEN_TRUNCATE };
    let descriptor = fs_open(resolved.as_ptr(), flags);
    if descriptor <= 0 {
        print_filesystem_error(b"redirection\0".as_ptr(), descriptor);
        return false;
    }
    if fd_dup2(descriptor as u64, FD_STDOUT) != FD_STDOUT as i64 {
        fs_close(descriptor as u64);
        write_text(b"redirection: could not attach output\n\0".as_ptr());
        return false;
    }
    fs_close(descriptor as u64);
    true
}

unsafe fn save_standard_descriptors(saved_input: *mut u64, saved_output: *mut u64) -> bool {
    let mut input = 0u64;
    let mut output = 0u64;
    let mut fd = FD_MAX;
    while fd > FD_RESERVED {
        if fd_dup2(FD_STDIN, fd) == fd as i64 {
            input = fd;
            break;
        }
        fd -= 1;
    }
    fd = FD_MAX;
    while fd > FD_RESERVED {
        if fd == input {
            fd -= 1;
            continue;
        }
        if fd_dup2(FD_STDOUT, fd) == fd as i64 {
            output = fd;
            break;
        }
        fd -= 1;
    }
    if input == 0 || output == 0 {
        if input != 0 {
            fs_close(input);
        }
        if output != 0 {
            fs_close(output);
        }
        return false;
    }
    *saved_input = input;
    *saved_output = output;
    true
}

unsafe fn restore_standard_descriptors(saved_input: u64, saved_output: u64) {
    fd_dup2(saved_input, FD_STDIN);
    fd_dup2(saved_output, FD_STDOUT);
    fs_close(saved_input);
    fs_close(saved_output);
}

unsafe fn resolve_command_paths(tokens: *mut *mut u8, count: usize) -> bool {
    if count > MAX_COMMAND_PATHS {
        return false;
    }
    for i in 0..count {
        let tok = *tokens.add(i);
        if !resolve_shell_path(tok, COMMAND_PATHS[i].as_mut_ptr(), FS_MAX_PATH) {
            return false;
        }
        *tokens.add(i) = COMMAND_PATHS[i].as_mut_ptr();
    }
    true
}

unsafe fn filesystem_error_text(error: i64) -> *const u8 {
    match error {
        FS_ERR_INVALID => b"invalid arguments or buffer\0".as_ptr(),
        FS_ERR_PATH => b"invalid path\0".as_ptr(),
        FS_ERR_NOT_FOUND => b"path not found\0".as_ptr(),
        FS_ERR_NOT_DIRECTORY => b"not a directory\0".as_ptr(),
        FS_ERR_IS_DIRECTORY => b"is a directory\0".as_ptr(),
        FS_ERR_EXISTS => b"already exists\0".as_ptr(),
        FS_ERR_READ_ONLY => b"read-only filesystem\0".as_ptr(),
        FS_ERR_NO_MEMORY => b"out of memory\0".as_ptr(),
        FS_ERR_NO_SPACE => b"filesystem is full\0".as_ptr(),
        FS_ERR_BAD_HANDLE => b"invalid descriptor\0".as_ptr(),
        FS_ERR_LIMIT => b"resource or transfer limit reached\0".as_ptr(),
        FS_ERR_IO => b"filesystem I/O error\0".as_ptr(),
        FS_ERR_NOT_EMPTY => b"directory is not empty\0".as_ptr(),
        _ => b"filesystem operation failed\0".as_ptr(),
    }
}

unsafe fn print_filesystem_error(command: *const u8, error: i64) {
    COMMAND_STATUS = 1;
    write_text(command);
    write_text(b": \0".as_ptr());
    write_text(filesystem_error_text(error));
    write_text(b"\n\0".as_ptr());
}

unsafe fn parse_unsigned_number(text: *const u8, out: *mut u64) -> bool {
    if text.is_null() || out.is_null() || *text == 0 {
        return false;
    }
    let mut value: u64 = 0;
    let mut cursor = text;
    while *cursor != 0 {
        if *cursor < b'0' || *cursor > b'9' {
            return false;
        }
        let digit = (*cursor - b'0') as u64;
        if value > (u64::MAX - digit) / 10 {
            return false;
        }
        value = value * 10 + digit;
        cursor = cursor.add(1);
    }
    *out = value;
    true
}

unsafe fn parse_signed_number(mut text: *const u8, out: *mut i64) -> bool {
    if text.is_null() || out.is_null() || *text == 0 {
        return false;
    }
    let mut negative = false;
    if *text == b'-' || *text == b'+' {
        negative = *text == b'-';
        text = text.add(1);
    }
    let mut value: u64 = 0;
    if !parse_unsigned_number(text, &mut value) {
        return false;
    }
    let limit = if negative { i64::MAX as u64 + 1 } else { i64::MAX as u64 };
    if value > limit {
        return false;
    }
    if negative {
        if value == i64::MAX as u64 + 1 {
            *out = i64::MIN;
        } else {
            *out = -(value as i64);
        }
    } else {
        *out = value as i64;
    }
    true
}

unsafe fn load_file(path: *const u8, buffer: *mut u8, capacity: usize, length: *mut usize) -> i64 {
    if path.is_null() || buffer.is_null() || length.is_null() || capacity == 0 {
        return FS_ERR_INVALID;
    }
    if !resolve_shell_path(path, COMMAND_PATHS[0].as_mut_ptr(), FS_MAX_PATH) {
        return FS_ERR_PATH;
    }
    let path = COMMAND_PATHS[0].as_ptr();
    let descriptor = fs_open(path, FS_OPEN_READ);
    if descriptor <= 0 {
        return descriptor;
    }
    let mut total = 0;
    loop {
        let remaining = capacity - total;
        if remaining == 0 {
            fs_close(descriptor as u64);
            return FS_ERR_LIMIT;
        }
        let request = if remaining < FS_MAX_TRANSFER { remaining } else { FS_MAX_TRANSFER };
        let rc = fs_read(descriptor as u64, buffer.add(total), request);
        if rc == 0 {
            break;
        }
        if rc < 0 || rc as u64 > request as u64 {
            fs_close(descriptor as u64);
            return if rc < 0 { rc } else { FS_ERR_OPERATION };
        }
        total += rc as usize;
    }
    if fs_close(descriptor as u64) != 0 {
        return FS_ERR_BAD_HANDLE;
    }
    *length = total;
    0
}

unsafe fn load_stream(path: *const u8, buffer: *mut u8, capacity: usize, length: *mut usize) -> i64 {
    if !path.is_null() {
        return load_file(path, buffer, capacity, length);
    }
    if buffer.is_null() || length.is_null() || capacity == 0 {
        return FS_ERR_INVALID;
    }
    let mut total = 0;
    loop {
        let remaining = capacity - total;
        if remaining == 0 {
            return FS_ERR_LIMIT;
        }
        let request = if remaining < FS_MAX_TRANSFER { remaining } else { FS_MAX_TRANSFER };
        let rc = fd_read(FD_STDIN, buffer.add(total), request);
        if rc == 0 {
            break;
        }
        if rc < 0 || rc as u64 > request as u64 {
            return if rc < 0 { rc } else { FS_ERR_OPERATION };
        }
        total += rc as usize;
    }
    *length = total;
    0
}

unsafe fn path_is_directory(path: *const u8) -> bool {
    if path.is_null() {
        return false;
    }
    let descriptor = fs_open(path, FS_OPEN_READ);
    if descriptor <= 0 {
        return false;
    }
    let mut entry: ClonkFsDirent = core::mem::zeroed();
    let rc = fs_readdir(descriptor as u64, &mut entry);
    fs_close(descriptor as u64);
    rc >= 0
}

unsafe fn copy_file(source: *const u8, destination: *const u8) -> i64 {
    if source.is_null() || destination.is_null() || texts_equal(source, destination) {
        return FS_ERR_INVALID;
    }
    let input = fs_open(source, FS_OPEN_READ);
    if input <= 0 {
        return input;
    }
    let output = fs_open(destination, FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNCATE);
    if output <= 0 {
        fs_close(input as u64);
        return output;
    }
    let mut result: i64 = 0;
    loop {
        let read_count = fs_read(input as u64, TRANSFER_BUFFER.as_mut_ptr(), TRANSFER_BUFFER.len());
        if read_count == 0 {
            break;
        }
        if read_count < 0 || read_count as u64 > TRANSFER_BUFFER.len() as u64 {
            result = if read_count < 0 { read_count } else { FS_ERR_OPERATION };
            break;
        }
        let written = fs_write(output as u64, TRANSFER_BUFFER.as_ptr(), read_count as usize);
        if written != read_count {
            result = if written < 0 { written } else { FS_ERR_OPERATION };
            break;
        }
    }
    if fs_close(input as u64) != 0 || fs_close(output as u64) != 0 {
        result = FS_ERR_BAD_HANDLE;
    }
    result
}

unsafe fn make_directory_if_missing(path: *const u8) -> bool {
    let rc = fs_mkdir(path);
    if rc == 0 {
        return true;
    }
    if rc != FS_ERR_EXISTS {
        return false;
    }
    path_is_directory(path)
}

unsafe fn make_directories_recursive(path: *const u8) -> bool {
    if path.is_null() || *path != b'/' {
        return false;
    }
    let mut prefix = [0u8; FS_MAX_PATH];
    prefix[0] = b'/';
    prefix[1] = 0;
    let mut at = 1;
    let mut i = 1;
    while *path.add(i) != 0 {
        while *path.add(i) == b'/' {
            i += 1;
        }
        if *path.add(i) == 0 {
            break;
        }
        let start = i;
        while *path.add(i) != 0 && *path.add(i) != b'/' {
            i += 1;
        }
        let component = i - start;
        if at + 1 + component + 1 > prefix.len() {
            return false;
        }
        if at > 1 {
            prefix[at] = b'/';
            at += 1;
        }
        for j in 0..component {
            prefix[at] = *path.add(start + j);
            at += 1;
        }
        prefix[at] = 0;
        if !make_directory_if_missing(prefix.as_ptr()) {
            return false;
        }
    }
    true
}

unsafe fn remove_tree(path: *const u8) -> i64 {
    if path.is_null() || strings_equal(path, text_length(path), b"/\0".as_ptr()) {
        return FS_ERR_INVALID;
    }
    if !path_is_directory(path) {
        return fs_unlink(path);
    }
    loop {
        let fd = fs_open(path, FS_OPEN_READ);
        if fd <= 0 {
            return fd;
        }
        let mut entry: ClonkFsDirent = core::mem::zeroed();
        let mut name = [0u8; FS_DIRENT_NAME_MAX + 1];
        let mut found = false;
        loop {
            let rc = fs_readdir(fd as u64, &mut entry);
            if rc == 0 {
                break;
            }
            if rc < 0 || rc != 1 {
                fs_close(fd as u64);
                return if rc < 0 { rc } else { FS_ERR_OPERATION };
            }
            let mut name_length = text_length(entry.name.as_ptr());
            if name_length >= name.len() {
                name_length = name.len() - 1;
            }
            let nm = core::slice::from_raw_parts(entry.name.as_ptr(), name_length);
            if nm == b"." || nm == b".." {
                continue;
            }
            for i in 0..name_length {
                name[i] = entry.name[i];
            }
            name[name_length] = 0;
            found = true;
            break;
        }
        fs_close(fd as u64);
        if !found {
            break;
        }
        let mut child = [0u8; FS_MAX_PATH];
        let prefix_length = text_length(path);
        let name_length = text_length(name.as_ptr());
        if prefix_length + 1 + name_length + 1 > child.len() {
            return FS_ERR_PATH;
        }
        let mut at = 0;
        for j in 0..prefix_length {
            child[at] = *path.add(j);
            at += 1;
        }
        if at > 1 && child[at - 1] != b'/' {
            child[at] = b'/';
            at += 1;
        }
        for j in 0..name_length {
            child[at] = name[j];
            at += 1;
        }
        child[at] = 0;
        let result = remove_tree(child.as_ptr());
        let _ = core::hint::black_box(child);
        if result != 0 {
            return result;
        }
    }
    fs_rmdir(path)
}

unsafe fn next_line(data: *const u8, length: usize, offset: *mut usize, line: *mut *const u8, line_length: *mut usize) -> bool {
    if offset.is_null() || line.is_null() || line_length.is_null() || *offset >= length {
        return false;
    }
    let start = *offset;
    while *offset < length && *data.add(*offset) != b'\n' {
        *offset += 1;
    }
    *line = data.add(start);
    *line_length = *offset - start;
    if *offset < length {
        *offset += 1;
    }
    true
}

unsafe fn write_slice(data: *const u8, length: usize) {
    if length != 0 {
        write_bytes(data, length);
    }
}

unsafe fn write_text_line(data: *const u8, length: usize) {
    write_slice(data, length);
    write_text(b"\n\0".as_ptr());
}

unsafe fn contains_text(data: *const u8, length: usize, needle: *const u8, ignore_case: bool) -> bool {
    let needle_length = text_length(needle);
    if needle_length == 0 {
        return true;
    }
    if needle_length > length {
        return false;
    }
    let mut i = 0;
    while i + needle_length <= length {
        let mut matched = true;
        for j in 0..needle_length {
            let mut a = *data.add(i + j);
            let mut b = *needle.add(j);
            if ignore_case {
                if a >= b'A' && a <= b'Z' {
                    a = a - b'A' + b'a';
                }
                if b >= b'A' && b <= b'Z' {
                    b = b - b'A' + b'a';
                }
            }
            if a != b {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
        i += 1;
    }
    false
}

fn compare_slices(left: *const u8, left_length: usize, right: *const u8, right_length: usize) -> i32 {
    unsafe {
        let shared = if left_length < right_length { left_length } else { right_length };
        for i in 0..shared {
            if *left.add(i) < *right.add(i) {
                return -1;
            }
            if *left.add(i) > *right.add(i) {
                return 1;
            }
        }
    }
    if left_length < right_length {
        return -1;
    }
    if left_length > right_length {
        return 1;
    }
    0
}

fn fold_character(value: u8) -> u8 {
    if value >= b'A' && value <= b'Z' {
        value - b'A' + b'a'
    } else {
        value
    }
}

fn compare_slices_fold(left: *const u8, left_length: usize, right: *const u8, right_length: usize) -> i32 {
    unsafe {
        let shared = if left_length < right_length { left_length } else { right_length };
        for i in 0..shared {
            let a = fold_character(*left.add(i));
            let b = fold_character(*right.add(i));
            if a < b {
                return -1;
            }
            if a > b {
                return 1;
            }
        }
    }
    if left_length < right_length {
        return -1;
    }
    if left_length > right_length {
        return 1;
    }
    0
}

fn slice_is_space(value: u8) -> bool {
    value == b' ' || value == b'\t' || value == b'\r'
}

unsafe fn slice_to_number(data: *const u8, length: usize) -> i64 {
    let mut index = 0;
    while index < length && slice_is_space(*data.add(index)) {
        index += 1;
    }
    let mut negative = false;
    if index < length && (*data.add(index) == b'-' || *data.add(index) == b'+') {
        negative = *data.add(index) == b'-';
        index += 1;
    }
    let mut value: u64 = 0;
    let mut any = false;
    while index < length && *data.add(index) >= b'0' && *data.add(index) <= b'9' {
        let digit = (*data.add(index) - b'0') as u64;
        if value > (u64::MAX - digit) / 10 {
            value = u64::MAX;
        } else {
            value = value * 10 + digit;
        }
        any = true;
        index += 1;
    }
    if !any {
        return 0;
    }
    if negative {
        if value > i64::MAX as u64 + 1 {
            return i64::MIN;
        }
        if value == i64::MAX as u64 + 1 {
            return i64::MIN;
        }
        return -(value as i64);
    }
    if value > i64::MAX as u64 {
        return i64::MAX;
    }
    value as i64
}

unsafe fn count_lines(data: *const u8, length: usize) -> usize {
    let mut count = 0;
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(data, length, &mut offset, &mut line, &mut line_length) {
        count += 1;
    }
    count
}

unsafe fn count_text(data: *const u8, length: usize, lines: *mut u64, words: *mut u64, bytes: *mut u64) {
    let mut line_count: u64 = 0;
    let mut word_count: u64 = 0;
    let mut in_word = false;
    for i in 0..length {
        let value = *data.add(i);
        if value == b'\n' {
            line_count += 1;
        }
        let space = value == b' ' || value == b'\t' || value == b'\n' || value == b'\r';
        if !space && !in_word {
            word_count += 1;
            in_word = true;
        } else if space {
            in_word = false;
        }
    }
    *lines = line_count;
    *words = word_count;
    *bytes = length as u64;
}

unsafe fn expand_character_set(text: *const u8, out: *mut u8, capacity: usize, count: *mut usize) -> bool {
    let mut at = 0;
    let mut i = 0;
    while *text.add(i) != 0 {
        if *text.add(i + 1) == b'-' && *text.add(i + 2) != 0 {
            let first = *text.add(i);
            let last = *text.add(i + 2);
            if last < first {
                return false;
            }
            let mut value = first;
            loop {
                if at >= capacity {
                    return false;
                }
                *out.add(at) = value;
                at += 1;
                if value == last {
                    break;
                }
                value += 1;
            }
            i += 3;
        } else {
            if at >= capacity {
                return false;
            }
            *out.add(at) = *text.add(i);
            at += 1;
            i += 1;
        }
    }
    *count = at;
    true
}

unsafe fn store_history(line: *const u8) {
    let mut length = text_length(line);
    if length == 0 {
        return;
    }
    if HISTORY_COUNT == HISTORY_LIMIT {
        for i in 1..HISTORY_LIMIT {
            let previous_length = text_length(HISTORY_LINES[i].as_ptr());
            for j in 0..=previous_length {
                HISTORY_LINES[i - 1][j] = HISTORY_LINES[i][j];
            }
        }
        HISTORY_COUNT = HISTORY_LIMIT - 1;
    }
    let available = INPUT_BUFFER_SIZE - 1;
    if length > available {
        length = available;
    }
    for i in 0..length {
        HISTORY_LINES[HISTORY_COUNT][i] = *line.add(i);
    }
    HISTORY_LINES[HISTORY_COUNT][length] = 0;
    HISTORY_COUNT += 1;
}

unsafe fn process_error_text(error: i64) -> *const u8 {
    match error {
        PROCESS_ERR_INVALID => b"invalid or unsupported ELF executable\0".as_ptr(),
        PROCESS_ERR_PATH => b"invalid or unterminated path\0".as_ptr(),
        PROCESS_ERR_NOT_FOUND => b"executable not found\0".as_ptr(),
        PROCESS_ERR_IS_DIRECTORY => b"path is a directory\0".as_ptr(),
        PROCESS_ERR_NO_MEMORY => b"out of memory\0".as_ptr(),
        PROCESS_ERR_LIMIT => b"process table is full\0".as_ptr(),
        PROCESS_ERR_IO => b"filesystem I/O error\0".as_ptr(),
        PROCESS_ERR_IMAGE_LIMIT => b"executable exceeds the 1 MiB image limit\0".as_ptr(),
        _ => b"process creation failed\0".as_ptr(),
    }
}

// ---- commands ----

unsafe fn command_exec(path: *const u8, argv: *const u64, argc: u64) {
    write_text(b"Loading \0".as_ptr());
    write_text(path);
    write_text(b"...\n\0".as_ptr());
    let pid = sys_spawn(path, argv, argc as usize);
    if pid < 0 {
        COMMAND_STATUS = 1;
        write_text(b"exec: \0".as_ptr());
        write_text(process_error_text(pid));
        write_text(b"\n\0".as_ptr());
        return;
    }
    write_text(b"Created process PID \0".as_ptr());
    write_signed_number(pid);
    write_text(b"\n\0".as_ptr());
    let mut status: i64 = i64::MIN;
    let waited = sys_wait(pid as u64, &mut status as *mut i64 as u64);
    if waited != pid {
        COMMAND_STATUS = 1;
        write_text(b"exec: wait failed; return value \0".as_ptr());
        write_signed_number(waited);
        write_text(b"\n\0".as_ptr());
        return;
    }
    if status == 0 {
        COMMAND_STATUS = 0;
    } else if status > 0 && status <= 255 {
        COMMAND_STATUS = status as i32;
    } else {
        COMMAND_STATUS = 1;
    }
    write_text(b"Process \0".as_ptr());
    write_signed_number(pid);
    write_text(b" exited with status \0".as_ptr());
    write_signed_number(status);
    write_text(b".\n\0".as_ptr());
}

unsafe fn command_spawn(path: *const u8, argv: *const u64, argc: u64) {
    let pid = sys_spawn(path, argv, argc as usize);
    if pid < 0 {
        write_text(b"spawn: \0".as_ptr());
        write_text(process_error_text(pid));
        write_text(b"\n\0".as_ptr());
        return;
    }
    write_text(b"Spawned process PID \0".as_ptr());
    write_signed_number(pid);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_ls(path: *const u8) {
    let descriptor = fs_open(path, FS_OPEN_READ);
    if descriptor <= 0 {
        print_filesystem_error(b"ls\0".as_ptr(), descriptor);
        return;
    }
    let mut count = 0;
    let mut failed = false;
    let mut entry: ClonkFsDirent = core::mem::zeroed();
    loop {
        let rc = fs_readdir(descriptor as u64, &mut entry);
        if rc == 0 {
            break;
        }
        if rc < 0 {
            print_filesystem_error(b"ls\0".as_ptr(), rc);
            failed = true;
            break;
        }
        if rc != 1 || entry.name[0] == 0 || entry.type_ > 1 {
            print_filesystem_error(b"ls\0".as_ptr(), FS_ERR_OPERATION);
            failed = true;
            break;
        }
        let name_length = text_length(entry.name.as_ptr());
        if strings_equal(entry.name.as_ptr(), name_length, b".\0".as_ptr())
            || strings_equal(entry.name.as_ptr(), name_length, b"..\0".as_ptr())
        {
            continue;
        }
        write_text(entry.name.as_ptr());
        write_text(if entry.type_ == FS_TYPE_DIR { b"/\n\0".as_ptr() } else { b"\n\0".as_ptr() });
        count += 1;
    }
    if count == 0 && !failed {
        write_text(b"(empty)\n\0".as_ptr());
    }
    if fs_close(descriptor as u64) != 0 {
        print_filesystem_error(b"ls\0".as_ptr(), FS_ERR_BAD_HANDLE);
    }
}

unsafe fn command_touch(path: *const u8) {
    let descriptor = fs_open(path, FS_OPEN_WRITE | FS_OPEN_CREATE);
    if descriptor <= 0 {
        print_filesystem_error(b"touch\0".as_ptr(), descriptor);
        return;
    }
    if fs_close(descriptor as u64) != 0 {
        print_filesystem_error(b"touch\0".as_ptr(), FS_ERR_BAD_HANDLE);
        return;
    }
    write_text(b"created \0".as_ptr());
    write_text(path);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_write(path: *const u8, text: *const u8) {
    let descriptor = fs_open(path, FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNCATE);
    if descriptor <= 0 {
        print_filesystem_error(b"write\0".as_ptr(), descriptor);
        return;
    }
    let length = text_length(text);
    let mut offset = 0;
    let mut succeeded = true;
    while offset < length {
        let mut amount = length - offset;
        if amount > FS_MAX_TRANSFER {
            amount = FS_MAX_TRANSFER;
        }
        let written = fs_write(descriptor as u64, text.add(offset), amount);
        if written <= 0 || written as u64 > amount as u64 {
            print_filesystem_error(b"write\0".as_ptr(), if written < 0 { written } else { FS_ERR_OPERATION });
            succeeded = false;
            break;
        }
        offset += written as usize;
    }
    if fs_close(descriptor as u64) != 0 {
        print_filesystem_error(b"write\0".as_ptr(), FS_ERR_BAD_HANDLE);
        succeeded = false;
    }
    if succeeded {
        write_text(b"wrote \0".as_ptr());
        write_text(path);
        write_text(b"\n\0".as_ptr());
    }
}

unsafe fn command_mkdir(path: *const u8) {
    let rc = fs_mkdir(path);
    if rc != 0 {
        print_filesystem_error(b"mkdir\0".as_ptr(), rc);
        return;
    }
    write_text(b"created directory \0".as_ptr());
    write_text(path);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_rmdir(path: *const u8) {
    let rc = fs_rmdir(path);
    if rc != 0 {
        print_filesystem_error(b"rmdir\0".as_ptr(), rc);
        return;
    }
    write_text(b"removed directory \0".as_ptr());
    write_text(path);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_pwd() {
    let mut cwd = [0u8; FS_MAX_PATH];
    let rc = sys_getcwd(cwd.as_mut_ptr(), cwd.len());
    if rc != 0 {
        print_filesystem_error(b"pwd\0".as_ptr(), rc);
        return;
    }
    write_text(cwd.as_ptr());
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_cd(path: *const u8) {
    let mut current = [0u8; FS_MAX_PATH];
    let mut rc = sys_getcwd(current.as_mut_ptr(), current.len());
    if rc != 0 {
        print_filesystem_error(b"cd\0".as_ptr(), rc);
        return;
    }
    if texts_equal(path, b"-\0".as_ptr()) {
        if !PREVIOUS_CWD_VALID {
            write_text(b"cd: no previous directory\n\0".as_ptr());
            return;
        }
        rc = sys_chdir(PREVIOUS_CWD.as_ptr());
        if rc != 0 {
            print_filesystem_error(b"cd\0".as_ptr(), rc);
            return;
        }
        for i in 0..=text_length(current.as_ptr()) {
            PREVIOUS_CWD[i] = current[i];
        }
        return;
    }
    rc = sys_chdir(path);
    if rc != 0 {
        print_filesystem_error(b"cd\0".as_ptr(), rc);
        return;
    }
    for i in 0..=text_length(current.as_ptr()) {
        PREVIOUS_CWD[i] = current[i];
    }
    PREVIOUS_CWD_VALID = true;
}

unsafe fn command_rm(path: *const u8) {
    let rc = fs_unlink(path);
    if rc != 0 {
        print_filesystem_error(b"rm\0".as_ptr(), rc);
        return;
    }
    write_text(b"removed \0".as_ptr());
    write_text(path);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_cat_files(paths: *mut *mut u8, count: usize) {
    if count == 0 {
        let mut length = 0;
        let rc = load_stream(ptr::null(), TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
        if rc != 0 {
            print_filesystem_error(b"cat\0".as_ptr(), rc);
            return;
        }
        write_slice(TEXT_BUFFER.as_ptr(), length);
        if length != 0 && TEXT_BUFFER[length - 1] != b'\n' {
            write_text(b"\n\0".as_ptr());
        }
        return;
    }
    if !resolve_command_paths(paths, count) {
        write_text(b"cat: invalid path\n\0".as_ptr());
        return;
    }
    for i in 0..count {
        let mut length = 0;
        let rc = load_file(*paths.add(i), TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
        if rc != 0 {
            print_filesystem_error(b"cat\0".as_ptr(), rc);
            continue;
        }
        write_slice(TEXT_BUFFER.as_ptr(), length);
        if length != 0 && TEXT_BUFFER[length - 1] != b'\n' {
            write_text(b"\n\0".as_ptr());
        }
    }
}

unsafe fn command_uname(option: *const u8) {
    if option.is_null() || strings_equal(option, text_length(option), b"-s\0".as_ptr()) {
        write_text(b"Clonk\n\0".as_ptr());
    } else if strings_equal(option, text_length(option), b"-r\0".as_ptr()) {
        write_text(b"0.1.1\n\0".as_ptr());
    } else if strings_equal(option, text_length(option), b"-n\0".as_ptr()) {
        write_text(b"clonk\n\0".as_ptr());
    } else if strings_equal(option, text_length(option), b"-m\0".as_ptr()) {
        write_text(b"x86_64\n\0".as_ptr());
    } else if strings_equal(option, text_length(option), b"-a\0".as_ptr()) {
        write_text(b"Clonk clonk 0.1.1 x86_64 GNU/Clonk\n\0".as_ptr());
    } else {
        write_text(b"Usage: uname [-s|-n|-r|-m|-a]\n\0".as_ptr());
    }
}

unsafe fn command_printf(tokens: *mut *mut u8, count: usize) {
    if count == 0 {
        write_text(b"Usage: printf FORMAT [ARGUMENT...]\n\0".as_ptr());
        return;
    }
    let format = *tokens;
    let mut argument = 1;
    let mut i = 0;
    while *format.add(i) != 0 {
        let character = *format.add(i);
        if character == b'\\' && *format.add(i + 1) != 0 {
            i += 1;
            match *format.add(i) {
                b'n' => { write_character(b'\n'); }
                b't' => { write_character(b'\t'); }
                b'r' => { write_character(b'\r'); }
                other => { write_character(other); }
            }
            i += 1;
            continue;
        }
        if character != b'%' {
            write_character(character);
            i += 1;
            continue;
        }
        if *format.add(i + 1) == 0 {
            write_character(b'%');
            break;
        }
        i += 1;
        let conversion = *format.add(i);
        if conversion == b'%' {
            write_character(b'%');
        } else if argument >= count {
            write_text(b"(null)\0".as_ptr());
        } else if conversion == b's' {
            write_text(*tokens.add(argument));
            argument += 1;
        } else if conversion == b'd' || conversion == b'i' {
            let mut value: i64 = 0;
            if !parse_signed_number(*tokens.add(argument), &mut value) {
                value = 0;
            }
            write_signed_number(value);
            argument += 1;
        } else if conversion == b'u' {
            let mut value: u64 = 0;
            if !parse_unsigned_number(*tokens.add(argument), &mut value) {
                value = 0;
            }
            write_unsigned_number(value);
            argument += 1;
        } else if conversion == b'c' {
            let value = *(*tokens.add(argument));
            write_character(if value == 0 { b' ' } else { value });
            argument += 1;
        } else {
            write_character(b'%');
            write_character(conversion);
        }
        i += 1;
    }
}

unsafe fn command_seq(tokens: *mut *mut u8, count: usize) {
    let mut start: i64 = 1;
    let mut step: i64 = 1;
    let mut end: i64 = 0;
    if count == 1 {
        if !parse_signed_number(*tokens, &mut end) {
            write_text(b"seq: invalid number\n\0".as_ptr());
            return;
        }
        if end < start {
            step = -1;
        }
    } else if count == 2 {
        if !parse_signed_number(*tokens, &mut start) || !parse_signed_number(*tokens.add(1), &mut end) {
            write_text(b"seq: invalid number\n\0".as_ptr());
            return;
        }
        step = if end >= start { 1 } else { -1 };
    } else if count == 3 {
        if !parse_signed_number(*tokens, &mut start)
            || !parse_signed_number(*tokens.add(1), &mut step)
            || !parse_signed_number(*tokens.add(2), &mut end)
        {
            write_text(b"seq: invalid number\n\0".as_ptr());
            return;
        }
        if step == 0 {
            write_text(b"seq: zero increment\n\0".as_ptr());
            return;
        }
    } else {
        write_text(b"Usage: seq [START [INCREMENT]] END\n\0".as_ptr());
        return;
    }
    let mut emitted = 0;
    let mut value = start;
    loop {
        if if step > 0 { value > end } else { value < end } {
            break;
        }
        write_signed_number(value);
        write_text(b"\n\0".as_ptr());
        emitted += 1;
        if emitted >= 10000 {
            break;
        }
        let next = value as i128 + step as i128;
        if next < i64::MIN as i128 || next > i64::MAX as i128 {
            break;
        }
        value = next as i64;
    }
}

const FACTOR_MAX: u64 = 1_000_000_000_000;

unsafe fn print_prime_factors(number: u64) {
    write_unsigned_number(number);
    write_text(b":\0".as_ptr());
    if number <= 1 {
        write_text(b"\n\0".as_ptr());
        return;
    }
    let mut remaining = number;
    let mut factor: u64 = 2;
    while factor <= remaining / factor {
        while remaining % factor == 0 {
            write_text(b" \0".as_ptr());
            write_unsigned_number(factor);
            remaining /= factor;
        }
        factor += 1;
    }
    if remaining > 1 {
        write_text(b" \0".as_ptr());
        write_unsigned_number(remaining);
    }
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_factor(tokens: *mut *mut u8, count: usize) {
    if count == 0 {
        write_text(b"Usage: factor NUMBER...\n\0".as_ptr());
        return;
    }
    for i in 0..count {
        let mut number: u64 = 0;
        if !parse_unsigned_number(*tokens.add(i), &mut number) {
            write_text(b"factor: invalid number: \0".as_ptr());
            write_text(*tokens.add(i));
            write_text(b"\n\0".as_ptr());
            continue;
        }
        if number > FACTOR_MAX {
            write_text(b"factor: number too large for trial division\n\0".as_ptr());
            continue;
        }
        print_prime_factors(number);
    }
}

unsafe fn write_arithmetic_result(value: i128) -> bool {
    if value < i64::MIN as i128 || value > i64::MAX as i128 {
        write_text(b"expr: integer overflow\n\0".as_ptr());
        return false;
    }
    write_signed_number(value as i64);
    write_text(b"\n\0".as_ptr());
    true
}

unsafe fn command_expr(tokens: *mut *mut u8, count: usize) {
    if count == 1 {
        write_text(*tokens);
        write_text(b"\n\0".as_ptr());
        return;
    }
    if count == 2 && strings_equal(*tokens, 6, b"length\0".as_ptr()) {
        write_unsigned_number(text_length(*tokens.add(1)) as u64);
        write_text(b"\n\0".as_ptr());
        return;
    }
    if count != 3 {
        write_text(b"Usage: expr LENGTH STRING | expr A OP B\n\0".as_ptr());
        return;
    }
    let mut left: i64 = 0;
    let mut right: i64 = 0;
    if !parse_signed_number(*tokens, &mut left) || !parse_signed_number(*tokens.add(2), &mut right) {
        write_text(b"expr: invalid number\n\0".as_ptr());
        return;
    }
    let operation = *tokens.add(1);
    let eq = |s: &[u8]| texts_equal(operation, s.as_ptr());
    if eq(b"=\0") || eq(b"==\0") {
        write_text(if left == right { b"1\n\0".as_ptr() } else { b"0\n\0".as_ptr() });
        return;
    }
    if eq(b"!=\0") {
        write_text(if left != right { b"1\n\0".as_ptr() } else { b"0\n\0".as_ptr() });
        return;
    }
    if eq(b"<\0") {
        write_text(if left < right { b"1\n\0".as_ptr() } else { b"0\n\0".as_ptr() });
        return;
    }
    if eq(b"<=\0") {
        write_text(if left <= right { b"1\n\0".as_ptr() } else { b"0\n\0".as_ptr() });
        return;
    }
    if eq(b">\0") {
        write_text(if left > right { b"1\n\0".as_ptr() } else { b"0\n\0".as_ptr() });
        return;
    }
    if eq(b">=\0") {
        write_text(if left >= right { b"1\n\0".as_ptr() } else { b"0\n\0".as_ptr() });
        return;
    }
    if eq(b"+\0") {
        write_arithmetic_result(left as i128 + right as i128);
        return;
    }
    if eq(b"-\0") {
        write_arithmetic_result(left as i128 - right as i128);
        return;
    }
    if eq(b"*\0") {
        write_arithmetic_result(left as i128 * right as i128);
        return;
    }
    if eq(b"/\0") || eq(b"%\0") {
        if right == 0 {
            write_text(b"expr: division by zero\n\0".as_ptr());
            return;
        }
        if left == i64::MIN && right == -1 {
            write_text(b"expr: integer overflow\n\0".as_ptr());
            return;
        }
        let result = if eq(b"/\0") { left / right } else { left % right };
        write_signed_number(result);
        write_text(b"\n\0".as_ptr());
        return;
    }
    write_text(b"expr: unknown operator: \0".as_ptr());
    write_text(operation);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_wc(tokens: *mut *mut u8, count: usize) {
    let mut want_lines = false;
    let mut want_words = false;
    let mut want_bytes = false;
    let mut index = 0;
    while index < count && *(*tokens.add(index)) == b'-' && *(*tokens.add(index)).add(1) != 0 {
        let tok = *tokens.add(index);
        let mut i = 1;
        while *tok.add(i) != 0 {
            match *tok.add(i) {
                b'l' => want_lines = true,
                b'w' => want_words = true,
                b'c' => want_bytes = true,
                _ => {
                    write_text(b"Usage: wc [-lwc] FILE...\n\0".as_ptr());
                    return;
                }
            }
            i += 1;
        }
        index += 1;
    }
    if !want_lines && !want_words && !want_bytes {
        want_lines = true;
        want_words = true;
        want_bytes = true;
    }
    if index < count && !resolve_command_paths(tokens.add(index), count - index) {
        write_text(b"wc: invalid path\n\0".as_ptr());
        return;
    }
    let mut total_lines: u64 = 0;
    let mut total_words: u64 = 0;
    let mut total_bytes: u64 = 0;
    let files = if index == count { 1 } else { count - index };
    for file in 0..files {
        let path: *const u8 = if index == count { ptr::null() } else { *tokens.add(index + file) };
        let mut length = 0;
        let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
        if rc != 0 {
            print_filesystem_error(b"wc\0".as_ptr(), rc);
            continue;
        }
        let mut lines: u64 = 0;
        let mut words: u64 = 0;
        let mut bytes: u64 = 0;
        count_text(TEXT_BUFFER.as_ptr(), length, &mut lines, &mut words, &mut bytes);
        if want_lines { write_unsigned_number(lines); write_text(b" \0".as_ptr()); }
        if want_words { write_unsigned_number(words); write_text(b" \0".as_ptr()); }
        if want_bytes { write_unsigned_number(bytes); write_text(b" \0".as_ptr()); }
        write_text(if path.is_null() { b"-\0".as_ptr() } else { path });
        write_text(b"\n\0".as_ptr());
        total_lines += lines;
        total_words += words;
        total_bytes += bytes;
    }
    if files > 1 {
        if want_lines { write_unsigned_number(total_lines); write_text(b" \0".as_ptr()); }
        if want_words { write_unsigned_number(total_words); write_text(b" \0".as_ptr()); }
        if want_bytes { write_unsigned_number(total_bytes); write_text(b" \0".as_ptr()); }
        write_text(b"total\n\0".as_ptr());
    }
}

unsafe fn command_head_tail(tokens: *mut *mut u8, count: usize, tail: bool) {
    let name: *const u8 = if tail { b"tail\0".as_ptr() } else { b"head\0".as_ptr() };
    let mut wanted: u64 = 10;
    let mut index = 0;
    if index + 1 < count && strings_equal(*tokens.add(index), 2, b"-n\0".as_ptr())
        && parse_unsigned_number(*tokens.add(index + 1), &mut wanted)
    {
        index += 2;
    } else if index < count && *(*tokens.add(index)) == b'-' && parse_unsigned_number((*tokens.add(index)).add(1), &mut wanted) {
        index += 1;
    }
    let mut path: *mut u8 = if index < count { *tokens.add(index) } else { ptr::null_mut() };
    if !path.is_null() && !resolve_command_paths(&mut path, 1) {
        write_text(name);
        write_text(b": invalid path\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(name, rc);
        return;
    }
    let total = count_lines(TEXT_BUFFER.as_ptr(), length);
    let mut start = 0;
    let mut stop = if total < wanted as usize { total } else { wanted as usize };
    if tail && total > wanted as usize {
        start = total - wanted as usize;
        stop = total;
    }
    let mut current = 0;
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        if current >= start && current < stop {
            write_text_line(line, line_length);
        }
        current += 1;
    }
}

unsafe fn command_grep(tokens: *mut *mut u8, count: usize) {
    let mut ignore_case = false;
    let mut invert = false;
    let mut show_numbers = false;
    let mut count_only = false;
    let mut files_only = false;
    let mut index = 0;
    while index < count && *(*tokens.add(index)) == b'-' && *(*tokens.add(index)).add(1) != 0 {
        let tok = *tokens.add(index);
        let mut i = 1;
        while *tok.add(i) != 0 {
            match *tok.add(i) {
                b'i' => ignore_case = true,
                b'v' => invert = true,
                b'n' => show_numbers = true,
                b'c' => count_only = true,
                b'l' => files_only = true,
                _ => {
                    write_text(b"Usage: grep [-ivncl] PATTERN FILE...\n\0".as_ptr());
                    return;
                }
            }
            i += 1;
        }
        index += 1;
    }
    if index >= count {
        write_text(b"Usage: grep [-ivncl] PATTERN FILE...\n\0".as_ptr());
        return;
    }
    let pattern = *tokens.add(index);
    index += 1;
    if index < count && !resolve_command_paths(tokens.add(index), count - index) {
        write_text(b"grep: invalid path\n\0".as_ptr());
        return;
    }
    let files = if index == count { 1 } else { count - index };
    let prefix_path = files > 1;
    for file in 0..files {
        let path: *const u8 = if index == count { ptr::null() } else { *tokens.add(index + file) };
        let mut length = 0;
        let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
        if rc != 0 {
            print_filesystem_error(b"grep\0".as_ptr(), rc);
            continue;
        }
        let mut matched = 0;
        let mut offset = 0;
        let mut line: *const u8 = ptr::null();
        let mut line_length = 0;
        let mut number = 0;
        while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
            number += 1;
            let mut hit = contains_text(line, line_length, pattern, ignore_case);
            if invert {
                hit = !hit;
            }
            if !hit {
                continue;
            }
            matched += 1;
            if !count_only && !files_only {
                if prefix_path {
                    write_text(if path.is_null() { b"-\0".as_ptr() } else { path });
                    write_text(b":\0".as_ptr());
                }
                if show_numbers {
                    write_unsigned_number(number as u64);
                    write_text(b":\0".as_ptr());
                }
                write_text_line(line, line_length);
            }
        }
        if files_only && matched != 0 {
            write_text(if path.is_null() { b"-\0".as_ptr() } else { path });
            write_text(b"\n\0".as_ptr());
        } else if count_only {
            if prefix_path {
                write_text(if path.is_null() { b"-\0".as_ptr() } else { path });
                write_text(b":\0".as_ptr());
            }
            write_unsigned_number(matched as u64);
            write_text(b"\n\0".as_ptr());
        }
    }
}

unsafe fn sort_compare_lines(left_index: usize, right_index: usize, numeric: bool, fold_case: bool) -> i32 {
    let left = TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[left_index]);
    let right = TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[right_index]);
    let left_length = LINE_LENGTHS[left_index];
    let right_length = LINE_LENGTHS[right_index];
    if numeric {
        let a = slice_to_number(left, left_length);
        let b = slice_to_number(right, right_length);
        if a < b { return -1; }
        if a > b { return 1; }
        return 0;
    }
    if fold_case {
        compare_slices_fold(left, left_length, right, right_length)
    } else {
        compare_slices(left, left_length, right, right_length)
    }
}

unsafe fn collect_lines(length: usize, command: *const u8, line_count_out: *mut usize) -> bool {
    let mut line_count = 0;
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        if line_count >= MAX_LINE_RECORDS {
            write_text(command);
            write_text(b": too many lines\n\0".as_ptr());
            return false;
        }
        LINE_OFFSETS[line_count] = (line as usize) - (TEXT_BUFFER.as_ptr() as usize);
        LINE_LENGTHS[line_count] = line_length;
        line_count += 1;
    }
    *line_count_out = line_count;
    true
}

unsafe fn command_sort(tokens: *mut *mut u8, count: usize) {
    let mut numeric = false;
    let mut reverse = false;
    let mut unique = false;
    let mut fold_case = false;
    let mut index = 0;
    while index < count && *(*tokens.add(index)) == b'-' && *(*tokens.add(index)).add(1) != 0 {
        let tok = *tokens.add(index);
        let mut i = 1;
        while *tok.add(i) != 0 {
            match *tok.add(i) {
                b'n' => numeric = true,
                b'r' => reverse = true,
                b'u' => unique = true,
                b'f' => fold_case = true,
                _ => {
                    write_text(b"Usage: sort [-nruf] [FILE]\n\0".as_ptr());
                    return;
                }
            }
            i += 1;
        }
        index += 1;
    }
    if index + 1 < count {
        write_text(b"Usage: sort [-nruf] [FILE]\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let path: *const u8 = if index < count { *tokens.add(index) } else { ptr::null() };
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"sort\0".as_ptr(), rc);
        return;
    }
    let mut line_count = 0;
    if !collect_lines(length, b"sort\0".as_ptr(), &mut line_count) {
        return;
    }
    for i in 1..line_count {
        let mut j = i;
        while j > 0 {
            let mut comparison = sort_compare_lines(j, j - 1, numeric, fold_case);
            if reverse {
                comparison = -comparison;
            }
            if comparison >= 0 {
                break;
            }
            let saved_offset = LINE_OFFSETS[j];
            let saved_length = LINE_LENGTHS[j];
            LINE_OFFSETS[j] = LINE_OFFSETS[j - 1];
            LINE_LENGTHS[j] = LINE_LENGTHS[j - 1];
            LINE_OFFSETS[j - 1] = saved_offset;
            LINE_LENGTHS[j - 1] = saved_length;
            j -= 1;
        }
    }
    for i in 0..line_count {
        if unique && i > 0 && sort_compare_lines(i, i - 1, numeric, fold_case) == 0 {
            continue;
        }
        write_text_line(TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[i]), LINE_LENGTHS[i]);
    }
}

unsafe fn command_uniq(tokens: *mut *mut u8, count: usize) {
    let mut show_counts = false;
    let mut only_duplicates = false;
    let mut only_unique = false;
    let mut fold_case = false;
    let mut index = 0;
    while index < count && *(*tokens.add(index)) == b'-' && *(*tokens.add(index)).add(1) != 0 {
        let tok = *tokens.add(index);
        let mut i = 1;
        while *tok.add(i) != 0 {
            match *tok.add(i) {
                b'c' => show_counts = true,
                b'd' => only_duplicates = true,
                b'u' => only_unique = true,
                b'i' => fold_case = true,
                _ => {
                    write_text(b"Usage: uniq [-cdui] [FILE]\n\0".as_ptr());
                    return;
                }
            }
            i += 1;
        }
        index += 1;
    }
    if index + 1 < count {
        write_text(b"Usage: uniq [-cdui] [FILE]\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let path: *const u8 = if index < count { *tokens.add(index) } else { ptr::null() };
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"uniq\0".as_ptr(), rc);
        return;
    }
    let mut line_count = 0;
    if !collect_lines(length, b"uniq\0".as_ptr(), &mut line_count) {
        return;
    }
    let mut start = 0;
    while start < line_count {
        let mut end = start + 1;
        while end < line_count {
            let left = TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[start]);
            let right = TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[end]);
            let comparison = if fold_case {
                compare_slices_fold(left, LINE_LENGTHS[start], right, LINE_LENGTHS[end])
            } else {
                compare_slices(left, LINE_LENGTHS[start], right, LINE_LENGTHS[end])
            };
            if comparison != 0 {
                break;
            }
            end += 1;
        }
        let repetitions = end - start;
        let duplicate = repetitions > 1;
        if (only_duplicates && !duplicate) || (only_unique && duplicate) {
            start = end;
            continue;
        }
        if show_counts {
            write_padded_number(repetitions as u64, 7);
            write_text(b" \0".as_ptr());
        }
        write_text_line(TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[start]), LINE_LENGTHS[start]);
        start = end;
    }
}

unsafe fn command_rev(tokens: *mut *mut u8, count: usize) {
    if count > 1 {
        write_text(b"Usage: rev [FILE]\n\0".as_ptr());
        return;
    }
    let path: *const u8 = if count == 0 { ptr::null() } else { *tokens };
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"rev\0".as_ptr(), rc);
        return;
    }
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        for i in 0..line_length {
            TEXT_BUFFER2[i] = *line.add(line_length - 1 - i);
        }
        write_text_line(TEXT_BUFFER2.as_ptr(), line_length);
    }
}

unsafe fn write_padded_number(mut value: u64, width: usize) {
    let mut digits = [0u8; 20];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for _ in count..width {
        write_character(b' ');
    }
    while count != 0 {
        count -= 1;
        write_character(digits[count]);
    }
}

unsafe fn write_zero_padded_number(mut value: u64, width: usize) {
    let mut digits = [0u8; 20];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for _ in count..width {
        write_character(b'0');
    }
    while count != 0 {
        count -= 1;
        write_character(digits[count]);
    }
}

unsafe fn write_hex_number(mut value: u64, width: usize) {
    let hex_digits = b"0123456789abcdef";
    let mut digits = [0u8; 16];
    let mut count = 0;
    loop {
        digits[count] = hex_digits[(value & 0xF) as usize];
        count += 1;
        value >>= 4;
        if value == 0 {
            break;
        }
    }
    for _ in count..width {
        write_character(b'0');
    }
    while count != 0 {
        count -= 1;
        write_character(digits[count]);
    }
}

unsafe fn write_octal_number(mut value: u64, width: usize) {
    let mut digits = [0u8; 24];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (value & 7) as u8;
        count += 1;
        value >>= 3;
        if value == 0 {
            break;
        }
    }
    for _ in count..width {
        write_character(b'0');
    }
    while count != 0 {
        count -= 1;
        write_character(digits[count]);
    }
}

unsafe fn command_nl(tokens: *mut *mut u8, count: usize) {
    if count > 1 {
        write_text(b"Usage: nl [FILE]\n\0".as_ptr());
        return;
    }
    let path: *const u8 = if count == 0 { ptr::null() } else { *tokens };
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"nl\0".as_ptr(), rc);
        return;
    }
    let mut number: u64 = 1;
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        write_padded_number(number, 6);
        number += 1;
        write_text(b"\t\0".as_ptr());
        write_text_line(line, line_length);
    }
}

unsafe fn command_strings(tokens: *mut *mut u8, count: usize) {
    if count > 1 {
        write_text(b"Usage: strings [FILE]\n\0".as_ptr());
        return;
    }
    let path: *const u8 = if count == 0 { ptr::null() } else { *tokens };
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"strings\0".as_ptr(), rc);
        return;
    }
    let mut start = 0;
    for i in 0..=length {
        let value = if i < length { TEXT_BUFFER[i] } else { 0 };
        let printable = value >= 0x20 && value <= 0x7E;
        if printable {
            continue;
        }
        if i >= start + 4 {
            write_text_line(TEXT_BUFFER.as_ptr().add(start), i - start);
        }
        start = i + 1;
    }
}

unsafe fn command_tr(tokens: *mut *mut u8, count: usize) {
    if count != 2 && count != 3 {
        write_text(b"Usage: tr SET1 SET2 [FILE]\n\0".as_ptr());
        return;
    }
    let mut set1 = [0u8; 256];
    let mut set2 = [0u8; 256];
    let mut set1_count = 0;
    let mut set2_count = 0;
    if !expand_character_set(*tokens, set1.as_mut_ptr(), set1.len(), &mut set1_count)
        || !expand_character_set(*tokens.add(1), set2.as_mut_ptr(), set2.len(), &mut set2_count)
    {
        write_text(b"tr: invalid character set\n\0".as_ptr());
        return;
    }
    let mut map = [0u8; 256];
    for i in 0..map.len() {
        map[i] = i as u8;
    }
    let pairs = if set1_count < set2_count { set1_count } else { set2_count };
    for i in 0..pairs {
        map[set1[i] as usize] = set2[i];
    }
    let mut length = 0;
    let path: *const u8 = if count == 3 { *tokens.add(2) } else { ptr::null() };
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"tr\0".as_ptr(), rc);
        return;
    }
    for i in 0..length {
        TEXT_BUFFER[i] = map[TEXT_BUFFER[i] as usize];
    }
    write_slice(TEXT_BUFFER.as_ptr(), length);
}

unsafe fn parse_cut_fields(text: *const u8, selected: *mut u8) -> bool {
    for i in 0..MAX_CUT_FIELDS {
        *selected.add(i) = 0;
    }
    let mut cursor = text;
    if cursor.is_null() || *cursor == 0 {
        return false;
    }
    while *cursor != 0 {
        if *cursor < b'0' || *cursor > b'9' {
            return false;
        }
        let mut start: u64 = 0;
        while *cursor >= b'0' && *cursor <= b'9' {
            if start <= MAX_CUT_FIELDS as u64 {
                start = start * 10 + (*cursor - b'0') as u64;
            }
            cursor = cursor.add(1);
        }
        let mut end = start;
        if *cursor == b'-' {
            cursor = cursor.add(1);
            if *cursor >= b'0' && *cursor <= b'9' {
                end = 0;
                while *cursor >= b'0' && *cursor <= b'9' {
                    if end <= MAX_CUT_FIELDS as u64 {
                        end = end * 10 + (*cursor - b'0') as u64;
                    }
                    cursor = cursor.add(1);
                }
            } else {
                end = u64::MAX;
            }
        }
        if start == 0 || end < start {
            return false;
        }
        let limit = if end < MAX_CUT_FIELDS as u64 { end } else { MAX_CUT_FIELDS as u64 };
        let mut field = start;
        while field <= limit {
            *selected.add((field - 1) as usize) = 1;
            field += 1;
        }
        if *cursor == b',' {
            cursor = cursor.add(1);
            if *cursor == 0 {
                return false;
            }
        } else if *cursor != 0 {
            return false;
        }
    }
    true
}

unsafe fn command_cut(tokens: *mut *mut u8, count: usize) {
    let mut delimiter: u8 = b'\t';
    let mut selected = [0u8; MAX_CUT_FIELDS];
    let mut have_fields = false;
    let mut only_delimited = false;
    let mut index = 0;
    while index < count && *(*tokens.add(index)) == b'-' && *(*tokens.add(index)).add(1) != 0 {
        let tok = *tokens.add(index);
        if *tok.add(1) == b'f' {
            let arg = if *tok.add(2) != 0 {
                tok.add(2)
            } else if index + 1 < count {
                index += 1;
                *tokens.add(index)
            } else {
                write_text(b"Usage: cut [-s] [-d DELIM] -f LIST [FILE]\n\0".as_ptr());
                return;
            };
            if !parse_cut_fields(arg, selected.as_mut_ptr()) {
                write_text(b"cut: invalid field list\n\0".as_ptr());
                return;
            }
            have_fields = true;
            index += 1;
        } else if *tok.add(1) == b'd' {
            if *tok.add(2) != 0 {
                delimiter = *tok.add(2);
            } else if index + 1 < count {
                index += 1;
                delimiter = *(*tokens.add(index));
            } else {
                write_text(b"Usage: cut [-s] [-d DELIM] -f LIST [FILE]\n\0".as_ptr());
                return;
            }
            index += 1;
        } else if *tok.add(1) == b's' && *tok.add(2) == 0 {
            only_delimited = true;
            index += 1;
        } else {
            write_text(b"Usage: cut [-s] [-d DELIM] -f LIST [FILE]\n\0".as_ptr());
            return;
        }
    }
    if !have_fields || index + 1 < count {
        write_text(b"Usage: cut [-s] [-d DELIM] -f LIST [FILE]\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let path: *const u8 = if index < count { *tokens.add(index) } else { ptr::null() };
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"cut\0".as_ptr(), rc);
        return;
    }
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        let mut has_delimiter = false;
        for i in 0..line_length {
            if *line.add(i) == delimiter {
                has_delimiter = true;
                break;
            }
        }
        if !has_delimiter {
            if !only_delimited {
                write_text_line(line, line_length);
            }
            continue;
        }
        let mut current: u64 = 1;
        let mut start = 0;
        let mut wrote = false;
        for i in 0..=line_length {
            if i != line_length && *line.add(i) != delimiter {
                continue;
            }
            if current <= MAX_CUT_FIELDS as u64 && selected[(current - 1) as usize] != 0 {
                if wrote {
                    write_character(delimiter);
                }
                write_slice(line.add(start), i - start);
                wrote = true;
            }
            current += 1;
            start = i + 1;
        }
        write_text(b"\n\0".as_ptr());
    }
}

unsafe fn command_diff(tokens: *mut *mut u8, count: usize) {
    if count != 2 {
        write_text(b"Usage: diff FILE1 FILE2\n\0".as_ptr());
        return;
    }
    let mut left_length = 0;
    let mut right_length = 0;
    let mut rc = load_file(*tokens, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut left_length);
    if rc != 0 {
        print_filesystem_error(b"diff\0".as_ptr(), rc);
        return;
    }
    rc = load_file(*tokens.add(1), TEXT_BUFFER2.as_mut_ptr(), TEXT_BUFFER2.len(), &mut right_length);
    if rc != 0 {
        print_filesystem_error(b"diff\0".as_ptr(), rc);
        return;
    }
    let mut left_offset = 0;
    let mut right_offset = 0;
    let mut left_line: *const u8 = ptr::null();
    let mut right_line: *const u8 = ptr::null();
    let mut left_line_length = 0;
    let mut right_line_length = 0;
    let mut left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
    let mut right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
    while left_valid || right_valid {
        if !(left_valid && right_valid && compare_slices(left_line, left_line_length, right_line, right_line_length) == 0) {
            if left_valid {
                write_text(b"< \0".as_ptr());
                write_text_line(left_line, left_line_length);
            } else {
                write_text(b"> \0".as_ptr());
                write_text_line(right_line, right_line_length);
            }
            if right_valid && left_valid {
                write_text(b"> \0".as_ptr());
                write_text_line(right_line, right_line_length);
            }
        }
        left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
        right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
    }
}

unsafe fn load_two_inputs(command: *const u8, tokens: *mut *mut u8, left_length: *mut usize, right_length: *mut usize) -> bool {
    if !resolve_command_paths(tokens, 2) {
        write_text(command);
        write_text(b": invalid path\n\0".as_ptr());
        return false;
    }
    let mut rc = load_file(*tokens, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), left_length);
    if rc != 0 {
        print_filesystem_error(command, rc);
        return false;
    }
    rc = load_file(*tokens.add(1), TEXT_BUFFER2.as_mut_ptr(), TEXT_BUFFER2.len(), right_length);
    if rc != 0 {
        print_filesystem_error(command, rc);
        return false;
    }
    true
}

unsafe fn command_comm(tokens: *mut *mut u8, count: usize) {
    if count != 2 {
        write_text(b"Usage: comm FILE1 FILE2\n\0".as_ptr());
        return;
    }
    let mut left_length = 0;
    let mut right_length = 0;
    if !load_two_inputs(b"comm\0".as_ptr(), tokens, &mut left_length, &mut right_length) {
        return;
    }
    let mut left_offset = 0;
    let mut right_offset = 0;
    let mut left_line: *const u8 = ptr::null();
    let mut right_line: *const u8 = ptr::null();
    let mut left_line_length = 0;
    let mut right_line_length = 0;
    let mut left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
    let mut right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
    while left_valid || right_valid {
        let comparison: i32;
        if !left_valid {
            comparison = 1;
        } else if !right_valid {
            comparison = -1;
        } else {
            comparison = compare_slices(left_line, left_line_length, right_line, right_line_length);
        }
        if comparison < 0 {
            write_text_line(left_line, left_line_length);
            left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
        } else if comparison > 0 {
            write_text(b"\t\0".as_ptr());
            write_text_line(right_line, right_line_length);
            right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
        } else {
            write_text(b"\t\t\0".as_ptr());
            write_text_line(left_line, left_line_length);
            left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
            right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
        }
    }
}

unsafe fn line_key(line: *const u8, length: usize, key: *mut *const u8, key_length: *mut usize, rest_offset: *mut usize) -> bool {
    let mut start = 0;
    while start < length && (*line.add(start) == b' ' || *line.add(start) == b'\t') {
        start += 1;
    }
    if start == length {
        return false;
    }
    let mut end = start;
    while end < length && *line.add(end) != b' ' && *line.add(end) != b'\t' {
        end += 1;
    }
    let mut rest = end;
    while rest < length && (*line.add(rest) == b' ' || *line.add(rest) == b'\t') {
        rest += 1;
    }
    *key = line.add(start);
    *key_length = end - start;
    *rest_offset = rest;
    true
}

unsafe fn command_join(tokens: *mut *mut u8, count: usize) {
    if count != 2 {
        write_text(b"Usage: join FILE1 FILE2\n\0".as_ptr());
        return;
    }
    let mut left_length = 0;
    let mut right_length = 0;
    if !load_two_inputs(b"join\0".as_ptr(), tokens, &mut left_length, &mut right_length) {
        return;
    }
    let mut left_offset = 0;
    let mut right_offset = 0;
    let mut left_line: *const u8 = ptr::null();
    let mut right_line: *const u8 = ptr::null();
    let mut left_line_length = 0;
    let mut right_line_length = 0;
    let mut left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
    let mut right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
    while left_valid && right_valid {
        let mut left_key: *const u8 = ptr::null();
        let mut right_key: *const u8 = ptr::null();
        let mut left_key_length = 0;
        let mut right_key_length = 0;
        let mut left_rest = 0;
        let mut right_rest = 0;
        let left_has_key = line_key(left_line, left_line_length, &mut left_key, &mut left_key_length, &mut left_rest);
        let right_has_key = line_key(right_line, right_line_length, &mut right_key, &mut right_key_length, &mut right_rest);
        if !left_has_key {
            left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
            continue;
        }
        if !right_has_key {
            right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
            continue;
        }
        let comparison = compare_slices(left_key, left_key_length, right_key, right_key_length);
        if comparison < 0 {
            left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
        } else if comparison > 0 {
            right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
        } else {
            write_slice(left_key, left_key_length);
            if left_rest < left_line_length {
                write_text(b" \0".as_ptr());
                write_slice(left_line.add(left_rest), left_line_length - left_rest);
            }
            if right_rest < right_line_length {
                write_text(b" \0".as_ptr());
                write_slice(right_line.add(right_rest), right_line_length - right_rest);
            }
            write_text(b"\n\0".as_ptr());
            left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
            right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
        }
    }
}

unsafe fn command_fold(tokens: *mut *mut u8, count: usize) {
    let mut width: u64 = 80;
    let mut index = 0;
    if count != 0 && *(*tokens) == b'-' {
        if !strings_equal(*tokens, 2, b"-w\0".as_ptr()) || count < 2
            || !parse_unsigned_number(*tokens.add(1), &mut width) || width == 0 || width > 4096
        {
            write_text(b"Usage: fold [-w WIDTH] [FILE]\n\0".as_ptr());
            return;
        }
        index = 2;
    }
    if count - index > 1 {
        write_text(b"Usage: fold [-w WIDTH] [FILE]\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let path: *const u8 = if index < count { *tokens.add(index) } else { ptr::null() };
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"fold\0".as_ptr(), rc);
        return;
    }
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        let mut position = 0;
        loop {
            let mut amount = line_length - position;
            if amount > width as usize {
                amount = width as usize;
            }
            write_text_line(line.add(position), amount);
            position += amount;
            if position >= line_length {
                break;
            }
        }
    }
}

unsafe fn command_expand(tokens: *mut *mut u8, count: usize) {
    let mut tab_stop: u64 = 8;
    let mut index = 0;
    if count != 0 && *(*tokens) == b'-' {
        if !strings_equal(*tokens, 2, b"-t\0".as_ptr()) || count < 2
            || !parse_unsigned_number(*tokens.add(1), &mut tab_stop) || tab_stop == 0 || tab_stop > 64
        {
            write_text(b"Usage: expand [-t TABSTOP] [FILE]\n\0".as_ptr());
            return;
        }
        index = 2;
    }
    if count - index > 1 {
        write_text(b"Usage: expand [-t TABSTOP] [FILE]\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let path: *const u8 = if index < count { *tokens.add(index) } else { ptr::null() };
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"expand\0".as_ptr(), rc);
        return;
    }
    let mut column: u64 = 0;
    for i in 0..length {
        let value = TEXT_BUFFER[i];
        if value == b'\t' {
            let spaces = tab_stop - (column % tab_stop);
            for _ in 0..spaces {
                write_character(b' ');
            }
            column += spaces;
        } else {
            write_character(value);
            column = if value == b'\n' { 0 } else { column + 1 };
        }
    }
}

unsafe fn command_tac(tokens: *mut *mut u8, count: usize) {
    if count > 1 {
        write_text(b"Usage: tac [FILE]\n\0".as_ptr());
        return;
    }
    let mut path: *mut u8 = if count == 0 { ptr::null_mut() } else { *tokens };
    if !path.is_null() && !resolve_command_paths(&mut path, 1) {
        write_text(b"tac: invalid path\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"tac\0".as_ptr(), rc);
        return;
    }
    let mut line_count = 0;
    let mut offset = 0;
    let mut line: *const u8 = ptr::null();
    let mut line_length = 0;
    while next_line(TEXT_BUFFER.as_ptr(), length, &mut offset, &mut line, &mut line_length) {
        if line_count >= MAX_LINE_RECORDS {
            write_text(b"tac: too many lines\n\0".as_ptr());
            return;
        }
        LINE_OFFSETS[line_count] = (line as usize) - (TEXT_BUFFER.as_ptr() as usize);
        LINE_LENGTHS[line_count] = line_length;
        line_count += 1;
    }
    while line_count != 0 {
        line_count -= 1;
        write_text_line(TEXT_BUFFER.as_ptr().add(LINE_OFFSETS[line_count]), LINE_LENGTHS[line_count]);
    }
}

unsafe fn command_paste(tokens: *mut *mut u8, count: usize) {
    if count != 2 {
        write_text(b"Usage: paste FILE1 FILE2\n\0".as_ptr());
        return;
    }
    let mut left_length = 0;
    let mut right_length = 0;
    if !load_two_inputs(b"paste\0".as_ptr(), tokens, &mut left_length, &mut right_length) {
        return;
    }
    let mut left_offset = 0;
    let mut right_offset = 0;
    let mut left_line: *const u8 = ptr::null();
    let mut right_line: *const u8 = ptr::null();
    let mut left_line_length = 0;
    let mut right_line_length = 0;
    let mut left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
    let mut right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
    while left_valid || right_valid {
        if left_valid {
            write_slice(left_line, left_line_length);
            left_valid = next_line(TEXT_BUFFER.as_ptr(), left_length, &mut left_offset, &mut left_line, &mut left_line_length);
        }
        if left_valid || right_valid {
            write_character(b'\t');
        }
        if right_valid {
            write_slice(right_line, right_line_length);
            right_valid = next_line(TEXT_BUFFER2.as_ptr(), right_length, &mut right_offset, &mut right_line, &mut right_line_length);
        }
        write_text(b"\n\0".as_ptr());
    }
}

unsafe fn command_unexpand(tokens: *mut *mut u8, count: usize) {
    let mut tab_stop: u64 = 8;
    let mut index = 0;
    if count != 0 && *(*tokens) == b'-' {
        if !strings_equal(*tokens, 2, b"-t\0".as_ptr()) || count < 2
            || !parse_unsigned_number(*tokens.add(1), &mut tab_stop) || tab_stop == 0 || tab_stop > 64
        {
            write_text(b"Usage: unexpand [-t TABSTOP] [FILE]\n\0".as_ptr());
            return;
        }
        index = 2;
    }
    if count - index > 1 {
        write_text(b"Usage: unexpand [-t TABSTOP] [FILE]\n\0".as_ptr());
        return;
    }
    let mut path: *mut u8 = if index < count { *tokens.add(index) } else { ptr::null_mut() };
    if !path.is_null() && !resolve_command_paths(&mut path, 1) {
        write_text(b"unexpand: invalid path\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"unexpand\0".as_ptr(), rc);
        return;
    }
    let mut column: u64 = 0;
    let mut spaces: u64 = 0;
    for i in 0..length {
        let value = TEXT_BUFFER[i];
        if value == b' ' {
            spaces += 1;
            column += 1;
            if column % tab_stop == 0 {
                write_character(b'\t');
                spaces = 0;
            }
            continue;
        }
        for _ in 0..spaces {
            write_character(b' ');
        }
        spaces = 0;
        if value == b'\t' {
            write_character(b'\t');
            column += tab_stop - (column % tab_stop);
        } else {
            write_character(value);
            if value == b'\n' {
                column = 0;
            } else {
                column += 1;
            }
        }
    }
    for _ in 0..spaces {
        write_character(b' ');
    }
}

unsafe fn command_basename(path: *const u8) {
    let mut length = text_length(path);
    while length > 0 && *path.add(length - 1) == b'/' {
        length -= 1;
    }
    if length == 0 {
        write_text(b"/\n\0".as_ptr());
        return;
    }
    let mut start = 0;
    for i in 0..length {
        if *path.add(i) == b'/' {
            start = i + 1;
        }
    }
    write_bytes(path.add(start), length - start);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_dirname(path: *const u8) {
    let mut length = text_length(path);
    while length > 1 && *path.add(length - 1) == b'/' {
        length -= 1;
    }
    let mut last = 0;
    for i in 0..length {
        if *path.add(i) == b'/' {
            last = i;
        }
    }
    if last == 0 {
        write_text(if *path == b'/' { b"/\n\0".as_ptr() } else { b".\n\0".as_ptr() });
        return;
    }
    write_bytes(path, last);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_copy(source: *const u8, destination: *const u8) {
    let rc = copy_file(source, destination);
    if rc != 0 {
        print_filesystem_error(b"cp\0".as_ptr(), rc);
        return;
    }
    write_text(b"copied \0".as_ptr());
    write_text(source);
    write_text(b" -> \0".as_ptr());
    write_text(destination);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_move(source: *const u8, destination: *const u8) {
    let mut rc = copy_file(source, destination);
    if rc != 0 {
        print_filesystem_error(b"mv\0".as_ptr(), rc);
        return;
    }
    rc = fs_unlink(source);
    if rc != 0 {
        print_filesystem_error(b"mv\0".as_ptr(), rc);
        return;
    }
    write_text(b"moved \0".as_ptr());
    write_text(source);
    write_text(b" -> \0".as_ptr());
    write_text(destination);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_mkdir_p(path: *const u8) {
    if !make_directories_recursive(path) {
        write_text(b"mkdir: cannot create path\n\0".as_ptr());
        return;
    }
    write_text(b"created directories \0".as_ptr());
    write_text(path);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_remove_tree(path: *const u8) {
    let rc = remove_tree(path);
    if rc != 0 {
        print_filesystem_error(b"rm\0".as_ptr(), rc);
        return;
    }
    write_text(b"removed \0".as_ptr());
    write_text(path);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_history() {
    for i in 0..HISTORY_COUNT {
        write_unsigned_number((i + 1) as u64);
        write_text(b"  \0".as_ptr());
        write_text(HISTORY_LINES[i].as_ptr());
        write_text(b"\n\0".as_ptr());
    }
}

unsafe fn command_run() {
    let paths: [&[u8]; 7] = [b"/SCHED-A.ELF\0", b"/SCHED-B.ELF\0", b"/FAULT.ELF\0", b"/SCHED-A.ELF\0", b"/SCHED-B.ELF\0", b"/SCHED-A.ELF\0", b"/SCHED-B.ELF\0"];
    let mut pids = [0i64; 7];
    let mut count = 0;
    let mut successful = 0;
    let mut unterminated_path = [b'A'; FS_MAX_PATH];

    if syscall2(SYS_SPAWN, b"/MISSING.ELF\0".as_ptr() as u64, 0) != -3
        || syscall2(SYS_SPAWN, b"/BAD.ELF\0".as_ptr() as u64, 0) != -1
        || syscall2(SYS_SPAWN, b"/EMPTY.ELF\0".as_ptr() as u64, 0) != -1
        || syscall2(SYS_SPAWN, b"/TOOBIG.ELF\0".as_ptr() as u64, 0) != -14
        || syscall2(SYS_SPAWN, b"/\0".as_ptr() as u64, 0) != -4
        || syscall2(SYS_SPAWN, b"/BAD..ELF\0".as_ptr() as u64, 0) != -2
        || syscall2(SYS_SPAWN, unterminated_path.as_mut_ptr() as u64, 0) != -2
        || syscall2(SYS_SPAWN, 0xFFFF_FFFF_8000_0000, 0) != -2
        || syscall2(SYS_WAIT, u64::MAX, 0) != -1
        || syscall2(SYS_GETPID, 1, 0) != -1
        || syscall2(SYS_YIELD, 1, 0) != -1
    {
        write_text(b"Process syscall validation failed.\n\0".as_ptr());
        return;
    }

    let mut limit_seen = false;
    for i in 0..paths.len() {
        let pid = syscall2(SYS_SPAWN, paths[i].as_ptr() as u64, 0);
        if pid <= 0 {
            if pid == PROCESS_ERR_LIMIT {
                limit_seen = true;
            } else {
                write_text(b"Process creation failed: \0".as_ptr());
                write_text(paths[i].as_ptr());
                write_text(b"\n\0".as_ptr());
            }
            continue;
        }
        pids[count] = pid;
        count += 1;
        successful += 1;
        if i == 0 && syscall2(SYS_WAIT, pid as u64, 0xFFFF_FFFF_8000_0000) != -1 {
            write_text(b"Invalid wait buffer check failed.\n\0".as_ptr());
        }
    }

    let limit_result = if limit_seen {
        PROCESS_ERR_LIMIT
    } else {
        syscall2(SYS_SPAWN, paths[0].as_ptr() as u64, 0)
    };
    if successful == 0 || limit_result != PROCESS_ERR_LIMIT {
        write_text(b"Process table exhaustion check failed.\n\0".as_ptr());
    } else {
        write_text(b"Process table limit check passed.\n\0".as_ptr());
    }

    for i in 0..count {
        let mut status: i64 = i64::MIN;
        let waited = syscall2(SYS_WAIT, pids[i] as u64, &mut status as *mut i64 as u64);
        write_text(b"wait pid=\0".as_ptr());
        write_signed_number(pids[i]);
        write_text(b" result=\0".as_ptr());
        write_signed_number(waited);
        write_text(b" status=\0".as_ptr());
        write_signed_number(status);
        write_text(b"\n\0".as_ptr());
        if waited != pids[i] || (if i == 2 { status != -134 } else { status != 0 }) {
            write_text(b"Process exit check failed for pid \0".as_ptr());
            write_unsigned_number(pids[i] as u64);
            write_text(b".\n\0".as_ptr());
        }
    }
    write_text(b"Process tests complete.\n\0".as_ptr());
}

fn civil_from_days(days: i64, year: *mut i64, month: *mut u32, day: *mut u32) {
    unsafe {
        let shifted = days + 719468;
        let era = if shifted >= 0 { shifted } else { shifted - 146096 } / 146097;
        let day_of_era = (shifted - era * 146097) as u64;
        let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
        let calculated_year = year_of_era as i64 + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_prime = (5 * day_of_year + 2) / 153;
        let calculated_day = day_of_year - (153 * month_prime + 2) / 5 + 1;
        let calculated_month = if month_prime < 10 { month_prime + 3 } else { month_prime - 9 };
        *year = calculated_year + if calculated_month <= 2 { 1 } else { 0 };
        *month = calculated_month as u32;
        *day = calculated_day as u32;
    }
}

unsafe fn command_date() {
    let mut info: ClonkTimeInfo = core::mem::zeroed();
    if sys_gettime(&mut info) != 0 {
        write_text(b"date: time syscall failed\n\0".as_ptr());
        return;
    }
    if info.unix_seconds < 0 {
        write_text(b"date: boot timestamp unavailable (\0".as_ptr());
        write_signed_number(info.unix_seconds);
        write_text(b")\n\0".as_ptr());
        return;
    }
    let days = info.unix_seconds / 86400;
    let seconds = info.unix_seconds % 86400;
    let mut year: i64 = 0;
    let mut month: u32 = 0;
    let mut day: u32 = 0;
    civil_from_days(days, &mut year, &mut month, &mut day);
    write_zero_padded_number(year as u64, 4);
    write_character(b'-');
    write_zero_padded_number(month as u64, 2);
    write_character(b'-');
    write_zero_padded_number(day as u64, 2);
    write_character(b' ');
    write_zero_padded_number((seconds / 3600) as u64, 2);
    write_character(b':');
    write_zero_padded_number(((seconds % 3600) / 60) as u64, 2);
    write_character(b':');
    write_zero_padded_number((seconds % 60) as u64, 2);
    write_text(b" UTC\n\0".as_ptr());
}

unsafe fn command_uptime() {
    let mut info: ClonkTimeInfo = core::mem::zeroed();
    if sys_gettime(&mut info) != 0 {
        write_text(b"uptime: time syscall failed\n\0".as_ptr());
        return;
    }
    let rate = if info.tick_rate_hz != 0 { info.tick_rate_hz as u64 } else { 100 };
    let seconds = info.uptime_ticks / rate;
    let days = seconds / 86400;
    let hours = (seconds % 86400) / 3600;
    let minutes = (seconds % 3600) / 60;
    let remaining = seconds % 60;
    write_text(b"up \0".as_ptr());
    write_unsigned_number(days);
    write_text(if days == 1 { b" day, \0".as_ptr() } else { b" days, \0".as_ptr() });
    write_zero_padded_number(hours, 2);
    write_character(b':');
    write_zero_padded_number(minutes, 2);
    write_character(b':');
    write_zero_padded_number(remaining, 2);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_pid() {
    write_text(b"Current PID: \0".as_ptr());
    write_signed_number(sys_getpid());
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_sleep(tokens: *mut *mut u8, count: usize) {
    if count != 1 {
        write_text(b"Usage: sleep SECONDS\n\0".as_ptr());
        return;
    }
    let mut seconds: u64 = 0;
    if !parse_unsigned_number(*tokens, &mut seconds) {
        write_text(b"sleep: invalid duration\n\0".as_ptr());
        return;
    }
    let mut info: ClonkTimeInfo = core::mem::zeroed();
    if sys_gettime(&mut info) != 0 {
        write_text(b"sleep: time syscall failed\n\0".as_ptr());
        return;
    }
    let rate = if info.tick_rate_hz != 0 { info.tick_rate_hz as u64 } else { 100 };
    if seconds > (u64::MAX - info.uptime_ticks) / rate {
        write_text(b"sleep: duration too long\n\0".as_ptr());
        return;
    }
    let target = info.uptime_ticks + seconds * rate;
    while sys_gettime(&mut info) == 0 && info.uptime_ticks < target {
        syscall0(SYS_YIELD);
    }
    if info.uptime_ticks < target {
        write_text(b"sleep: time syscall failed\n\0".as_ptr());
    }
}

unsafe fn write_file_all(descriptor: u64, data: *const u8, length: usize) -> bool {
    let mut written = 0;
    while written < length {
        let mut amount = length - written;
        if amount > FS_MAX_TRANSFER {
            amount = FS_MAX_TRANSFER;
        }
        let rc = fs_write(descriptor, data.add(written), amount);
        if rc <= 0 || rc as u64 > amount as u64 {
            return false;
        }
        written += rc as usize;
    }
    true
}

unsafe fn command_tee(tokens: *mut *mut u8, count: usize) {
    let mut append = false;
    let mut index = 0;
    if count != 0 && *(*tokens) == b'-' {
        if *(*tokens).add(1) != b'a' || *(*tokens).add(2) != 0 {
            write_text(b"Usage: tee [-a] FILE...\n\0".as_ptr());
            return;
        }
        append = true;
        index = 1;
    }
    let files = count - index;
    if files > MAX_COMMAND_PATHS {
        write_text(b"tee: too many files\n\0".as_ptr());
        return;
    }
    if files != 0 && !resolve_command_paths(tokens.add(index), files) {
        write_text(b"tee: invalid path\n\0".as_ptr());
        return;
    }
    let mut descriptors = [0u64; MAX_COMMAND_PATHS];
    let flags = FS_OPEN_WRITE | FS_OPEN_CREATE | if append { FS_OPEN_APPEND } else { FS_OPEN_TRUNCATE };
    for i in 0..files {
        descriptors[i] = 0;
        let descriptor = fs_open(*tokens.add(index + i), flags);
        if descriptor <= 0 {
            for j in 0..i {
                fs_close(descriptors[j]);
            }
            print_filesystem_error(b"tee\0".as_ptr(), descriptor);
            return;
        }
        descriptors[i] = descriptor as u64;
    }
    let mut length = 0;
    let rc = load_stream(ptr::null(), TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        for i in 0..files {
            fs_close(descriptors[i]);
        }
        print_filesystem_error(b"tee\0".as_ptr(), rc);
        return;
    }
    write_slice(TEXT_BUFFER.as_ptr(), length);
    for i in 0..files {
        if !write_file_all(descriptors[i], TEXT_BUFFER.as_ptr(), length) {
            print_filesystem_error(b"tee\0".as_ptr(), FS_ERR_IO);
        }
        fs_close(descriptors[i]);
    }
}

unsafe fn command_hexdump(tokens: *mut *mut u8, count: usize) {
    if count > 1 {
        write_text(b"Usage: hexdump [FILE]\n\0".as_ptr());
        return;
    }
    let mut path: *mut u8 = if count == 1 { *tokens } else { ptr::null_mut() };
    if !path.is_null() && !resolve_command_paths(&mut path, 1) {
        write_text(b"hexdump: invalid path\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"hexdump\0".as_ptr(), rc);
        return;
    }
    let mut offset = 0;
    while offset < length {
        write_hex_number(offset as u64, 8);
        write_text(b"  \0".as_ptr());
        for i in 0..16 {
            if i == 8 {
                write_character(b' ');
            }
            if offset + i < length {
                write_hex_number(TEXT_BUFFER[offset + i] as u64, 2);
            } else {
                write_text(b"  \0".as_ptr());
            }
            write_character(b' ');
        }
        write_character(b'|');
        for i in 0..16 {
            if offset + i >= length {
                break;
            }
            let value = TEXT_BUFFER[offset + i];
            write_character(if value >= 0x20 && value <= 0x7E { value } else { b'.' });
        }
        write_text(b"|\n\0".as_ptr());
        offset += 16;
    }
    write_hex_number(length as u64, 8);
    write_text(b"\n\0".as_ptr());
}

unsafe fn write_od_character(value: u8) {
    match value {
        b'\n' => { write_text(b" \\n\0".as_ptr()); }
        b'\t' => { write_text(b" \\t\0".as_ptr()); }
        b'\r' => { write_text(b" \\r\0".as_ptr()); }
        0 => { write_text(b" \\0\0".as_ptr()); }
        v if v >= 0x20 && v <= 0x7E => {
            write_character(b' ');
            write_character(b' ');
            write_character(v);
        }
        _ => {
            write_character(b' ');
            write_octal_number(value as u64, 3);
        }
    }
}

unsafe fn command_od(tokens: *mut *mut u8, count: usize) {
    let mut characters = false;
    let mut index = 0;
    while index < count && *(*tokens.add(index)) == b'-' && *(*tokens.add(index)).add(1) != 0 {
        let tok = *tokens.add(index);
        let mut i = 1;
        while *tok.add(i) != 0 {
            if *tok.add(i) == b'c' {
                characters = true;
            } else {
                write_text(b"Usage: od [-c] [FILE]\n\0".as_ptr());
                return;
            }
            i += 1;
        }
        index += 1;
    }
    if index + 1 < count {
        write_text(b"Usage: od [-c] [FILE]\n\0".as_ptr());
        return;
    }
    let mut path: *mut u8 = if index < count { *tokens.add(index) } else { ptr::null_mut() };
    if !path.is_null() && !resolve_command_paths(&mut path, 1) {
        write_text(b"od: invalid path\n\0".as_ptr());
        return;
    }
    let mut length = 0;
    let rc = load_stream(path, TEXT_BUFFER.as_mut_ptr(), TEXT_BUFFER.len(), &mut length);
    if rc != 0 {
        print_filesystem_error(b"od\0".as_ptr(), rc);
        return;
    }
    let mut offset = 0;
    while offset < length {
        write_octal_number(offset as u64, 7);
        for i in 0..16 {
            if offset + i >= length {
                break;
            }
            let value = TEXT_BUFFER[offset + i];
            if characters {
                write_od_character(value);
            } else {
                write_character(b' ');
                write_octal_number(value as u64, 3);
            }
        }
        write_text(b"\n\0".as_ptr());
        offset += 16;
    }
    write_octal_number(length as u64, 7);
    write_text(b"\n\0".as_ptr());
}

unsafe fn command_realpath(tokens: *mut *mut u8, count: usize) {
    if count == 0 {
        write_text(b"Usage: realpath PATH...\n\0".as_ptr());
        return;
    }
    for i in 0..count {
        let mut resolved = [0u8; FS_MAX_PATH];
        if !resolve_shell_path(*tokens.add(i), resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"realpath: invalid path: \0".as_ptr());
            write_text(*tokens.add(i));
            write_text(b"\n\0".as_ptr());
            continue;
        }
        let descriptor = fs_open(resolved.as_ptr(), FS_OPEN_READ);
        if descriptor <= 0 {
            print_filesystem_error(b"realpath\0".as_ptr(), descriptor);
            continue;
        }
        fs_close(descriptor as u64);
        write_text(resolved.as_ptr());
        write_text(b"\n\0".as_ptr());
    }
}

unsafe fn command_unlink(tokens: *mut *mut u8, count: usize) {
    if count != 1 {
        write_text(b"Usage: unlink FILE\n\0".as_ptr());
        return;
    }
    let mut path = *tokens;
    if !resolve_command_paths(&mut path, 1) {
        write_text(b"unlink: invalid path\n\0".as_ptr());
        return;
    }
    let rc = fs_unlink(path);
    if rc != 0 {
        print_filesystem_error(b"unlink\0".as_ptr(), rc);
    }
}

unsafe fn process_state_text(state: u32) -> *const u8 {
    match state {
        PROC_STATE_READY => b"ready\0".as_ptr(),
        PROC_STATE_RUNNING => b"running\0".as_ptr(),
        PROC_STATE_BLOCKED => b"blocked\0".as_ptr(),
        PROC_STATE_ZOMBIE => b"zombie\0".as_ptr(),
        _ => b"unknown\0".as_ptr(),
    }
}

unsafe fn command_ps() {
    let mut entries: [ClonkProcessInfo; PROCESS_INFO_LIMIT] = core::mem::zeroed();
    let count = sys_getprocs(entries.as_mut_ptr(), PROCESS_INFO_LIMIT);
    if count < 0 {
        write_text(b"ps: could not read the process table\n\0".as_ptr());
        return;
    }
    write_text(b"PID  PPID STATE   TTY STATUS\n\0".as_ptr());
    for i in 0..count as usize {
        write_padded_number(entries[i].pid, 4);
        write_text(b" \0".as_ptr());
        write_padded_number(entries[i].parent_pid, 4);
        write_text(b" \0".as_ptr());
        write_text(process_state_text(entries[i].state));
        write_text(b" \0".as_ptr());
        write_unsigned_number(entries[i].tty as u64);
        write_text(b" \0".as_ptr());
        if entries[i].state == PROC_STATE_ZOMBIE {
            write_signed_number(entries[i].exit_status);
        } else {
            write_text(b"-\0".as_ptr());
        }
        write_text(b"\n\0".as_ptr());
    }
}

unsafe fn command_kill(tokens: *mut *mut u8, count: usize) {
    if count == 0 || count > 2 {
        write_text(b"Usage: kill PID [SIGNAL]\n\0".as_ptr());
        return;
    }
    let mut pid: u64 = 0;
    let mut signal: u64 = SIG_TERM;
    if !parse_unsigned_number(*tokens, &mut pid) || pid == 0 {
        write_text(b"kill: invalid pid\n\0".as_ptr());
        return;
    }
    if count == 2 && (!parse_unsigned_number(*tokens.add(1), &mut signal) || signal == 0 || signal > 31) {
        write_text(b"kill: invalid signal\n\0".as_ptr());
        return;
    }
    let rc = sys_kill(pid, signal);
    if rc != 0 {
        write_text(b"kill: \0".as_ptr());
        if rc == PROCESS_ERR_NOT_FOUND {
            write_text(b"no such process\n\0".as_ptr());
        } else {
            write_text(b"invalid process or unsupported operation\n\0".as_ptr());
        }
    }
}

unsafe fn command_wait(tokens: *mut *mut u8, count: usize) {
    if count != 1 {
        write_text(b"Usage: wait PID\n\0".as_ptr());
        return;
    }
    let mut pid: u64 = 0;
    if !parse_unsigned_number(*tokens, &mut pid) {
        write_text(b"wait: invalid PID\n\0".as_ptr());
        return;
    }
    let mut status: i64 = 0;
    let waited = syscall2(SYS_WAIT, pid, &mut status as *mut i64 as u64);
    if waited != pid as i64 {
        write_text(b"wait: no such process\n\0".as_ptr());
        return;
    }
    write_text(b"Process \0".as_ptr());
    write_signed_number(pid as i64);
    write_text(b" exited with status \0".as_ptr());
    write_signed_number(status);
    write_text(b".\n\0".as_ptr());
}

fn test_strings_equal(left: *const u8, right: *const u8) -> bool {
    unsafe { strings_equal(left, text_length(left), right) }
}

unsafe fn test_path_kind(path: *const u8) -> i32 {
    let mut resolved = [0u8; FS_MAX_PATH];
    if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
        return FS_ERR_PATH as i32;
    }
    let descriptor = fs_open(resolved.as_ptr(), FS_OPEN_READ);
    if descriptor <= 0 {
        return descriptor as i32;
    }
    let mut entry: ClonkFsDirent = core::mem::zeroed();
    let rc = fs_readdir(descriptor as u64, &mut entry);
    fs_close(descriptor as u64);
    if rc < 0 {
        return if rc == FS_ERR_NOT_DIRECTORY { 0 } else { rc as i32 };
    }
    1
}

unsafe fn evaluate_test_expression(args: &[*const u8]) -> bool {
    let count = args.len();
    if count == 0 {
        return false;
    }
    if test_strings_equal(args[0], b"!\0".as_ptr()) {
        return !evaluate_test_expression(&args[1..]);
    }
    if count == 1 {
        return *args[0] != 0;
    }
    if count == 2 {
        let op = args[0];
        if test_strings_equal(op, b"-e\0".as_ptr()) { return test_path_kind(args[1]) >= 0; }
        if test_strings_equal(op, b"-f\0".as_ptr()) { return test_path_kind(args[1]) == 0; }
        if test_strings_equal(op, b"-d\0".as_ptr()) { return test_path_kind(args[1]) == 1; }
        if test_strings_equal(op, b"-z\0".as_ptr()) { return *args[1] == 0; }
        if test_strings_equal(op, b"-n\0".as_ptr()) { return *args[1] != 0; }
        return false;
    }
    if count == 3 {
        let left = args[0];
        let op = args[1];
        let right = args[2];
        if test_strings_equal(op, b"=\0".as_ptr()) || test_strings_equal(op, b"==\0".as_ptr()) {
            return test_strings_equal(left, right);
        }
        if test_strings_equal(op, b"!=\0".as_ptr()) {
            return !test_strings_equal(left, right);
        }
        let mut left_value: i64 = 0;
        let mut right_value: i64 = 0;
        if !parse_signed_number(left, &mut left_value) || !parse_signed_number(right, &mut right_value) {
            return false;
        }
        if test_strings_equal(op, b"-eq\0".as_ptr()) { return left_value == right_value; }
        if test_strings_equal(op, b"-ne\0".as_ptr()) { return left_value != right_value; }
        if test_strings_equal(op, b"-lt\0".as_ptr()) { return left_value < right_value; }
        if test_strings_equal(op, b"-le\0".as_ptr()) { return left_value <= right_value; }
        if test_strings_equal(op, b"-gt\0".as_ptr()) { return left_value > right_value; }
        if test_strings_equal(op, b"-ge\0".as_ptr()) { return left_value >= right_value; }
        return false;
    }
    false
}

unsafe fn command_test(bracket: bool, args: &[*const u8]) {
    let mut args = args;
    if bracket {
        if args.is_empty() || !test_strings_equal(args[args.len() - 1], b"]\0".as_ptr()) {
            write_text(b"[: missing closing ]\n\0".as_ptr());
            COMMAND_STATUS = 1;
            return;
        }
        args = &args[..args.len() - 1];
    }
    COMMAND_STATUS = if evaluate_test_expression(args) { 0 } else { 1 };
}

// ---- stage dispatch ----

unsafe fn run_stage(mut line: *mut u8) {
    COMMAND_STATUS = 0;
    let mut input_path: *const u8 = ptr::null();
    let mut output_path: *const u8 = ptr::null();
    let mut append = false;
    if !parse_stage_redirections(line, &mut input_path, &mut output_path, &mut append) {
        COMMAND_STATUS = 1;
        write_text(b"redirection: invalid syntax\n\0".as_ptr());
        return;
    }
    if !input_path.is_null() && !apply_input_redirection(input_path) {
        return;
    }
    if !output_path.is_null() && !apply_output_redirection(output_path, append) {
        return;
    }
    while *line == b' ' || *line == b'\t' {
        line = line.add(1);
    }
    if *line == 0 {
        return;
    }
    let mut command = line;
    let mut command_length = 0;
    while *line.add(command_length) != 0 && *line.add(command_length) != b' ' && *line.add(command_length) != b'\t' {
        command_length += 1;
    }
    let mut arguments = line.add(command_length);
    while *arguments == b' ' || *arguments == b'\t' {
        arguments = arguments.add(1);
    }
    let cmd_eq = |s: &[u8]| strings_equal(command, command_length, s.as_ptr());
    let tokens = COMMAND_TOKENS.as_mut_ptr();
    let mut count: usize = 0;

    if cmd_eq(b"help\0") {
        print_help();
    } else if cmd_eq(b"panic\0") {
        syscall2(SYS_PANIC, b"Testing kernel panic from shell\0".as_ptr() as u64, 0);
    } else if cmd_eq(b"echo\0") {
        let no_newline = *arguments == b'-' && *arguments.add(1) == b'n'
            && (*arguments.add(2) == 0 || *arguments.add(2) == b' ' || *arguments.add(2) == b'\t');
        if no_newline {
            arguments = arguments.add(2);
            while *arguments == b' ' || *arguments == b'\t' {
                arguments = arguments.add(1);
            }
        }
        let mut substituted = [0u8; FS_MAX_PATH];
        shvar_substitute(arguments, substituted.as_mut_ptr(), substituted.len());
        write_text(substituted.as_ptr());
        if !no_newline {
            write_text(b"\n\0".as_ptr());
        }
    } else if cmd_eq(b"ls\0") {
        let mut cursor = arguments;
        let mut path = next_token(&mut cursor);
        let mut substituted = [0u8; FS_MAX_PATH];
        shvar_substitute(path, substituted.as_mut_ptr(), substituted.len());
        let mut resolved = [0u8; FS_MAX_PATH];
        if substituted[0] != 0 && *cursor != 0 {
            write_text(b"Usage: ls [PATH]\n\0".as_ptr());
        } else if substituted[0] == 0 {
            let mut cwd = [0u8; FS_MAX_PATH];
            if sys_getcwd(cwd.as_mut_ptr(), cwd.len()) == 0 {
                path = cwd.as_mut_ptr();
            } else {
                path = b"/\0".as_ptr() as *mut u8;
            }
            command_ls(if path.is_null() { b"/\0".as_ptr() } else { path });
        } else if !resolve_shell_path(substituted.as_ptr(), resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"ls: invalid path\n\0".as_ptr());
        } else {
            command_ls(resolved.as_ptr());
        }
    } else if cmd_eq(b"cd\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        if *cursor != 0 {
            write_text(b"Usage: cd [PATH]\n\0".as_ptr());
        } else {
            let mut expanded = [0u8; MAX_VAR_VALUE];
            shvar_substitute(path, expanded.as_mut_ptr(), expanded.len());
            command_cd(if expanded[0] == 0 { b"/\0".as_ptr() } else { expanded.as_ptr() });
        }
    } else if cmd_eq(b"set\0") || cmd_eq(b"export\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"set: too many arguments\n\0".as_ptr());
            COMMAND_STATUS = 1;
        } else if count == 0 {
            for i in 0..SHELL_VAR_COUNT as usize {
                write_text(SHELL_VAR_NAMES[i].as_ptr());
                write_text(b"=\0".as_ptr());
                write_text(SHELL_VAR_VALUES[i].as_ptr());
                write_text(b"\n\0".as_ptr());
            }
        } else if count == 1 {
            let mut value: *const u8 = ptr::null();
            for i in 0..SHELL_VAR_COUNT as usize {
                if shell_strings_equal(SHELL_VAR_NAMES[i].as_ptr(), *tokens) {
                    value = SHELL_VAR_VALUES[i].as_ptr();
                    break;
                }
            }
            if value.is_null() {
                write_text(b"set: not set: \0".as_ptr());
                write_text(*tokens);
                write_text(b"\n\0".as_ptr());
                COMMAND_STATUS = 1;
            } else {
                write_text(*tokens);
                write_text(b"=\0".as_ptr());
                write_text(value);
                write_text(b"\n\0".as_ptr());
            }
        } else {
            let mut joined = [0u8; MAX_VAR_VALUE];
            let mut used = 0;
            let mut overflow = false;
            for i in 1..count {
                if i != 1 {
                    if used + 1 >= joined.len() {
                        overflow = true;
                        break;
                    }
                    joined[used] = b' ';
                    used += 1;
                }
                let len = text_length(*tokens.add(i));
                if used + len + 1 > joined.len() {
                    overflow = true;
                    break;
                }
                for k in 0..len {
                    joined[used] = *(*tokens.add(i)).add(k);
                    used += 1;
                }
            }
            if overflow {
                write_text(b"set: value is too long\n\0".as_ptr());
                COMMAND_STATUS = 1;
            } else {
                joined[used] = 0;
                let mut expanded = [0u8; MAX_VAR_VALUE];
                shvar_substitute(joined.as_ptr(), expanded.as_mut_ptr(), expanded.len());
                if !shell_var_set(*tokens, expanded.as_ptr()) {
                    write_text(b"set: invalid name or too many variables\n\0".as_ptr());
                    COMMAND_STATUS = 1;
                }
            }
        }
    } else if cmd_eq(b"unset\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count != 1 {
            write_text(b"Usage: unset NAME\n\0".as_ptr());
            COMMAND_STATUS = 1;
        } else {
            shell_var_unset(*tokens);
        }
    } else if cmd_eq(b"pwd\0") && *arguments == 0 {
        command_pwd();
    } else if cmd_eq(b"printf\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count == 0 {
            write_text(b"Usage: printf FORMAT [ARGUMENT...]\n\0".as_ptr());
        } else {
            command_printf(tokens, count);
        }
    } else if cmd_eq(b"uname\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count > 1 {
            write_text(b"Usage: uname [-s|-n|-r|-m|-a]\n\0".as_ptr());
        } else {
            command_uname(if count == 0 { ptr::null() } else { *tokens });
        }
    } else if cmd_eq(b"seq\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: seq [START [INCREMENT]] END\n\0".as_ptr());
        } else {
            command_seq(tokens, count);
        }
    } else if cmd_eq(b"factor\0") || cmd_eq(b"expr\0") {
        count = 0;
        let factor = cmd_eq(b"factor\0");
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(if factor { b"Usage: factor NUMBER...\n\0".as_ptr() } else { b"Usage: expr LENGTH STRING | expr A OP B\n\0".as_ptr() });
        } else if factor {
            command_factor(tokens, count);
        } else {
            command_expr(tokens, count);
        }
    } else if cmd_eq(b"history\0") && *arguments == 0 {
        command_history();
    } else if cmd_eq(b"ps\0") && *arguments == 0 {
        command_ps();
    } else if cmd_eq(b"pid\0") && *arguments == 0 {
        command_pid();
    } else if cmd_eq(b"date\0") && *arguments == 0 {
        command_date();
    } else if cmd_eq(b"uptime\0") && *arguments == 0 {
        command_uptime();
    } else if cmd_eq(b"sleep\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: sleep SECONDS\n\0".as_ptr());
        } else {
            command_sleep(tokens, count);
        }
    } else if cmd_eq(b"tee\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: tee [-a] FILE...\n\0".as_ptr());
        } else {
            command_tee(tokens, count);
        }
    } else if cmd_eq(b"hexdump\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: hexdump [FILE]\n\0".as_ptr());
        } else {
            command_hexdump(tokens, count);
        }
    } else if cmd_eq(b"od\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: od [-c] [FILE]\n\0".as_ptr());
        } else {
            command_od(tokens, count);
        }
    } else if cmd_eq(b"comm\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: comm FILE1 FILE2\n\0".as_ptr());
        } else {
            command_comm(tokens, count);
        }
    } else if cmd_eq(b"join\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: join FILE1 FILE2\n\0".as_ptr());
        } else {
            command_join(tokens, count);
        }
    } else if cmd_eq(b"fold\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: fold [-w WIDTH] [FILE]\n\0".as_ptr());
        } else {
            command_fold(tokens, count);
        }
    } else if cmd_eq(b"expand\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: expand [-t TABSTOP] [FILE]\n\0".as_ptr());
        } else {
            command_expand(tokens, count);
        }
    } else if cmd_eq(b"tac\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: tac [FILE]\n\0".as_ptr());
        } else {
            command_tac(tokens, count);
        }
    } else if cmd_eq(b"paste\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: paste FILE1 FILE2\n\0".as_ptr());
        } else {
            command_paste(tokens, count);
        }
    } else if cmd_eq(b"unexpand\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: unexpand [-t TABSTOP] [FILE]\n\0".as_ptr());
        } else {
            command_unexpand(tokens, count);
        }
    } else if cmd_eq(b"kill\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count == 0 || count > 2 {
            write_text(b"Usage: kill PID [SIGNAL]\n\0".as_ptr());
        } else {
            command_kill(tokens, count);
        }
    } else if cmd_eq(b"wait\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count != 1 {
            write_text(b"Usage: wait PID\n\0".as_ptr());
        } else {
            command_wait(tokens, count);
        }
    } else if cmd_eq(b"basename\0") || cmd_eq(b"dirname\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count != 1 {
            write_text(b"Usage: \0".as_ptr());
            write_text(if cmd_eq(b"basename\0") { b"basename PATH\n\0".as_ptr() } else { b"dirname PATH\n\0".as_ptr() });
        } else if cmd_eq(b"basename\0") {
            command_basename(*tokens);
        } else {
            command_dirname(*tokens);
        }
    } else if cmd_eq(b"realpath\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: realpath PATH...\n\0".as_ptr());
        } else {
            command_realpath(tokens, count);
        }
    } else if cmd_eq(b"cat\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"cat: too many files\n\0".as_ptr());
        } else {
            command_cat_files(tokens, count);
        }
    } else if cmd_eq(b"wc\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: wc [-lwc] FILE...\n\0".as_ptr());
        } else {
            command_wc(tokens, count);
        }
    } else if cmd_eq(b"head\0") || cmd_eq(b"tail\0") {
        count = 0;
        let tail = cmd_eq(b"tail\0");
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(if tail { b"Usage: tail [-n COUNT] FILE\n\0".as_ptr() } else { b"Usage: head [-n COUNT] FILE\n\0".as_ptr() });
        } else {
            command_head_tail(tokens, count, tail);
        }
    } else if cmd_eq(b"grep\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: grep [-i] PATTERN FILE...\n\0".as_ptr());
        } else {
            command_grep(tokens, count);
        }
    } else if cmd_eq(b"sort\0") || cmd_eq(b"uniq\0") || cmd_eq(b"rev\0") || cmd_eq(b"nl\0") || cmd_eq(b"strings\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Too many arguments.\n\0".as_ptr());
        } else if cmd_eq(b"sort\0") {
            command_sort(tokens, count);
        } else if cmd_eq(b"uniq\0") {
            command_uniq(tokens, count);
        } else if cmd_eq(b"rev\0") {
            command_rev(tokens, count);
        } else if cmd_eq(b"nl\0") {
            command_nl(tokens, count);
        } else {
            command_strings(tokens, count);
        }
    } else if cmd_eq(b"tr\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: tr SET1 SET2 FILE\n\0".as_ptr());
        } else {
            command_tr(tokens, count);
        }
    } else if cmd_eq(b"cut\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: cut -d DELIM -f FIELD FILE\n\0".as_ptr());
        } else {
            command_cut(tokens, count);
        }
    } else if cmd_eq(b"diff\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: diff FILE1 FILE2\n\0".as_ptr());
        } else {
            command_diff(tokens, count);
        }
    } else if cmd_eq(b"cp\0") || cmd_eq(b"mv\0") {
        count = 0;
        let name: *const u8 = if cmd_eq(b"cp\0") { b"cp\0".as_ptr() } else { b"mv\0".as_ptr() };
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) || count != 2 {
            write_text(b"Usage: \0".as_ptr());
            write_text(name);
            write_text(b" SOURCE DEST\n\0".as_ptr());
        } else if !resolve_command_paths(tokens, 2) {
            print_filesystem_error(name, FS_ERR_PATH);
        } else if strings_equal(name, 2, b"cp\0".as_ptr()) {
            command_copy(*tokens, *tokens.add(1));
        } else {
            command_move(*tokens, *tokens.add(1));
        }
    } else if cmd_eq(b"mkdir\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        let mut resolved = [0u8; FS_MAX_PATH];
        if path.is_null() {
            write_text(b"Usage: mkdir [-p] PATH\n\0".as_ptr());
        } else if strings_equal(path, 2, b"-p\0".as_ptr()) {
            let target = next_token(&mut cursor);
            if target.is_null() || *cursor != 0 {
                write_text(b"Usage: mkdir -p PATH\n\0".as_ptr());
            } else if !resolve_shell_path(target, resolved.as_mut_ptr(), resolved.len()) {
                write_text(b"mkdir: invalid path\n\0".as_ptr());
            } else {
                command_mkdir_p(resolved.as_ptr());
            }
        } else if *cursor != 0 {
            write_text(b"Usage: mkdir [-p] PATH\n\0".as_ptr());
        } else if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"mkdir: invalid path\n\0".as_ptr());
        } else {
            command_mkdir(resolved.as_ptr());
        }
    } else if cmd_eq(b"rm\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        let mut resolved = [0u8; FS_MAX_PATH];
        let recursive = !path.is_null()
            && (strings_equal(path, 2, b"-r\0".as_ptr())
                || strings_equal(path, 3, b"-rf\0".as_ptr())
                || strings_equal(path, 3, b"-fr\0".as_ptr()));
        if path.is_null() {
            write_text(b"Usage: rm [-r] PATH\n\0".as_ptr());
        } else if recursive {
            let target = next_token(&mut cursor);
            if target.is_null() || *cursor != 0 {
                write_text(b"Usage: rm -r PATH\n\0".as_ptr());
            } else if !resolve_shell_path(target, resolved.as_mut_ptr(), resolved.len()) {
                write_text(b"rm: invalid path\n\0".as_ptr());
            } else {
                command_remove_tree(resolved.as_ptr());
            }
        } else if *cursor != 0 {
            write_text(b"Usage: rm [-r] PATH\n\0".as_ptr());
        } else if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"rm: invalid path\n\0".as_ptr());
        } else {
            command_rm(resolved.as_ptr());
        }
    } else if cmd_eq(b"unlink\0") {
        count = 0;
        if !collect_tokens(arguments, tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"Usage: unlink FILE\n\0".as_ptr());
        } else {
            command_unlink(tokens, count);
        }
    } else if cmd_eq(b"touch\0") || cmd_eq(b"rmdir\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        let mut resolved = [0u8; FS_MAX_PATH];
        if path.is_null() || *cursor != 0 {
            write_text(b"Usage: command PATH\n\0".as_ptr());
        } else if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"invalid path\n\0".as_ptr());
        } else if cmd_eq(b"touch\0") {
            command_touch(resolved.as_ptr());
        } else {
            command_rmdir(resolved.as_ptr());
        }
    } else if cmd_eq(b"write\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        let mut resolved = [0u8; FS_MAX_PATH];
        if path.is_null() || *cursor == 0 {
            write_text(b"Usage: write PATH TEXT\n\0".as_ptr());
        } else if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"write: invalid path\n\0".as_ptr());
        } else {
            command_write(resolved.as_ptr(), cursor);
        }
    } else if cmd_eq(b"exec\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        let mut resolved = [0u8; FS_MAX_PATH];
        if path.is_null() {
            COMMAND_STATUS = 1;
            write_text(b"Usage: exec PATH [ARG...]\n\0".as_ptr());
        } else if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
            COMMAND_STATUS = 1;
            write_text(b"exec: invalid path\n\0".as_ptr());
        } else {
            let mut argv = [0u64; SPAWN_MAX_ARGC + 1];
            let mut argc = 0;
            let mut too_many = false;
            argv[argc] = resolved.as_ptr() as u64;
            argc += 1;
            loop {
                let arg = next_token(&mut cursor);
                if arg.is_null() {
                    break;
                }
                if argc == SPAWN_MAX_ARGC {
                    too_many = true;
                    break;
                }
                argv[argc] = arg as u64;
                argc += 1;
            }
            if too_many {
                COMMAND_STATUS = 1;
                write_text(b"exec: too many arguments\n\0".as_ptr());
            } else {
                command_exec(resolved.as_ptr(), argv.as_ptr(), argc as u64);
            }
        }
    } else if cmd_eq(b"spawn\0") {
        let mut cursor = arguments;
        let path = next_token(&mut cursor);
        let mut resolved = [0u8; FS_MAX_PATH];
        if path.is_null() {
            write_text(b"Usage: spawn PATH [ARG...]\n\0".as_ptr());
        } else if !resolve_shell_path(path, resolved.as_mut_ptr(), resolved.len()) {
            write_text(b"spawn: invalid path\n\0".as_ptr());
        } else {
            let mut argv = [0u64; SPAWN_MAX_ARGC + 1];
            let mut argc = 0;
            let mut too_many = false;
            argv[argc] = resolved.as_ptr() as u64;
            argc += 1;
            loop {
                let arg = next_token(&mut cursor);
                if arg.is_null() {
                    break;
                }
                if argc == SPAWN_MAX_ARGC {
                    too_many = true;
                    break;
                }
                argv[argc] = arg as u64;
                argc += 1;
            }
            if too_many {
                write_text(b"spawn: too many arguments\n\0".as_ptr());
            } else {
                command_spawn(resolved.as_ptr(), argv.as_ptr(), argc as u64);
            }
        }
    } else if cmd_eq(b"run\0") && *arguments == 0 {
        command_run();
    } else if cmd_eq(b"clear\0") && *arguments == 0 {
        syscall0(SYS_CLEAR);
    } else if cmd_eq(b"version\0") && *arguments == 0 {
        write_text(b"Clonk v0.1.1 (x86_64 Long Mode Bare-Metal)\n\0".as_ptr());
    } else if cmd_eq(b"exit\0") && *arguments == 0 {
        syscall0(SYS_EXIT);
    } else if cmd_eq(b"true\0") && *arguments == 0 {
        COMMAND_STATUS = 0;
    } else if cmd_eq(b"false\0") && *arguments == 0 {
        COMMAND_STATUS = 1;
    } else if cmd_eq(b"test\0") || cmd_eq(b"[\0") {
        count = 0;
        let mut expanded_args = [0u8; INPUT_BUFFER_SIZE];
        shvar_substitute(arguments, expanded_args.as_mut_ptr(), expanded_args.len());
        if !collect_tokens(expanded_args.as_mut_ptr(), tokens, MAX_COMMAND_TOKENS, &mut count) {
            write_text(b"test: too many arguments\n\0".as_ptr());
            COMMAND_STATUS = 1;
        } else {
            let mut argvec = [ptr::null::<u8>(); MAX_COMMAND_TOKENS];
            for i in 0..count {
                argvec[i] = *tokens.add(i);
            }
            command_test(cmd_eq(b"[\0"), &argvec[..count]);
        }
    } else if cmd_eq(b"clear\0") || cmd_eq(b"version\0") || cmd_eq(b"run\0") || cmd_eq(b"exit\0")
        || cmd_eq(b"pwd\0") || cmd_eq(b"ps\0") || cmd_eq(b"date\0") || cmd_eq(b"uptime\0")
        || cmd_eq(b"true\0") || cmd_eq(b"false\0")
    {
        COMMAND_STATUS = 1;
        write_text(b"Usage: command takes no arguments.\n\0".as_ptr());
    } else {
        COMMAND_STATUS = 1;
        write_text(b"Command not found: \0".as_ptr());
        write_text(line);
        write_text(b"\n\0".as_ptr());
    }
}

// ---- pipelines ----

unsafe fn split_pipeline(line: *mut u8, stages: *mut *mut u8, capacity: usize, count: *mut usize) -> bool {
    let mut total = 0;
    let mut cursor = line;
    loop {
        if total == capacity {
            return false;
        }
        *stages.add(total) = cursor;
        total += 1;
        while *cursor != 0 && *cursor != b'|' {
            cursor = cursor.add(1);
        }
        if *cursor == b'|' {
            *cursor = 0;
            cursor = cursor.add(1);
            continue;
        }
        break;
    }
    *count = total;
    true
}

unsafe fn execute_pipeline(line: *mut u8) {
    let mut stages = [ptr::null_mut::<u8>(); MAX_PIPELINE_STAGES];
    let mut count = 0;
    let mut saved_input: u64 = 0;
    let mut saved_output: u64 = 0;
    let mut pending_input: u64 = 0;
    let mut saved = false;

    if !split_pipeline(line, stages.as_mut_ptr(), MAX_PIPELINE_STAGES, &mut count) {
        COMMAND_STATUS = 1;
        write_text(b"Too many pipeline stages.\n\0".as_ptr());
        return;
    }
    for i in 0..count {
        let mut stage = stages[i];
        while *stage == b' ' || *stage == b'\t' {
            stage = stage.add(1);
        }
        if *stage == 0 {
            COMMAND_STATUS = 1;
            write_text(b"Empty pipeline stage.\n\0".as_ptr());
            return;
        }
    }

    if !save_standard_descriptors(&mut saved_input, &mut saved_output) {
        COMMAND_STATUS = 1;
        write_text(b"Could not save standard descriptors.\n\0".as_ptr());
        return;
    }
    saved = true;

    let mut i = 0;
    let mut cleanup = false;
    while i < count {
        fd_dup2(saved_input, FD_STDIN);
        fd_dup2(saved_output, FD_STDOUT);

        if pending_input != 0 {
            if fd_dup2(pending_input, FD_STDIN) != FD_STDIN as i64 {
                COMMAND_STATUS = 1;
                write_text(b"pipeline: could not attach input\n\0".as_ptr());
                cleanup = true;
                break;
            }
            fs_close(pending_input);
            pending_input = 0;
        }

        if i + 1 < count {
            let mut pipe_fds = [0u64; 2];
            if fd_pipe(pipe_fds.as_mut_ptr()) != 0 {
                COMMAND_STATUS = 1;
                write_text(b"pipeline: could not create pipe\n\0".as_ptr());
                cleanup = true;
                break;
            }
            if fd_dup2(pipe_fds[1], FD_STDOUT) != FD_STDOUT as i64 {
                fs_close(pipe_fds[0]);
                fs_close(pipe_fds[1]);
                COMMAND_STATUS = 1;
                write_text(b"pipeline: could not attach output\n\0".as_ptr());
                cleanup = true;
                break;
            }
            fs_close(pipe_fds[1]);
            pending_input = pipe_fds[0];
        }

        run_stage(stages[i]);
        i += 1;
    }
    let _ = cleanup;

    if pending_input != 0 {
        fs_close(pending_input);
    }
    if saved {
        restore_standard_descriptors(saved_input, saved_output);
    }
}

// ---- control statements ----

unsafe fn split_control_statements(text: *mut u8, statements: *mut *mut u8, capacity: usize) -> usize {
    let mut cursor = text;
    while *cursor != 0 {
        if *cursor == b'\n' {
            *cursor = b';';
        }
        cursor = cursor.add(1);
    }
    let mut count = 0;
    let mut cursor = text;
    loop {
        while *cursor == b';' || *cursor == b' ' || *cursor == b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor == 0 {
            break;
        }
        if count == capacity {
            return capacity + 1;
        }
        *statements.add(count) = cursor;
        count += 1;
        while *cursor != 0 && *cursor != b';' {
            cursor = cursor.add(1);
        }
        if *cursor == b';' {
            *cursor = 0;
            cursor = cursor.add(1);
        }
    }
    count
}

unsafe fn control_keyword_length(text: *const u8) -> usize {
    let words: [&[u8]; 9] = [b"if\0", b"then\0", b"else\0", b"elif\0", b"fi\0", b"while\0", b"do\0", b"done\0", b"for\0"];
    for w in words.iter() {
        let length = text_length(w.as_ptr());
        let mut j = 0;
        while j < length && *text.add(j) == w[j] {
            j += 1;
        }
        if j == length {
            let nc = *text.add(length);
            if nc == 0 || nc == b' ' || nc == b'\t' || nc == b';' || nc == b'\n' {
                return length;
            }
        }
    }
    0
}

unsafe fn control_word_is(text: *const u8, word: *const u8) -> bool {
    word_at_start(text, word, ptr::null_mut())
}

unsafe fn normalize_control_statements(input: *mut *mut u8, count: usize, output: *mut *mut u8, capacity: usize) -> usize {
    let mut out_count = 0;
    for i in 0..count {
        let mut statement = *input.add(i);
        loop {
            let keyword = control_keyword_length(statement);
            if keyword == 0 || *statement.add(keyword) == 0 {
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
            while *statement == b' ' || *statement == b'\t' {
                statement = statement.add(1);
            }
            if *statement == 0 {
                break;
            }
        }
    }
    out_count
}

unsafe fn if_error(message: *const u8) {
    write_text(message);
    COMMAND_STATUS = 1;
}

unsafe fn execute_statement_list(statements: *mut *mut u8, count: usize, mut index: usize, execute: bool, stop: *mut i32) -> usize {
    while index < count {
        let statement = *statements.add(index);
        if control_word_is(statement, b"fi\0".as_ptr()) {
            *stop = 3;
            return index;
        }
        if control_word_is(statement, b"else\0".as_ptr()) {
            *stop = 1;
            return index;
        }
        if control_word_is(statement, b"elif\0".as_ptr()) {
            *stop = 2;
            return index;
        }
        if control_word_is(statement, b"done\0".as_ptr()) {
            *stop = 4;
            return index;
        }
        if control_word_is(statement, b"if\0".as_ptr()) {
            index = execute_if_construct(statements, count, index, execute);
            continue;
        }
        if control_word_is(statement, b"while\0".as_ptr()) {
            index = execute_while_construct(statements, count, index, execute);
            continue;
        }
        if control_word_is(statement, b"for\0".as_ptr()) {
            index = execute_for_construct(statements, count, index, execute);
            continue;
        }
        if control_word_is(statement, b"then\0".as_ptr()) {
            if_error(b"if: unexpected then\n\0".as_ptr());
            *stop = 0;
            return count;
        }
        if execute {
            execute_line(statement);
        }
        index += 1;
    }
    *stop = 0;
    count
}

unsafe fn execute_if_construct(statements: *mut *mut u8, count: usize, mut index: usize, execute: bool) -> usize {
    let mut taken = false;
    loop {
        index += 1;
        if index >= count {
            if_error(b"if: missing condition\n\0".as_ptr());
            return count;
        }
        let condition = *statements.add(index);
        index += 1;
        let eligible = execute && !taken;
        let mut matched = false;
        if eligible {
            execute_line(condition);
            matched = COMMAND_STATUS == 0;
        }
        if matched {
            taken = true;
        }
        if index >= count || !control_word_is(*statements.add(index), b"then\0".as_ptr()) {
            if_error(b"if: expected then\n\0".as_ptr());
            return count;
        }
        index += 1;
        let mut stop = 0;
        index = execute_statement_list(statements, count, index, execute && matched, &mut stop);
        if stop == 1 {
            index += 1;
            index = execute_statement_list(statements, count, index, execute && !taken, &mut stop);
            if stop != 3 {
                if_error(b"if: missing fi\n\0".as_ptr());
                return count;
            }
            return index + 1;
        }
        if stop == 2 {
            continue;
        }
        if stop == 3 {
            return index + 1;
        }
        if_error(b"if: missing fi\n\0".as_ptr());
        return count;
    }
}

unsafe fn execute_while_construct(statements: *mut *mut u8, count: usize, mut index: usize, execute: bool) -> usize {
    index += 1;
    if index >= count {
        if_error(b"while: missing condition\n\0".as_ptr());
        return count;
    }
    let condition = *statements.add(index);
    index += 1;
    if index >= count || !control_word_is(*statements.add(index), b"do\0".as_ptr()) {
        if_error(b"while: expected do\n\0".as_ptr());
        return count;
    }
    index += 1;
    let body_start = index;
    let mut stop = 0;
    let body_end = execute_statement_list(statements, count, body_start, false, &mut stop);
    if stop != 4 {
        if_error(b"while: missing done\n\0".as_ptr());
        return count;
    }
    let after = body_end + 1;
    if !execute {
        return after;
    }
    let mut iterations = 0;
    loop {
        execute_line(condition);
        if COMMAND_STATUS != 0 {
            break;
        }
        if iterations >= MAX_LOOP_ITERATIONS {
            if_error(b"while: iteration limit reached\n\0".as_ptr());
            break;
        }
        let mut body_stop = 0;
        execute_statement_list(statements, count, body_start, true, &mut body_stop);
        iterations += 1;
    }
    after
}

unsafe fn parse_for_spec(spec: *mut u8, var: *mut u8, var_capacity: usize, list: *mut u8, list_capacity: usize) -> bool {
    let mut cursor = spec;
    while *cursor == b' ' || *cursor == b'\t' {
        cursor = cursor.add(1);
    }
    let name = cursor;
    while *cursor != 0 && *cursor != b' ' && *cursor != b'\t' {
        cursor = cursor.add(1);
    }
    let name_length = (cursor as usize) - (name as usize);
    if name_length == 0 || name_length >= var_capacity {
        return false;
    }
    for i in 0..name_length {
        *var.add(i) = *name.add(i);
    }
    *var.add(name_length) = 0;
    if !shell_var_name_valid(var) {
        return false;
    }
    while *cursor == b' ' || *cursor == b'\t' {
        cursor = cursor.add(1);
    }
    if *cursor != b'i' || *cursor.add(1) != b'n' || (*cursor.add(2) != 0 && *cursor.add(2) != b' ' && *cursor.add(2) != b'\t') {
        return false;
    }
    cursor = cursor.add(2);
    while *cursor == b' ' || *cursor == b'\t' {
        cursor = cursor.add(1);
    }
    shvar_substitute(cursor, list, list_capacity);
    true
}

unsafe fn execute_for_construct(statements: *mut *mut u8, count: usize, mut index: usize, execute: bool) -> usize {
    index += 1;
    if index >= count {
        if_error(b"for: missing variable\n\0".as_ptr());
        return count;
    }
    let spec = *statements.add(index);
    index += 1;
    let mut var = [0u8; MAX_VAR_NAME];
    let mut list = [0u8; MAX_VAR_VALUE];
    if !parse_for_spec(spec, var.as_mut_ptr(), var.len(), list.as_mut_ptr(), list.len()) {
        if_error(b"for: expected 'for VAR in LIST'\n\0".as_ptr());
        return count;
    }
    if index >= count || !control_word_is(*statements.add(index), b"do\0".as_ptr()) {
        if_error(b"for: expected do\n\0".as_ptr());
        return count;
    }
    index += 1;
    let body_start = index;
    let mut stop = 0;
    let body_end = execute_statement_list(statements, count, body_start, false, &mut stop);
    if stop != 4 {
        if_error(b"for: missing done\n\0".as_ptr());
        return count;
    }
    let after = body_end + 1;
    if !execute {
        return after;
    }
    let mut cursor: *mut u8 = list.as_mut_ptr();
    let mut iterations = 0;
    while *cursor != 0 {
        while *cursor == b' ' || *cursor == b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor == 0 {
            break;
        }
        let word = cursor;
        while *cursor != 0 && *cursor != b' ' && *cursor != b'\t' {
            cursor = cursor.add(1);
        }
        if *cursor != 0 {
            *cursor = 0;
            cursor = cursor.add(1);
        }
        if iterations >= MAX_LOOP_ITERATIONS {
            if_error(b"for: iteration limit reached\n\0".as_ptr());
            break;
        }
        if !shell_var_set(var.as_ptr(), word) {
            if_error(b"for: cannot assign variable\n\0".as_ptr());
            break;
        }
        let mut body_stop = 0;
        execute_statement_list(statements, count, body_start, true, &mut body_stop);
        iterations += 1;
    }
    after
}

unsafe fn control_block_complete(text: *const u8) -> bool {
    let length = text_length(text);
    if length >= CONTROL_SCRATCH.len() {
        return true;
    }
    for i in 0..=length {
        CONTROL_SCRATCH[i] = *text.add(i);
    }
    let mut raw = [ptr::null_mut::<u8>(); MAX_CONTROL_STATEMENTS];
    let raw_count = split_control_statements(CONTROL_SCRATCH.as_mut_ptr(), raw.as_mut_ptr(), MAX_CONTROL_STATEMENTS);
    if raw_count > MAX_CONTROL_STATEMENTS {
        return true;
    }
    let count = normalize_control_statements(raw.as_mut_ptr(), raw_count, CONTROL_STATEMENTS.as_mut_ptr(), CONTROL_STATEMENTS.len());
    if count > CONTROL_STATEMENTS.len() {
        return true;
    }
    let mut if_depth = 0i32;
    let mut loop_depth = 0i32;
    for i in 0..count {
        let st = CONTROL_STATEMENTS[i];
        if control_word_is(st, b"if\0".as_ptr()) {
            if_depth += 1;
        } else if control_word_is(st, b"fi\0".as_ptr()) {
            if if_depth > 0 {
                if_depth -= 1;
            }
        } else if control_word_is(st, b"while\0".as_ptr()) || control_word_is(st, b"for\0".as_ptr()) {
            loop_depth += 1;
        } else if control_word_is(st, b"done\0".as_ptr()) {
            if loop_depth > 0 {
                loop_depth -= 1;
            }
        }
    }
    if_depth == 0 && loop_depth == 0
}

unsafe fn execute_control_block(text: *mut u8) {
    let mut raw = [ptr::null_mut::<u8>(); MAX_CONTROL_STATEMENTS];
    let raw_count = split_control_statements(text, raw.as_mut_ptr(), MAX_CONTROL_STATEMENTS);
    if raw_count > MAX_CONTROL_STATEMENTS {
        if_error(b"if: too many statements\n\0".as_ptr());
        return;
    }
    if raw_count == 0 {
        if_error(b"if: missing condition and fi\n\0".as_ptr());
        return;
    }
    let capacity = CONTROL_STATEMENTS.len();
    let count = normalize_control_statements(raw.as_mut_ptr(), raw_count, CONTROL_STATEMENTS.as_mut_ptr(), capacity);
    if count > capacity {
        if_error(b"if: too many statements\n\0".as_ptr());
        return;
    }
    let mut index = 0;
    while index < count {
        let st = CONTROL_STATEMENTS[index];
        if control_word_is(st, b"if\0".as_ptr()) {
            index = execute_if_construct(CONTROL_STATEMENTS.as_mut_ptr(), count, index, true);
        } else if control_word_is(st, b"while\0".as_ptr()) {
            index = execute_while_construct(CONTROL_STATEMENTS.as_mut_ptr(), count, index, true);
        } else if control_word_is(st, b"for\0".as_ptr()) {
            index = execute_for_construct(CONTROL_STATEMENTS.as_mut_ptr(), count, index, true);
        } else if control_word_is(st, b"done\0".as_ptr()) || control_word_is(st, b"fi\0".as_ptr())
            || control_word_is(st, b"else\0".as_ptr()) || control_word_is(st, b"elif\0".as_ptr())
        {
            if_error(b"control: unexpected keyword\n\0".as_ptr());
            return;
        } else {
            execute_line(st);
            index += 1;
        }
    }
}

unsafe fn execute_line(line: *mut u8) {
    if EXECUTE_LINE_DEPTH >= MAX_EXECUTE_NESTING {
        if_error(b"control: nesting too deep\n\0".as_ptr());
        return;
    }
    let work = EXECUTE_LINE_BUFFERS[EXECUTE_LINE_DEPTH].as_mut_ptr();
    EXECUTE_LINE_DEPTH += 1;
    let length = text_length(line);
    if length >= CONTROL_BUFFER_SIZE {
        EXECUTE_LINE_DEPTH -= 1;
        if_error(b"control: line too long\n\0".as_ptr());
        return;
    }
    for i in 0..=length {
        *work.add(i) = *line.add(i);
    }
    let line = work;

    if word_at_start(line, b"if\0".as_ptr(), ptr::null_mut())
        || word_at_start(line, b"while\0".as_ptr(), ptr::null_mut())
        || word_at_start(line, b"for\0".as_ptr(), ptr::null_mut())
    {
        execute_control_block(line);
        EXECUTE_LINE_DEPTH -= 1;
        return;
    }

    let mut segment = line;
    let mut run_segment = true;
    loop {
        let mut separator: *mut u8 = ptr::null_mut();
        let mut next: *mut u8 = ptr::null_mut();
        let mut operator_kind = 0;
        let mut cursor = segment;
        while *cursor != 0 {
            if *cursor == b';' {
                separator = cursor;
                next = cursor.add(1);
                operator_kind = 1;
                break;
            }
            if *cursor == b'&' && *cursor.add(1) == b'&' {
                separator = cursor;
                next = cursor.add(2);
                operator_kind = 2;
                break;
            }
            if *cursor == b'|' && *cursor.add(1) == b'|' {
                separator = cursor;
                next = cursor.add(2);
                operator_kind = 3;
                break;
            }
            cursor = cursor.add(1);
        }
        if !separator.is_null() {
            *separator = 0;
        }
        while *segment == b' ' || *segment == b'\t' {
            segment = segment.add(1);
        }
        if run_segment && *segment != 0 {
            execute_pipeline(segment);
        }
        if separator.is_null() {
            break;
        }
        if operator_kind == 1 {
            run_segment = true;
        } else if operator_kind == 2 {
            run_segment = COMMAND_STATUS == 0;
        } else {
            run_segment = COMMAND_STATUS != 0;
        }
        segment = next;
    }
    EXECUTE_LINE_DEPTH -= 1;
}

// ---- line editor ----

unsafe fn read_shell_line(prompt: *const u8, buffer: *mut u8, capacity: usize, length_out: *mut usize) -> bool {
    let mut length = 0;
    let mut too_long = false;
    let mut esc_state = false;
    let mut esc_len = 0;
    *buffer = 0;
    write_text(prompt);

    loop {
        let mut character: u8 = 0;
        if syscall2(SYS_READ, &mut character as *mut u8 as u64, 1) != 1 {
            return false;
        }
        if character == b'\n' {
            write_text(b"\n\0".as_ptr());
            if too_long {
                write_text(b"Command too long; input discarded.\n\0".as_ptr());
                *buffer = 0;
                *length_out = 0;
            } else {
                *buffer.add(length) = 0;
                *length_out = length;
            }
            return true;
        }
        if character == 8 {
            if too_long {
                too_long = false;
                length = 0;
                *buffer = 0;
                write_text(b"\n\0".as_ptr());
                write_text(prompt);
            } else if length > 0 {
                length -= 1;
                *buffer.add(length) = 0;
                write_character(8);
            }
            continue;
        }
        if character == 0x1b {
            esc_state = true;
            esc_len = 0;
            continue;
        }
        if esc_state {
            if esc_len == 0 && character == b'[' {
                esc_len += 1;
                continue;
            }
            if esc_len == 1 {
                if character == b'A' {
                    history_navigate_up(buffer, &mut length);
                    esc_len = 0;
                    esc_state = false;
                    continue;
                }
                if character == b'B' {
                    history_navigate_down(buffer, &mut length);
                    esc_len = 0;
                    esc_state = false;
                    continue;
                }
                esc_len = 0;
                esc_state = false;
                continue;
            }
            esc_state = false;
            esc_len = 0;
        }
        if character >= b' ' && character <= b'~' && !too_long {
            if length + 1 < capacity {
                *buffer.add(length) = character;
                length += 1;
                *buffer.add(length) = 0;
                write_character(character);
            } else {
                too_long = true;
            }
        }
    }
}

unsafe fn history_navigate_up(buffer: *mut u8, length: *mut usize) {
    if HISTORY_NAV_INDEX == 0 {
        if HISTORY_COUNT > 0 {
            HISTORY_NAV_INDEX = 1;
            for i in 0..INPUT_BUFFER_SIZE {
                HISTORY_DRAFT_BUFFER[i] = *buffer.add(i);
            }
            HISTORY_NAV_ACTIVE = true;
            let src = HISTORY_COUNT - HISTORY_NAV_INDEX;
            replace_line_from(buffer, length, HISTORY_LINES[src].as_ptr());
        }
    } else if HISTORY_NAV_INDEX > 0 && HISTORY_NAV_INDEX < HISTORY_COUNT {
        HISTORY_NAV_INDEX += 1;
        let src = HISTORY_COUNT - HISTORY_NAV_INDEX;
        replace_line_from(buffer, length, HISTORY_LINES[src].as_ptr());
    }
}

unsafe fn history_navigate_down(buffer: *mut u8, length: *mut usize) {
    if HISTORY_NAV_INDEX > 0 {
        HISTORY_NAV_INDEX -= 1;
        if HISTORY_NAV_INDEX == 0 {
            HISTORY_NAV_ACTIVE = false;
            replace_line_from(buffer, length, HISTORY_DRAFT_BUFFER.as_ptr());
        } else {
            let src = HISTORY_COUNT - HISTORY_NAV_INDEX;
            replace_line_from(buffer, length, HISTORY_LINES[src].as_ptr());
        }
    }
}

unsafe fn replace_line_from(buffer: *mut u8, length: *mut usize, source: *const u8) {
    let mut copy_len = 0;
    while *source.add(copy_len) != 0 && copy_len < INPUT_BUFFER_SIZE - 1 {
        HISTORY_NAV_BUFFER[copy_len] = *source.add(copy_len);
        copy_len += 1;
    }
    HISTORY_NAV_BUFFER[copy_len] = 0;
    while *length > 0 {
        write_character(8);
        *length -= 1;
    }
    for i in 0..copy_len {
        *buffer.add(i) = HISTORY_NAV_BUFFER[i];
    }
    *length = copy_len;
    *buffer.add(*length) = 0;
    for i in 0..*length {
        write_character(*buffer.add(i));
    }
}

// ---- shell loop ----

unsafe fn run_shell() -> ! {
    loop {
        let mut length = 0;
        HISTORY_NAV_INDEX = 0;
        HISTORY_NAV_ACTIVE = false;
        if !read_shell_line(b"Clonk$ \0".as_ptr(), INPUT_BUFFER.as_mut_ptr(), INPUT_BUFFER.len(), &mut length) {
            write_text(b"\nInput unavailable; returning to the kernel shell.\n\0".as_ptr());
            syscall0(SYS_EXIT);
            loop {
                core::arch::asm!("pause", options(nomem, nostack, preserves_flags));
            }
        }
        if length == 0 {
            continue;
        }
        store_history(INPUT_BUFFER.as_ptr());
        if (word_at_start(INPUT_BUFFER.as_ptr(), b"if\0".as_ptr(), ptr::null_mut())
            || word_at_start(INPUT_BUFFER.as_ptr(), b"while\0".as_ptr(), ptr::null_mut())
            || word_at_start(INPUT_BUFFER.as_ptr(), b"for\0".as_ptr(), ptr::null_mut()))
            && !control_block_complete(INPUT_BUFFER.as_ptr())
        {
            let mut used = length;
            let mut complete = false;
            for i in 0..=length {
                CONTROL_BUFFER[i] = INPUT_BUFFER[i];
            }
            while !complete {
                if used + 2 >= CONTROL_BUFFER.len() {
                    write_text(b"control: block too long; input discarded.\n\0".as_ptr());
                    COMMAND_STATUS = 1;
                    break;
                }
                CONTROL_BUFFER[used] = b'\n';
                used += 1;
                CONTROL_BUFFER[used] = 0;
                let mut added = 0;
                if !read_shell_line(b"> \0".as_ptr(), CONTROL_BUFFER.as_mut_ptr().add(used), CONTROL_BUFFER.len() - used, &mut added) {
                    write_text(b"\nInput unavailable; returning to the kernel shell.\n\0".as_ptr());
                    syscall0(SYS_EXIT);
                    loop {
                        core::arch::asm!("pause", options(nomem, nostack, preserves_flags));
                    }
                }
                used += added;
                complete = control_block_complete(CONTROL_BUFFER.as_ptr());
            }
            if complete {
                execute_line(CONTROL_BUFFER.as_mut_ptr());
            }
            continue;
        }
        execute_line(INPUT_BUFFER.as_mut_ptr());
    }
}

// ---- entry point ----

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        if syscall_validation_self_test() != 0 {
            write_text(b"USER: syscall validation FAILED\n\0".as_ptr());
        } else {
            write_text(b"USER: syscall validation passed.\n\0".as_ptr());
        }
        if filesystem_syscall_self_test() != 0 {
            write_text(b"USER: filesystem syscall validation FAILED\n\0".as_ptr());
        } else {
            write_text(b"USER: filesystem syscall validation passed.\n\0".as_ptr());
        }
        write_text(b"CLONK userspace shell\nType help for available commands.\n\0".as_ptr());
        run_shell();
    }
}
