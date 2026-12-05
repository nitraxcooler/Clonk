//! Clonk kernel — Rust core.
//!
//! This crate is compiled as a freestanding `staticlib` for
//! `x86_64-unknown-none` and linked into the kernel image by `ld`.
//! It exposes `extern "C"` symbols so that the existing assembly and
//! not-yet-ported C modules can call into it, and vice versa.

#![no_std]

use core::panic::PanicInfo;

/// Route Rust panics through the real Clonk panic screen.
///
/// The screen has no dependencies on the allocator or scheduler, so it is
/// safe to call from anywhere.  It never returns.
#[panic_handler]
fn rust_panic(_info: &PanicInfo) -> ! {
    // SAFETY: `kernel_panic` is the kernel's panic entry point.  It halts,
    // but its C ABI is `void`, so guard the `!` return ourselves.
    unsafe {
        kpanic::kernel_panic(b"Rust panic\0".as_ptr() as *const core::ffi::c_char);
        loop {
            core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

pub mod elf;
pub mod gdt;
pub mod heap;
pub mod idt;
pub mod kpanic;
pub mod keyboard;
pub mod mem;
pub mod pmm;
pub mod process;
pub mod string;
pub mod time;
pub mod tty;
pub mod usercopy;
pub mod userfs;
pub mod usermode;
pub mod vmm;
pub mod vt;
