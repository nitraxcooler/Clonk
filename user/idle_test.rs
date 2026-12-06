//! idle_test: quiet process that yields forever. Rust port of idle_test.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    loop {
        unsafe {
            sys::syscall0(sys::SYS_YIELD);
        }
    }
}
