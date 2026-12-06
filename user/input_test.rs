//! input_test: read two lines from the tty. Rust port of input_test.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

const SYS_READ: u64 = 3;

unsafe fn write_text(text: *const u8, length: usize) {
    let mut written = 0usize;
    while written < length {
        let mut amount = length - written;
        if amount > 256 {
            amount = 256;
        }
        sys::write(text.add(written), amount as u64);
        written += amount;
    }
}

unsafe fn read_line(buffer: *mut u8, capacity: usize) -> bool {
    let mut length = 0usize;
    while length + 1 < capacity {
        let mut ch: u8 = 0;
        let rc = sys::syscall2(SYS_READ, &mut ch as *mut u8 as u64, 1);
        if rc <= 0 {
            break;
        }
        if ch == b'\n' || ch == b'\r' {
            *buffer.add(length) = 0;
            return true;
        }
        *buffer.add(length) = ch;
        length += 1;
    }
    *buffer.add(length) = 0;
    length > 0 || capacity == 0
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let mut line = [0u8; 128];
    unsafe {
        write_text(b"TTY test starting.\n\n".as_ptr(), 20);
        write_text(b"Enter first line: ".as_ptr(), 18);
        if !read_line(line.as_mut_ptr(), line.len()) {
            sys::exit(1);
        }
        write_text(b"\n".as_ptr(), 1);
        write_text(b"Received: ".as_ptr(), 10);
        write_text(line.as_ptr(), line.len());
        write_text(b"\n".as_ptr(), 1);
        write_text(b"Enter second line: ".as_ptr(), 19);
        if !read_line(line.as_mut_ptr(), line.len()) {
            sys::exit(1);
        }
        write_text(b"\n".as_ptr(), 1);
        write_text(b"Received: ".as_ptr(), 10);
        write_text(line.as_ptr(), line.len());
        write_text(b"\n".as_ptr(), 1);
        write_text(b"\nTTY test complete.\n".as_ptr(), 20);
    }
    sys::exit(0)
}
