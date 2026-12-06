//! Per-terminal input queues.
//!
//! Rust port of `src/kernel/tty.c`.  The keyboard driver pushes characters
//! into a queue for the terminal it is attached to; the shell drains them.

use core::ffi::c_char;

use crate::vt::{VT_COUNT, VT_KERNEL, vt_active, vt_set_active};

const QUEUE_SIZE: usize = 512;

static mut INPUT_QUEUE: [[u8; QUEUE_SIZE]; VT_COUNT as usize] =
    [[0; QUEUE_SIZE]; VT_COUNT as usize];
static mut QUEUE_HEAD: [u16; VT_COUNT as usize] = [0; VT_COUNT as usize];
static mut QUEUE_TAIL: [u16; VT_COUNT as usize] = [0; VT_COUNT as usize];

#[no_mangle]
pub unsafe extern "C" fn tty_init() {
    core::ptr::write_bytes(core::ptr::addr_of_mut!(INPUT_QUEUE) as *mut u8, 0,
                           core::mem::size_of::<[[u8; QUEUE_SIZE]; VT_COUNT as usize]>());
    QUEUE_HEAD = [0; VT_COUNT as usize];
    QUEUE_TAIL = [0; VT_COUNT as usize];
    vt_set_active(VT_KERNEL);
}

#[no_mangle]
pub unsafe extern "C" fn tty_active_index() -> u32 {
    vt_active()
}

#[no_mangle]
pub unsafe extern "C" fn tty_switch(tty: u32) {
    vt_set_active(tty);
}

#[no_mangle]
pub unsafe extern "C" fn tty_queue_char(tty: u32, character: c_char) -> bool {
    if tty >= VT_COUNT || character == 0 {
        return false;
    }
    let idx = tty as usize;
    let next = ((QUEUE_HEAD[idx] as u32 + 1) % QUEUE_SIZE as u32) as u16;
    if next == QUEUE_TAIL[idx] {
        return false;
    }
    INPUT_QUEUE[idx][QUEUE_HEAD[idx] as usize] = character as u8;
    QUEUE_HEAD[idx] = next;
    true
}

#[no_mangle]
pub unsafe extern "C" fn tty_try_read_char(tty: u32, out: *mut c_char) -> bool {
    if out.is_null() || tty >= VT_COUNT {
        return false;
    }
    let idx = tty as usize;
    if QUEUE_TAIL[idx] == QUEUE_HEAD[idx] {
        return false;
    }
    *out = INPUT_QUEUE[idx][QUEUE_TAIL[idx] as usize] as c_char;
    QUEUE_TAIL[idx] = ((QUEUE_TAIL[idx] as u32 + 1) % QUEUE_SIZE as u32) as u16;
    true
}

#[no_mangle]
pub unsafe extern "C" fn tty_has_pending_input(tty: u32) -> bool {
    if tty >= VT_COUNT {
        return false;
    }
    QUEUE_TAIL[tty as usize] != QUEUE_HEAD[tty as usize]
}

#[no_mangle]
pub unsafe extern "C" fn tty_any_pending_input() -> bool {
    let mut tty = 0u32;
    while tty < VT_COUNT {
        if tty_has_pending_input(tty) {
            return true;
        }
        tty += 1;
    }
    false
}
