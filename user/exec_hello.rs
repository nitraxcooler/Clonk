//! exec_hello: print a greeting and exit. Rust port of exec_hello.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let message = b"Hello from HELLO.ELF!\n";
    unsafe {
        sys::write(message.as_ptr(), (message.len() - 1) as u64);
    }
    sys::exit(0)
}
