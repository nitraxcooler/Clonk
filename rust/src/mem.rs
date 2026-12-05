//! Freestanding memory primitives.
//!
//! These replace `src/lib/mem.c`.  The C versions mark the destination
//! pointer `volatile`, which prevents the compiler from turning the loops
//! into calls to themselves; the Rust versions keep the same contract and
//! additionally use `volatile` accesses for the same reason.

use core::ffi::{c_int, c_void};

#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let d = dest as *mut u8;
    let s = src as *const u8;
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memset(dest: *mut c_void, value: c_int, n: usize) -> *mut c_void {
    let d = dest as *mut u8;
    let v = value as u8;
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(d.add(i), v);
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int {
    let x = a as *const u8;
    let y = b as *const u8;
    let mut i = 0usize;
    while i < n {
        let xv = core::ptr::read_volatile(x.add(i));
        let yv = core::ptr::read_volatile(y.add(i));
        if xv != yv {
            return xv as c_int - yv as c_int;
        }
        i += 1;
    }
    0
}
