//! argv_test: print argc/argv prepared by the kernel spawn. Rust port of argv_test.c.
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

const MAX_ARGC: u64 = 32;

unsafe fn write_u64(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        let digit = digits[count];
        sys::write(&digit as *const u8, 1);
    }
}

core::arch::global_asm!(
    ".global _start",
    "_start:",
    "mov rdi, rsp",
    "and rsp, -16",
    "call argv_main",
    "ud2",
);

#[no_mangle]
pub unsafe extern "C" fn argv_main(initial_rsp: u64) -> ! {
    let stack = initial_rsp as *const u64;
    let argc = *stack;
    sys::write_text(b"child argc: \0".as_ptr());
    write_u64(argc);
    sys::write_text(b"\n\0".as_ptr());
    if argc > MAX_ARGC {
        sys::write_text(b"argv: argc out of range\n\0".as_ptr());
        sys::exit(1);
    }
    let mut i = 0u64;
    while i < argc {
        let argument = *stack.add(1 + i as usize) as *const u8;
        sys::write_text(b"argv[\0".as_ptr());
        write_u64(i);
        sys::write_text(b"]: \0".as_ptr());
        sys::write_text(argument);
        sys::write_text(b"\n\0".as_ptr());
        i += 1;
    }
    if *stack.add(1 + argc as usize) == 0 {
        sys::write_text(b"argv terminator: ok\n\0".as_ptr());
    } else {
        sys::write_text(b"argv terminator: missing\n\0".as_ptr());
    }
    sys::exit(0)
}
