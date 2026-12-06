//! exec_exit: print a message and exit with status 42. Rust port of exec_exit.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let message = b"EXIT.ELF: exiting with status 42\n";
    unsafe {
        sys::write(message.as_ptr(), (message.len() - 1) as u64);
    }
    sys::exit(42)
}
