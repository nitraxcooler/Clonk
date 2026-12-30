//! Kernel panic screen.
//!
//! Rust port of `src/kernel/panic.c`.  The panic path must stay as simple and
//! dependency-free as possible: it only touches the serial port, the
//! bootloader-provided framebuffer, and the embedded font.  It never returns.
//!
//! The Limine-compatible structures mirror `src/boot/limine.h` exactly.

use core::ffi::{c_char, c_void};
use core::ptr;

// ---------------------------------------------------------------------------
// Limine-compatible framebuffer types (layout must match src/boot/limine.h)
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct LimineFramebuffer {
    pub address: *mut c_void,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
    pub unused: [u8; 7],
    pub edid_size: u64,
    pub edid: *mut c_void,
    pub mode_count: u64,
    pub modes: *mut *mut c_void,
}

#[repr(C)]
pub struct LimineFramebufferResponse {
    pub revision: u64,
    pub framebuffer_count: u64,
    pub framebuffers: *mut *mut LimineFramebuffer,
}

#[repr(C)]
pub struct LimineFramebufferRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut LimineFramebufferResponse,
}

#[repr(C)]
pub struct CpuRegFrame {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
}

#[repr(C)]
pub struct PfDecode {
    pub present: bool,
    pub write: bool,
    pub user: bool,
    pub reserved: bool,
    pub instruction: bool,
}

extern "C" {
    static framebuffer_request: LimineFramebufferRequest;
    static limine_base_revision: [u64; 3];
    static font8x16: [[u8; 16]; 128];
}

static mut PANIC_FB: *mut LimineFramebuffer = ptr::null_mut();

const WHITE: u32 = 0x00FF_FFFF;
const BLACK: u32 = 0x0000_0000;
const RED_BG: u32 = 0x0088_0000;
const PINK: u32 = 0x00FF_D5D5;
const PINK_LIGHT: u32 = 0x00FF_DDDD;
const PINK_PALE: u32 = 0x00FF_EEEE;

// ---------------------------------------------------------------------------
// Low-level I/O
// ---------------------------------------------------------------------------

#[inline]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                     options(nomem, nostack, preserves_flags));
}

unsafe fn serial_putc(c: u8) {
    outb(0x3F8, c);
}

unsafe fn serial_write(s: *const c_char) {
    let mut p = s as *const u8;
    while ptr::read_volatile(p) != 0 {
        serial_putc(ptr::read_volatile(p));
        p = p.add(1);
    }
}

unsafe fn serial_hex64(v: u64) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    serial_write(b"0x\0".as_ptr() as *const c_char);
    for i in (0..16).rev() {
        serial_putc(DIGITS[((v >> (i * 4)) & 0xF) as usize]);
    }
}

unsafe fn halt_forever() -> ! {
    loop {
        core::arch::asm!("cli", "hlt", options(nomem, nostack));
    }
}

// ---------------------------------------------------------------------------
// Framebuffer drawing
// ---------------------------------------------------------------------------

unsafe fn fb() -> *mut LimineFramebuffer {
    // PANIC_FB is only written once, early in the panic path.
    PANIC_FB
}

unsafe fn put_pixel(x: u32, y: u32, color: u32) {
    let f = fb();
    if f.is_null() || x >= (*f).width as u32 || y >= (*f).height as u32 {
        return;
    }
    let base = (*f).address as *mut u8;
    let bytespp = (((*f).bpp as u32) + 7) / 8;
    let offset = (y as u64) * (*f).pitch + (x as u64) * bytespp as u64;
    match bytespp {
        4 => ptr::write_volatile(base.add(offset as usize) as *mut u32, color),
        3 => {
            ptr::write_volatile(base.add(offset as usize), (color & 0xFF) as u8);
            ptr::write_volatile(base.add(offset as usize + 1), ((color >> 8) & 0xFF) as u8);
            ptr::write_volatile(base.add(offset as usize + 2), ((color >> 16) & 0xFF) as u8);
        }
        2 => {
            let v = (((color >> 3) & 0x1F) | (((color >> 10) & 0x3F) << 5)
                | (((color >> 19) & 0x1F) << 11)) as u16;
            ptr::write_volatile(base.add(offset as usize) as *mut u16, v);
        }
        _ => {}
    }
}

unsafe fn draw_char(c: u8, x: u32, y: u32, fg: u32, _bg: u32) {
    if c > 127 {
        return;
    }
    let mut row = 0u32;
    while row < 16 {
        let glyph_row = font8x16[c as usize][row as usize];
        let mut col = 0u32;
        while col < 8 {
            let color = if (glyph_row & (1u8 << (7 - col))) != 0 { fg } else { RED_BG };
            put_pixel(x + col, y + row, color);
            col += 1;
        }
        row += 1;
    }
}

