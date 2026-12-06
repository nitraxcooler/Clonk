//! cwd_test: report inherited CWD, chdir, report again. Rust port of cwd_test.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

const MAX_PATH: usize = 256;

unsafe fn report_cwd(label: *const u8) {
    let mut cwd = [0u8; MAX_PATH];
    sys::write_text(label);
    if sys::syscall2(sys::SYS_GETCWD, cwd.as_mut_ptr() as u64, cwd.len() as u64) == 0 {
        sys::write_text(cwd.as_ptr());
    } else {
        sys::write_text(b"(getcwd failed)\0".as_ptr());
    }
    sys::write_text(b"\n\0".as_ptr());
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let target = b"/\0";
    unsafe {
        report_cwd(b"child cwd before: \0".as_ptr());
        if sys::syscall2(sys::SYS_CHDIR, target.as_ptr() as u64, 0) != 0 {
            sys::write_text(b"child chdir failed\n\0".as_ptr());
        }
        report_cwd(b"child cwd after:  \0".as_ptr());
    }
    sys::exit(0)
}
