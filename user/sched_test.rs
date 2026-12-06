//! sched_test: exercise per-process state across yields. Rust port of sched_test.c.
//! Label selected at build time via --cfg 'sched_label="65"' / "66".
#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

const SYS_GETPID: u64 = 16;

#[cfg(sched_label = "66")]
const SCHED_LABEL: u8 = b'B';
#[cfg(not(sched_label = "66"))]
const SCHED_LABEL: u8 = b'A';

static mut PRIVATE_COUNTER: u64 = 0;

fn append_decimal(buffer: &mut [u8; 40], mut offset: usize, mut value: u64) -> usize {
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
        buffer[offset] = digits[count];
        offset += 1;
    }
    offset
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        let pid = sys::syscall0(SYS_GETPID) as u64;
        let mut private_stack_counter: u64 = 0;
        sys::syscall0(sys::SYS_YIELD);
        let mut i = 0u64;
        while i < 5 {
            PRIVATE_COUNTER += 1;
            private_stack_counter += 1;
            if PRIVATE_COUNTER != i + 1 || private_stack_counter != i + 1 {
                sys::exit(90);
            }
            let mut delay: u64 = 0;
            while delay < 2_000_000 {
                core::ptr::read_volatile(&delay);
                delay += 1;
            }
            let mut message = [0u8; 40];
            message[0] = b'S';
            message[1] = b'C';
            message[2] = b'H';
            message[3] = b'E';
            message[4] = b'D';
            message[5] = b'-';
            message[6] = SCHED_LABEL;
            message[7] = b' ';
            message[8] = b'p';
            message[9] = b'i';
            message[10] = b'd';
            message[11] = b'=';
            let mut length = append_decimal(&mut message, 12, pid);
            message[length] = b'\n';
            length += 1;
            sys::write(message.as_ptr(), length as u64);
            i += 1;
        }
    }
    sys::exit(0)
}
