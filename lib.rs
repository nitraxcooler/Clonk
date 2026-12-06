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

// Organized module tree.
pub mod arch;
pub mod fs;
pub mod graphics;
pub mod mm;
pub mod task;
pub mod io;
pub mod support;
pub mod drivers;

// Flat re-exports keep existing `crate::<module>::...` paths stable.
pub use arch::gdt;
pub use arch::idt;
pub use mm::mem;
pub use mm::pmm;
pub use mm::vmm;
pub use mm::heap;
pub use task::process;
pub use task::elf;
pub use task::usermode;
pub use task::usercopy;
pub use task::userfs;
pub use io::tty;
pub use io::vt;
pub use io::keyboard;
pub use support::kpanic;
pub use support::time;
pub use support::string;
pub use drivers::blockdev;
pub use drivers::pci;
pub use drivers::storage_ramdisk;
pub use fs::vfs;
pub use fs::fat32;
pub use fs::clonkfs;
pub use graphics::font;