unsafe fn draw_string(s: *const c_char, x: u32, y: u32, fg: u32, bg: u32) {
    let margin = x;
    let mut cx = x;
    let mut cy = y;
    let mut p = s as *const u8;
    while ptr::read_volatile(p) != 0 {
        let c = ptr::read_volatile(p);
        if c == b'\n' {
            cx = margin;
            cy += 18;
        } else {
            draw_char(c, cx, cy, fg, bg);
            cx += 8;
        }
        p = p.add(1);
    }
}

unsafe fn draw_centered(s: *const c_char, y: u32, fg: u32) {
    let mut len = 0usize;
    let mut p = s as *const u8;
    while ptr::read_volatile(p) != 0 {
        len += 1;
        p = p.add(1);
    }
    let f = fb();
    if f.is_null() {
        return;
    }
    let x = ((*f).width as u32 / 2).wrapping_sub((len as u32) * 8 / 2);
    draw_string(s, x, y, fg, BLACK);
}

unsafe fn draw_hex64(value: u64, x: u32, y: u32, color: u32) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut buf = [0u8; 19];
    let mut i = 0usize;
    let mut shift = 60i32;
    while shift >= 0 {
        buf[i] = DIGITS[((value >> shift) & 0xF) as usize];
        i += 1;
        shift -= 4;
    }
    buf[i] = 0;
    draw_string(b"0x\0".as_ptr() as *const c_char, x, y, color, BLACK);
    draw_string(buf.as_ptr() as *const c_char, x + 16, y, color, BLACK);
}

unsafe fn fill_screen(color: u32) {
    let f = fb();
    if f.is_null() {
        return;
    }
    let width = (*f).width as u32;
    let height = (*f).height as u32;
    let mut y = 0u32;
    while y < height {
        let mut x = 0u32;
        while x < width {
            put_pixel(x, y, color);
            x += 1;
        }
        y += 1;
    }
}

unsafe fn render_header(reason: *const c_char) {
    draw_centered(b"KERNEL PANIC\0".as_ptr() as *const c_char, 28, WHITE);
    draw_string(b"CLONK has encountered a fatal kernel exception.\0".as_ptr() as *const c_char,
                32, 72, WHITE, BLACK);
    draw_string(b"Reason: \0".as_ptr() as *const c_char, 32, 110, PINK_LIGHT, BLACK);
    draw_string(reason, 32 + 8 * 8, 110, WHITE, BLACK);
}

unsafe fn render_exception_details(name: *const c_char, vector: u8, error_code: u64,
                                   rip: u64, cs: u64, rflags: u64, rsp: u64, ss: u64) {
    draw_string(b"Exception: \0".as_ptr() as *const c_char, 32, 150, PINK, BLACK);
    draw_string(name, 32 + 11 * 8, 150, WHITE, BLACK);

    draw_string(b"Vector: \0".as_ptr() as *const c_char, 32, 168, PINK, BLACK);
    draw_hex64(vector as u64, 32 + 9 * 8, 168, WHITE);

    draw_string(b"Error Code: \0".as_ptr() as *const c_char, 32, 186, PINK, BLACK);
    draw_hex64(error_code, 32 + 13 * 8, 186, WHITE);

    draw_string(b"RIP: \0".as_ptr() as *const c_char, 32, 214, PINK, BLACK);
    draw_hex64(rip, 32 + 7 * 8, 214, WHITE);

    draw_string(b"CS: \0".as_ptr() as *const c_char, 32, 232, PINK, BLACK);
    draw_hex64(cs, 32 + 6 * 8, 232, WHITE);

    draw_string(b"RFLAGS: \0".as_ptr() as *const c_char, 32, 250, PINK, BLACK);
    draw_hex64(rflags, 32 + 10 * 8, 250, WHITE);

    if rsp != 0 || ss != 0 {
        draw_string(b"RSP: \0".as_ptr() as *const c_char, 32, 268, PINK, BLACK);
        draw_hex64(rsp, 32 + 7 * 8, 268, WHITE);
        draw_string(b"SS: \0".as_ptr() as *const c_char, 32, 286, PINK, BLACK);
        draw_hex64(ss, 32 + 6 * 8, 286, WHITE);
    }

    draw_string(b"System halted. Manual restart required.\0".as_ptr() as *const c_char,
                32, 330, PINK_PALE, BLACK);
}

#[no_mangle]
pub unsafe extern "C" fn decode_page_error(error: u64, out: *mut PfDecode) {
    if out.is_null() {
        return;
    }
    (*out).present = (error & 0x1) != 0;
    (*out).write = (error & 0x2) != 0;
    (*out).user = (error & 0x4) != 0;
    (*out).reserved = (error & 0x8) != 0;
    (*out).instruction = (error & 0x10) != 0;
}

