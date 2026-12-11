//! Minimal COM1 serial helpers shared by early drivers.
//!
//! The kernel brings up the serial port in `_start`; these helpers only
//! transmit, so they are safe to call from any boot-time context.

#[inline]
pub unsafe fn serial_putc(c: u8) {
    core::arch::asm!("out dx, al", in("dx") 0x3F8u16, in("al") c,
                     options(nomem, nostack, preserves_flags));
}

/// Write a byte slice up to (but not including) the first NUL.
pub unsafe fn serial_puts(s: &[u8]) {
    let mut i = 0usize;
    while i < s.len() && s[i] != 0 {
        serial_putc(s[i]);
        i += 1;
    }
}

pub unsafe fn serial_put_hex(v: u64) {
    let digits = b"0123456789ABCDEF";
    serial_putc(b'0');
    serial_putc(b'x');
    let mut i: i32 = 15;
    while i >= 0 {
        serial_putc(digits[((v >> (i * 4)) & 0xF) as usize]);
        i -= 1;
    }
}

pub unsafe fn serial_put_dec(mut v: u64) {
    if v == 0 {
        serial_putc(b'0');
        return;
    }
    let mut tmp = [0u8; 20];
    let mut n = 0usize;
    while v != 0 {
        tmp[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
    }
    while n > 0 {
        n -= 1;
        serial_putc(tmp[n]);
    }
}
