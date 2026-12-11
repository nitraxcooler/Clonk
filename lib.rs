//! Clonk kernel — Rust core.
//! Freestanding `staticlib` for `x86_64-unknown-none`, linked into the kernel
//! image by `ld`. Exposes `extern "C"` symbols for assembly and C modules.

#![no_std]

use core::panic::PanicInfo;

#[panic_handler]
fn rust_panic(_info: &PanicInfo) -> ! {
    unsafe {
        kpanic::kernel_panic(b"Rust panic\0".as_ptr() as *const core::ffi::c_char);
        loop {
            core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

// Organized module tree.
pub mod arch;
pub mod drivers;
pub mod fs;
pub mod net;
pub mod mm;
pub mod task;
pub mod io;
pub mod kernel;
pub mod shell;
pub mod support;

// Flat re-exports keep existing `crate::<module>::...` paths stable.
pub use arch::gdt;
pub use arch::idt;
pub use drivers::blockdev;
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
