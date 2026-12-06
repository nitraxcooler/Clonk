//! Freestanding userspace syscall helpers (int $0x80 ABI).
#![allow(dead_code)]

pub const SYS_WRITE: u64 = 1;
pub const SYS_EXIT: u64 = 2;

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

pub fn exit(code: u64) -> ! {
    unsafe {
        syscall2(SYS_EXIT, code, 0);
    }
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