unsafe fn register_value(row: u32, col: u32, name: *const c_char, value: u64) {
    draw_string(name, col, row, PINK, BLACK);
    draw_hex64(value, col + 5 * 8, row, WHITE);
}

unsafe fn render_page_fault(fault_address: u64, error_code: u64, rip: u64, cs: u64,
                            rflags: u64, rsp: u64, _ss: u64, regs: *const CpuRegFrame) {
    let mut d = PfDecode { present: false, write: false, user: false, reserved: false, instruction: false };
    decode_page_error(error_code, &mut d);

    draw_string(b"Fault Address: \0".as_ptr() as *const c_char, 32, 200, PINK, BLACK);
    draw_hex64(fault_address, 32 + 15 * 8, 200, WHITE);

    draw_string(b"RIP:    \0".as_ptr() as *const c_char, 32, 218, PINK, BLACK);
    draw_hex64(rip, 32 + 9 * 8, 218, WHITE);
    draw_string(b"CS:     \0".as_ptr() as *const c_char, 32 + 26 * 8, 218, PINK, BLACK);
    draw_hex64(cs, 32 + 30 * 8, 218, WHITE);

    draw_string(b"RSP:    \0".as_ptr() as *const c_char, 32, 236, PINK, BLACK);
    draw_hex64(rsp, 32 + 9 * 8, 236, WHITE);
    draw_string(b"RFLAGS: \0".as_ptr() as *const c_char, 32 + 26 * 8, 236, PINK, BLACK);
    draw_hex64(rflags, 32 + 35 * 8, 236, WHITE);

    draw_string(b"Error Code: \0".as_ptr() as *const c_char, 32, 254, PINK, BLACK);
    draw_hex64(error_code, 32 + 13 * 8, 254, WHITE);

    draw_string(b"Present: \0".as_ptr() as *const c_char, 32, 282, PINK, BLACK);
    draw_string(if d.present { b"Yes\0".as_ptr() } else { b"No\0".as_ptr() } as *const c_char,
                32 + 9 * 8, 282, WHITE, BLACK);
    draw_string(b"Write: \0".as_ptr() as *const c_char, 32 + 20 * 8, 282, PINK, BLACK);
    draw_string(if d.write { b"Yes\0".as_ptr() } else { b"No\0".as_ptr() } as *const c_char,
                32 + 27 * 8, 282, WHITE, BLACK);
    draw_string(b"User: \0".as_ptr() as *const c_char, 32 + 38 * 8, 282, PINK, BLACK);
    draw_string(if d.user { b"Yes\0".as_ptr() } else { b"No\0".as_ptr() } as *const c_char,
                32 + 44 * 8, 282, WHITE, BLACK);

    draw_string(b"Reserved: \0".as_ptr() as *const c_char, 32, 300, PINK, BLACK);
    draw_string(if d.reserved { b"Yes\0".as_ptr() } else { b"No\0".as_ptr() } as *const c_char,
                32 + 10 * 8, 300, WHITE, BLACK);
    draw_string(b"Instruction: \0".as_ptr() as *const c_char, 32 + 24 * 8, 300, PINK, BLACK);
    draw_string(if d.instruction { b"Yes\0".as_ptr() } else { b"No\0".as_ptr() } as *const c_char,
                32 + 37 * 8, 300, WHITE, BLACK);

    if d.reserved {
        draw_string(b"Type: reserved-bit violation\0".as_ptr() as *const c_char, 32, 318, PINK_PALE, BLACK);
    } else if !d.present {
        draw_string(b"Type: page not present\0".as_ptr() as *const c_char, 32, 318, PINK_PALE, BLACK);
    } else {
        draw_string(b"Type: protection violation (page present)\0".as_ptr() as *const c_char,
                    32, 318, PINK_PALE, BLACK);
    }

    draw_string(b"CPU register snapshot at fault:\0".as_ptr() as *const c_char, 32, 352, PINK_LIGHT, BLACK);

    const LX: u32 = 32;
    const RX: u32 = 32 + 36 * 8;

    let r = |off: usize| -> u64 {
        if regs.is_null() { 0 } else { ptr::read_volatile((regs as *const u8).add(off) as *const u64) }
    };

    register_value(374, LX, b"RAX  \0".as_ptr() as *const c_char, r(0));
    register_value(374, RX, b"RBX  \0".as_ptr() as *const c_char, r(8));
    register_value(392, LX, b"RCX  \0".as_ptr() as *const c_char, r(16));
    register_value(392, RX, b"RDX  \0".as_ptr() as *const c_char, r(24));
    register_value(410, LX, b"RSI  \0".as_ptr() as *const c_char, r(32));
    register_value(410, RX, b"RDI  \0".as_ptr() as *const c_char, r(40));
    register_value(428, LX, b"RBP  \0".as_ptr() as *const c_char, r(48));
    register_value(428, RX, b"R8   \0".as_ptr() as *const c_char, r(56));
    register_value(446, LX, b"R9   \0".as_ptr() as *const c_char, r(64));
    register_value(446, RX, b"R10  \0".as_ptr() as *const c_char, r(72));
    register_value(464, LX, b"R11  \0".as_ptr() as *const c_char, r(80));
    register_value(464, RX, b"R12  \0".as_ptr() as *const c_char, r(88));
    register_value(482, LX, b"R13  \0".as_ptr() as *const c_char, r(96));
    register_value(482, RX, b"R14  \0".as_ptr() as *const c_char, r(104));
    register_value(500, LX, b"R15  \0".as_ptr() as *const c_char, r(112));

    draw_string(b"System halted. Manual restart required.\0".as_ptr() as *const c_char,
                32, 552, PINK_PALE, BLACK);
}

