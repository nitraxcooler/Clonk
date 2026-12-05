//! Freestanding string helpers.
//!
//! These replace `src/lib/string.c`.

use core::ffi::{c_char, c_int};
use core::ptr;

#[no_mangle]
pub unsafe extern "C" fn strcmp(s1: *const c_char, s2: *const c_char) -> c_int {
    let mut a = s1 as *const u8;
    let mut b = s2 as *const u8;
    while ptr::read_volatile(a) != 0 && ptr::read_volatile(a) == ptr::read_volatile(b) {
        a = a.add(1);
        b = b.add(1);
    }
    ptr::read_volatile(a) as c_int - ptr::read_volatile(b) as c_int
}

#[no_mangle]
pub unsafe extern "C" fn strncmp(s1: *const c_char, s2: *const c_char, n: usize) -> c_int {
    let mut a = s1 as *const u8;
    let mut b = s2 as *const u8;
    let mut remaining = n;
    while remaining != 0 && ptr::read_volatile(a) != 0 && ptr::read_volatile(a) == ptr::read_volatile(b) {
        a = a.add(1);
        b = b.add(1);
        remaining -= 1;
    }
    if remaining == 0 {
        return 0;
    }
    ptr::read_volatile(a) as c_int - ptr::read_volatile(b) as c_int
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const c_char) -> usize {
    let mut p = s as *const u8;
    let mut len = 0usize;
    while ptr::read_volatile(p) != 0 {
        p = p.add(1);
        len += 1;
    }
    len
}

/// Standard CRC-32 (reflected, polynomial `0xEDB88320`).
#[no_mangle]
pub unsafe extern "C" fn crc32(data: *const u8, length: usize) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let mut i = 0usize;
    while i < length {
        crc ^= ptr::read_volatile(data.add(i)) as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        i += 1;
    }
    crc ^ 0xFFFF_FFFF
}
