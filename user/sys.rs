//! Freestanding userspace syscall helpers (int $0x80 ABI).
#![allow(dead_code)]

pub const SYS_WRITE: u64 = 1;
pub const SYS_EXIT: u64 = 2;
pub const SYS_YIELD: u64 = 15;
pub const SYS_GETCWD: u64 = 17;
pub const SYS_CHDIR: u64 = 18;

#[inline(always)]
pub unsafe fn syscall0(number: u64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "int 0x80",
        inlateout("rax") number as i64 => ret,
        in("rdi") 0u64,
        in("rsi") 0u64,
        in("rdx") 0u64,
        options(nostack),
    );
    ret
}

#[inline(always)]
pub unsafe fn syscall2(number: u64, arg1: u64, arg2: u64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "int 0x80",
        inlateout("rax") number as i64 => ret,
        in("rdi") arg1,
        in("rsi") arg2,
        in("rdx") 0u64,
        options(nostack),
    );
    ret
}

pub unsafe fn write(buf: *const u8, len: u64) -> i64 {
    syscall2(SYS_WRITE, buf as u64, len)
}

pub unsafe fn write_text(text: *const u8) {
    let mut length = 0u64;
    while *text.add(length as usize) != 0 {
        length += 1;
    }
    let _ = write(text, length);
}

pub fn exit(code: u64) -> ! {
    unsafe {
        syscall2(SYS_EXIT, code, 0);
    }
    loop {
        unsafe { core::arch::asm!("pause", options(nomem, nostack, preserves_flags)) }
    }
}

pub fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("pause", options(nomem, nostack, preserves_flags)) }
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe { core::arch::asm!("pause", options(nomem, nostack, preserves_flags)) }
    }
}

// ---- compiler-emitted libc routines (freestanding) ----
use core::ffi::{c_char, c_int, c_void};

#[no_mangle]
pub unsafe extern "C" fn memset(dest: *mut c_void, value: c_int, n: usize) -> *mut c_void {
    let d = dest as *mut u8;
    let v = value as u8;
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(d.add(i), v);
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let d = dest as *mut u8;
    let s = src as *const u8;
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int {
    let x = a as *const u8;
    let y = b as *const u8;
    let mut i = 0usize;
    while i < n {
        let av = core::ptr::read_volatile(x.add(i));
        let bv = core::ptr::read_volatile(y.add(i));
        if av != bv {
            return av as c_int - bv as c_int;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const c_char) -> usize {
    let p = s as *const u8;
    let mut n = 0usize;
    while core::ptr::read_volatile(p.add(n)) != 0 {
        n += 1;
    }
    n
}
