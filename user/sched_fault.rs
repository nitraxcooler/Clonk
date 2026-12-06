//! sched_fault: print a marker then fault (ud2). Rust port of sched_fault.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let message = b"SCHED-FAULT\n";
    unsafe {
        sys::write(message.as_ptr(), (message.len() - 1) as u64);
        core::arch::asm!("ud2", options(noreturn));
    }
}
