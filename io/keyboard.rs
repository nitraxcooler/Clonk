//! PS/2 keyboard driver.
//!
//! Rust port of `src/drivers/keyboard/keyboard.c`.  The handler runs in IRQ
//! context: it decodes scancodes, handles Shift and arrow escape sequences,
//! routes characters to the active terminal's queue (or directly to a
//! blocked userspace process), and drives kernel-shell line editing and
//! history navigation.

use core::ffi::c_char;
use core::ptr;

/// Maximum length of a kernel-shell input line (matches `TTY_LINE_LIMIT`).
const TTY_LINE_LIMIT: usize = 256;
/// Number of virtual terminals (matches `CLONK_VT_COUNT`).
const VT_COUNT: usize = 4;
/// Index of the userspace terminal (`CLONK_VT_USER`).
const VT_USER: u32 = 1;

static mut USER_MODE_ACTIVE: bool = false;
static mut USER_RESPAWN_REQUESTED: bool = false;
static mut SHIFT_PRESSED: bool = false;
static mut ARROW_PREFIX: bool = false;

static mut KERNEL_LINE: [[u8; TTY_LINE_LIMIT]; VT_COUNT] =
    [[0; TTY_LINE_LIMIT]; VT_COUNT];
static mut KERNEL_LINE_LENGTH: [usize; VT_COUNT] = [0; VT_COUNT];
static mut KERNEL_ESC_STATE: [bool; VT_COUNT] = [false; VT_COUNT];
static mut KERNEL_ESC_LEN: [u8; VT_COUNT] = [0; VT_COUNT];
static mut KERNEL_HISTORY_NAV: [i32; VT_COUNT] = [0; VT_COUNT];
static mut KERNEL_HISTORY_DRAFT: [[u8; TTY_LINE_LIMIT]; VT_COUNT] =
    [[0; TTY_LINE_LIMIT]; VT_COUNT];

/// US scancode set 1 -> ASCII.  Entries past the defined keys stay zero.
static SCANCODE_ASCII: [u8; 128] = {
    let mut t = [0u8; 128];
    t[1] = 27;
    t[2] = b'1';
    t[3] = b'2';
    t[4] = b'3';
    t[5] = b'4';
    t[6] = b'5';
    t[7] = b'6';
    t[8] = b'7';
    t[9] = b'8';
    t[10] = b'9';
    t[11] = b'0';
    t[12] = b'-';
    t[13] = b'=';
    t[14] = 8; // backspace
    t[15] = b'\t';
    t[16] = b'q';
    t[17] = b'w';
    t[18] = b'e';
    t[19] = b'r';
    t[20] = b't';
    t[21] = b'y';
    t[22] = b'u';
    t[23] = b'i';
    t[24] = b'o';
    t[25] = b'p';
    t[26] = b'[';
    t[27] = b']';
    t[28] = b'\n';
    t[30] = b'a';
    t[31] = b's';
    t[32] = b'd';
    t[33] = b'f';
    t[34] = b'g';
    t[35] = b'h';
    t[36] = b'j';
    t[37] = b'k';
    t[38] = b'l';
    t[39] = b';';
    t[40] = b'\'';
    t[41] = b'`';
    t[43] = b'\\';
    t[44] = b'z';
    t[45] = b'x';
    t[46] = b'c';
    t[47] = b'v';
    t[48] = b'b';
    t[49] = b'n';
    t[50] = b'm';
    t[51] = b',';
    t[52] = b'.';
    t[53] = b'/';
    t[55] = b'*';
    t[57] = b' ';
    t
};

extern "C" {
    fn tty_active_index() -> u32;
    fn tty_switch(tty: u32);
    fn tty_queue_char(tty: u32, character: c_char) -> bool;
    fn tty_has_pending_input(tty: u32) -> bool;
    fn tty_any_pending_input() -> bool;
    fn tty_try_read_char(tty: u32, out: *mut c_char) -> bool;

    fn process_has_keyboard_waiters(tty: u32) -> bool;
    fn process_wake_keyboard_waiter(tty: u32, character: c_char);
    fn process_block_current_on_keyboard_wait(user_buffer: u64, frame: *mut u64) -> bool;
    fn process_request_terminate_current(status: i64) -> bool;

    fn shell_history_size() -> i32;
    fn shell_history_entry(index_from_newest: i32) -> *const c_char;
    fn shell_handle_command(cmdline: *const c_char);

    fn kputc(c: c_char, fg_color: u32);
    fn kprint(text: *const c_char, fg_color: u32);
    fn kbackspace();
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    core::arch::asm!("in al, dx", in("dx") port, out("al") value,
                     options(nomem, nostack, preserves_flags));
    value
}