// ---------------------------------------------------------------------------
// Public panic entry points (C ABI)
// ---------------------------------------------------------------------------

unsafe fn base_revision_supported() -> bool {
    ptr::read_volatile(limine_base_revision.as_ptr().add(2)) == 0
}

unsafe fn acquire_framebuffer() -> bool {
    let req = &framebuffer_request;
    let resp = req.response;
    if resp.is_null() || (*resp).framebuffer_count < 1 || (*resp).framebuffers.is_null() {
        let fb_ptr = crate::io::vt::vt_framebuffer();
        if fb_ptr.is_null() || (*fb_ptr).address.is_null() {
            return false;
        }
        PANIC_FB = fb_ptr;
        return true;
    }
    let fb_ptr = *(*resp).framebuffers;
    if fb_ptr.is_null() {
        return false;
    }
    PANIC_FB = fb_ptr;
    true
}

#[no_mangle]
pub unsafe extern "C" fn kernel_panic_exception(reason: *const c_char, vector: u8,
                                                name: *const c_char, error_code: u64,
                                                rip: u64, cs: u64, rflags: u64,
                                                rsp: u64, ss: u64) {
    serial_write(b"PANIC: \0".as_ptr() as *const c_char);
    serial_write(reason);
    serial_write(b"\nVector: \0".as_ptr() as *const c_char);
    serial_hex64(vector as u64);
    serial_write(b" Error: \0".as_ptr() as *const c_char);
    serial_hex64(error_code);
    serial_write(b" RIP: \0".as_ptr() as *const c_char);
    serial_hex64(rip);
    serial_write(b"\n\0".as_ptr() as *const c_char);

    if !base_revision_supported() || !acquire_framebuffer() {
        halt_forever();
    }

    fill_screen(RED_BG);
    render_header(reason);
    render_exception_details(name, vector, error_code, rip, cs, rflags, rsp, ss);
    halt_forever();
}

#[no_mangle]
pub unsafe extern "C" fn kernel_panic_page_fault(reason: *const c_char, vector: u8,
                                                 name: *const c_char, error_code: u64,
                                                 fault_address: u64, rip: u64, cs: u64,
                                                 rflags: u64, rsp: u64, ss: u64,
                                                 regs: *const CpuRegFrame) {
    serial_write(b"PANIC: \0".as_ptr() as *const c_char);
    serial_write(reason);
    serial_write(b"\nFault addr: \0".as_ptr() as *const c_char);
    serial_hex64(fault_address);
    serial_write(b" Error: \0".as_ptr() as *const c_char);
    serial_hex64(error_code);
    serial_write(b" RIP: \0".as_ptr() as *const c_char);
    serial_hex64(rip);
    serial_write(b"\n\0".as_ptr() as *const c_char);

    if !base_revision_supported() || !acquire_framebuffer() {
        halt_forever();
    }

    fill_screen(RED_BG);
    render_header(reason);
    draw_string(b"Exception: \0".as_ptr() as *const c_char, 32, 150, PINK, BLACK);
    draw_string(name, 32 + 11 * 8, 150, WHITE, BLACK);
    draw_string(b"Vector: \0".as_ptr() as *const c_char, 32, 168, PINK, BLACK);
    draw_hex64(vector as u64, 32 + 9 * 8, 168, WHITE);
    render_page_fault(fault_address, error_code, rip, cs, rflags, rsp, ss, regs);
    halt_forever();
}

#[no_mangle]
pub unsafe extern "C" fn kernel_panic(reason: *const c_char) {
    kernel_panic_exception(reason, 0, b"Kernel Panic\0".as_ptr() as *const c_char,
                           0, 0, 0, 0, 0, 0);
}