#[inline]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                     options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn irq_save_disable() -> u64 {
    let flags: u64;
    // No `nomem`: the compiler must not move memory accesses across the CLI.
    core::arch::asm!("pushfq", "pop {}", "cli", out(reg) flags);
    flags
}

#[inline]
unsafe fn irq_restore(flags: u64) {
    core::arch::asm!("push {}", "popfq", in(reg) flags);
}

unsafe fn keyboard_serial_write(text: *const c_char) {
    let mut p = text as *const u8;
    while ptr::read_volatile(p) != 0 {
        outb(0x3F8, ptr::read_volatile(p));
        p = p.add(1);
    }
}

unsafe fn keyboard_serial_decimal(mut value: u32) {
    let mut digits = [0u8; 10];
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
        outb(0x3F8, digits[count]);
    }
}

#[inline]
unsafe fn user_mode_active() -> bool {
    ptr::read_volatile(ptr::addr_of!(USER_MODE_ACTIVE))
}

#[inline]
unsafe fn set_user_mode_active(value: bool) {
    ptr::write_volatile(ptr::addr_of_mut!(USER_MODE_ACTIVE), value);
}

fn shifted_ascii(character: u8) -> u8 {
    if character.is_ascii_lowercase() {
        return character - b'a' + b'A';
    }
    match character {
        b'1' => b'!',
        b'2' => b'@',
        b'3' => b'#',
        b'4' => b'$',
        b'5' => b'%',
        b'6' => b'^',
        b'7' => b'&',
        b'8' => b'*',
        b'9' => b'(',
        b'0' => b')',
        b'-' => b'_',
        b'=' => b'+',
        b'[' => b'{',
        b']' => b'}',
        b'\\' => b'|',
        b';' => b':',
        b'\'' => b'"',
        b'`' => b'~',
        b',' => b'<',
        b'.' => b'>',
        b'/' => b'?',
        other => other,
    }
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_take_user_respawn_request() -> bool {
    if !ptr::read_volatile(ptr::addr_of!(USER_RESPAWN_REQUESTED)) {
        return false;
    }
    ptr::write_volatile(ptr::addr_of_mut!(USER_RESPAWN_REQUESTED), false);
    true
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_init() {
    while (inb(0x64) & 2) != 0 {}
    outb(0x64, 0xAE);
    while (inb(0x64) & 1) != 0 {
        let _ = inb(0x60);
    }
    let mut tty = 0usize;
    while tty < VT_COUNT {
        KERNEL_LINE[tty][0] = 0;
        KERNEL_LINE_LENGTH[tty] = 0;
        KERNEL_ESC_STATE[tty] = false;
        KERNEL_ESC_LEN[tty] = 0;
        KERNEL_HISTORY_NAV[tty] = 0;
        KERNEL_HISTORY_DRAFT[tty][0] = 0;
        tty += 1;
    }
}

/// Replace the kernel shell's current line with `text`, erasing the on-screen
/// line first so history navigation does not append.
unsafe fn kernel_replace_line(tty: usize, text: *const c_char) {
    while KERNEL_LINE_LENGTH[tty] > 0 {
        kbackspace();
        KERNEL_LINE_LENGTH[tty] -= 1;
    }
    let mut length = 0usize;
    while ptr::read_volatile(text.add(length)) != 0 && length < TTY_LINE_LIMIT - 1 {
        KERNEL_LINE[tty][length] = ptr::read_volatile(text.add(length)) as u8;
        kputc(ptr::read_volatile(text.add(length)), 0x00FF_FFFF);
        length += 1;
    }
    KERNEL_LINE_LENGTH[tty] = length;
    KERNEL_LINE[tty][length] = 0;
}

unsafe fn keyboard_function_key(code: u8, tty: *mut u32) -> bool {
    if !(0x3B..=0x3E).contains(&code) {
        return false;
    }
    let target = (code - 0x3B) as u32;
    *tty = target;
    target < VT_COUNT as u32
}

/// Emit one byte of an arrow sequence, either waking a blocked userspace
/// reader or queueing it for the kernel shell.
unsafe fn queue_arrow_byte(tty: u32, byte: u8) {
    if user_mode_active() && process_has_keyboard_waiters(tty) {
        process_wake_keyboard_waiter(tty, byte as c_char);
    } else {
        let _ = tty_queue_char(tty, byte as c_char);
    }
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_handler() {
    let scancode = inb(0x60);
    outb(0x20, 0x20);

    let code = scancode & 0x7F;
    let released = (scancode & 0x80) != 0;
    if code == 0x2A || code == 0x36 {
        SHIFT_PRESSED = !released;
        return;
    }
    // Extended key sequences: E0 prefix, then AT scancode (0x48 up / 0x50 down).
    if scancode == 0xE0 {
        ARROW_PREFIX = true;
        return;
    }
    if released {
        ARROW_PREFIX = false;
        return;
    }
    if ARROW_PREFIX && !released {
        if code == 0x48 || code == 0x52 || code == 0x72 {
            // Up arrow: queue ESC [ A.
            let tty = tty_active_index();
            queue_arrow_byte(tty, b'\x1b');
            queue_arrow_byte(tty, b'[');
            queue_arrow_byte(tty, b'A');
            ARROW_PREFIX = false;
            return;
        } else if code == 0x54 || code == 0x50 {
            // Down arrow: queue ESC [ B.
            let tty = tty_active_index();
            queue_arrow_byte(tty, b'\x1b');
            queue_arrow_byte(tty, b'[');
            queue_arrow_byte(tty, b'B');
            ARROW_PREFIX = false;
            return;
        }
        ARROW_PREFIX = false;
    }
    if code >= 0x80 {
        return;
    }

    let flags = irq_save_disable();

    let mut target_tty: u32 = 0;
    if keyboard_function_key(code, &mut target_tty) {
        if target_tty == tty_active_index() {
            irq_restore(flags);
            return;
        }
        tty_switch(target_tty);
        keyboard_serial_write(b"TTY: switched to tty\0".as_ptr() as *const c_char);
        keyboard_serial_decimal(target_tty + 1);
        keyboard_serial_write(b"\n\0".as_ptr() as *const c_char);
        if user_mode_active() && target_tty != VT_USER {
            // Hand off to the kernel shell on the newly focused tty.
            // Request termination from IRQ context; the next timer/syscall
            // return will switch away from the userspace process.
            set_user_mode_active(false);
            ptr::write_volatile(ptr::addr_of_mut!(USER_RESPAWN_REQUESTED), false);
            let _ = process_request_terminate_current(0);
        } else if !user_mode_active() && target_tty == VT_USER {
            // Ask the kernel loop to relaunch the userspace shell.
            if !ptr::read_volatile(ptr::addr_of!(USER_RESPAWN_REQUESTED)) {
                ptr::write_volatile(ptr::addr_of_mut!(USER_RESPAWN_REQUESTED), true);
            }
        }
        irq_restore(flags);
        return;
    }

    let mut character = SCANCODE_ASCII[code as usize];
    if SHIFT_PRESSED {
        character = shifted_ascii(character);
    }
    if character != 0 {
        let tty = tty_active_index();
        if user_mode_active() && process_has_keyboard_waiters(tty) {
            process_wake_keyboard_waiter(tty, character as c_char);
        } else {
            let _ = tty_queue_char(tty, character as c_char);
        }
    }

    irq_restore(flags);
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_set_user_mode(active: bool) {
    let flags = irq_save_disable();
    set_user_mode_active(active);
    irq_restore(flags);
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_has_pending_char() -> bool {
    tty_has_pending_input(tty_active_index())
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_try_read_char(tty: u32, character_out: *mut c_char) -> bool {
    tty_try_read_char(tty, character_out)
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_read_user_char(user_buffer: u64, saved_frame: *mut u64,
                                                character_out: *mut c_char) -> bool {
    if character_out.is_null() || saved_frame.is_null() {
        return false;
    }
    let flags = irq_save_disable();
    if tty_try_read_char(tty_active_index(), character_out) {
        irq_restore(flags);
        return true;
    }
    if !user_mode_active() {
        irq_restore(flags);
        return false;
    }
    if !process_block_current_on_keyboard_wait(user_buffer, saved_frame) {
        irq_restore(flags);
        return false;
    }
    irq_restore(flags);
    false
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_process_pending() {
    if user_mode_active() {
        return;
    }

    let tty = tty_active_index() as usize;
    let mut character: c_char = 0;
    if !tty_try_read_char(tty as u32, &mut character) {
        return;
    }
    let ch = character as u8;

    if KERNEL_ESC_STATE[tty] {
        if KERNEL_ESC_LEN[tty] == 0 && ch == b'[' {
            KERNEL_ESC_LEN[tty] = 1;
            return;
        }
        if KERNEL_ESC_LEN[tty] == 1 {
            if ch == b'A' {
                if KERNEL_HISTORY_NAV[tty] < shell_history_size() {
                    if KERNEL_HISTORY_NAV[tty] == 0 {
                        let mut i = 0usize;
                        while i < TTY_LINE_LIMIT {
                            KERNEL_HISTORY_DRAFT[tty][i] = KERNEL_LINE[tty][i];
                            i += 1;
                        }
                    }
                    KERNEL_HISTORY_NAV[tty] += 1;
                    let index = KERNEL_HISTORY_NAV[tty] - 1;
                    kernel_replace_line(tty, shell_history_entry(index));
                }
                KERNEL_ESC_STATE[tty] = false;
                KERNEL_ESC_LEN[tty] = 0;
                return;
            }
            if ch == b'B' {
                if KERNEL_HISTORY_NAV[tty] > 0 {
                    KERNEL_HISTORY_NAV[tty] -= 1;
                    if KERNEL_HISTORY_NAV[tty] == 0 {
                        kernel_replace_line(tty, KERNEL_HISTORY_DRAFT[tty].as_ptr() as *const c_char);
                    } else {
                        let index = KERNEL_HISTORY_NAV[tty] - 1;
                        kernel_replace_line(tty, shell_history_entry(index));
                    }
                }
                KERNEL_ESC_STATE[tty] = false;
                KERNEL_ESC_LEN[tty] = 0;
                return;
            }
        }
        KERNEL_ESC_STATE[tty] = false;
        KERNEL_ESC_LEN[tty] = 0;
        return;
    }
    if ch == 0x1b {
        KERNEL_ESC_STATE[tty] = true;
        KERNEL_ESC_LEN[tty] = 0;
        return;
    }

    if ch == b'\n' {
        kputc(b'\n' as c_char, 0x00FF_FFFF);
        KERNEL_LINE[tty][KERNEL_LINE_LENGTH[tty]] = 0;
        if KERNEL_LINE_LENGTH[tty] != 0 {
            keyboard_serial_write(b"TTY\0".as_ptr() as *const c_char);
            keyboard_serial_decimal(tty as u32 + 1);
            keyboard_serial_write(b" kernel command: \0".as_ptr() as *const c_char);
            keyboard_serial_write(KERNEL_LINE[tty].as_ptr() as *const c_char);
            keyboard_serial_write(b"\n\0".as_ptr() as *const c_char);
            shell_handle_command(KERNEL_LINE[tty].as_ptr() as *const c_char);
        }
        KERNEL_LINE_LENGTH[tty] = 0;
        KERNEL_LINE[tty][0] = 0;
        KERNEL_HISTORY_NAV[tty] = 0;
        KERNEL_ESC_STATE[tty] = false;
        KERNEL_ESC_LEN[tty] = 0;
        kprint(b"Clonk:> \0".as_ptr() as *const c_char, 0x00FF_FFFF);
    } else if ch == 8 {
        if KERNEL_LINE_LENGTH[tty] > 0 {
            KERNEL_LINE_LENGTH[tty] -= 1;
            KERNEL_LINE[tty][KERNEL_LINE_LENGTH[tty]] = 0;
            kbackspace();
        }
    } else if ch != 0 && KERNEL_LINE_LENGTH[tty] < TTY_LINE_LIMIT - 1 {
        let length = KERNEL_LINE_LENGTH[tty];
        KERNEL_LINE[tty][length] = ch;
        KERNEL_LINE_LENGTH[tty] = length + 1;
        KERNEL_LINE[tty][length + 1] = 0;
        kputc(ch as c_char, 0x00FF_FFFF);
    }
}

#[no_mangle]
pub unsafe extern "C" fn keyboard_wait_for_event() {
    core::arch::asm!("cli");
    if !tty_any_pending_input() {
        core::arch::asm!("sti", "hlt");
    } else {
        core::arch::asm!("sti");
    }
}
