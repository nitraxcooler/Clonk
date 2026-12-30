//! Virtual terminals.
//!
//! Rust port of `src/kernel/vt.c`.  Each terminal owns a character/colour
//! grid; the framebuffer is only a view of the active terminal, so switching
//! consoles redraws from the saved grid.

use core::ffi::c_char;
use core::ptr;

use crate::kpanic::LimineFramebuffer;

pub const VT_COUNT: u32 = 4;
pub const VT_KERNEL: u32 = 0;
pub const VT_USER: u32 = 1;

const MAX_COLS: usize = 160;
const MAX_ROWS: usize = 64;
const CELL_WIDTH: u32 = 8;
const LINE_HEIGHT: u32 = 18;
const MARGIN_X: u32 = 10;
const MARGIN_Y: u32 = 10;

#[derive(Clone, Copy)]
struct VtScreen {
    text: [[u8; MAX_COLS]; MAX_ROWS],
    color: [[u32; MAX_COLS]; MAX_ROWS],
    cursor_column: u32,
    cursor_row: u32,
}

impl VtScreen {
    const ZERO: VtScreen = VtScreen {
        text: [[0; MAX_COLS]; MAX_ROWS],
        color: [[0; MAX_COLS]; MAX_ROWS],
        cursor_column: 0,
        cursor_row: 0,
    };
}

static mut VT_FRAMEBUFFER: *mut LimineFramebuffer = ptr::null_mut();
static mut VT_COLUMNS: u32 = 0;
static mut VT_ROWS: u32 = 0;
static mut VT_ACTIVE_SCREEN: u32 = 0;
static mut VT_SCREENS: [VtScreen; VT_COUNT as usize] = [VtScreen::ZERO; VT_COUNT as usize];

extern "C" {
    static font8x16: [[u8; 16]; 128];
}

#[inline]
fn valid(tty: u32) -> bool {
    tty < VT_COUNT
}

unsafe fn screen(tty: u32) -> *mut VtScreen {
    (ptr::addr_of_mut!(VT_SCREENS) as *mut VtScreen).add(tty as usize)
}

unsafe fn clear_screen_state(s: *mut VtScreen) {
    if s.is_null() {
        return;
    }
    ptr::write_bytes((*s).text.as_mut_ptr() as *mut u8, b' ' as u8,
                     core::mem::size_of_val(&(*s).text));
    ptr::write_bytes((*s).color.as_mut_ptr() as *mut u8, 0,
                     core::mem::size_of_val(&(*s).color));
    (*s).cursor_column = 0;
    (*s).cursor_row = 0;
}

unsafe fn blank_cell(s: *mut VtScreen, row: u32, column: u32) {
    (*s).text[row as usize][column as usize] = b' ';
    (*s).color[row as usize][column as usize] = 0;
}

unsafe fn put_pixel(x: u32, y: u32, color: u32) {
    let fb = VT_FRAMEBUFFER;
    if fb.is_null() {
        return;
    }
    let base = (*fb).address as *mut u8;
    let bytespp = ((*fb).bpp as u32 + 7) / 8;
    let offset = (y as u64) * (*fb).pitch + (x as u64) * bytespp as u64;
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

unsafe fn draw_cell(tty: u32, row: u32, column: u32) {
    if !valid(tty) || VT_FRAMEBUFFER.is_null() {
        return;
    }
    if row >= VT_ROWS || column >= VT_COLUMNS {
        return;
    }

    let x = MARGIN_X + column * CELL_WIDTH;
    let y = MARGIN_Y + row * LINE_HEIGHT;
    let width = (*VT_FRAMEBUFFER).width as u32;
    let height = (*VT_FRAMEBUFFER).height as u32;
    if x > width || width - x < CELL_WIDTH || y > height || height - y < 16 {
        return;
    }

    let s = screen(tty);
    let character = (*s).text[row as usize][column as usize];
    let foreground = (*s).color[row as usize][column as usize];

    let mut glyph_row = 0u32;
    while glyph_row < 16 {
        let glyph = font8x16[(character as usize) & 0x7F][glyph_row as usize];
        let mut glyph_column = 0u32;
        while glyph_column < CELL_WIDTH {
            let color = if (glyph & (1u8 << (7 - glyph_column))) != 0 { foreground } else { 0 };
            put_pixel(x + glyph_column, y + glyph_row, color);
            glyph_column += 1;
        }
        glyph_row += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn vt_redraw(tty: u32) {
    if !valid(tty) || VT_FRAMEBUFFER.is_null() {
        return;
    }

    let base = (*VT_FRAMEBUFFER).address as *mut u8;
    let total = (*VT_FRAMEBUFFER).pitch * (*VT_FRAMEBUFFER).height;
    let mut i = 0u64;
    while i < total {
        ptr::write_volatile(base.add(i as usize), 0);
        i += 1;
    }

    let mut row = 0u32;
    while row < VT_ROWS {
        let mut column = 0u32;
        while column < VT_COLUMNS {
            draw_cell(tty, row, column);
            column += 1;
        }
        row += 1;
    }
}

unsafe fn scroll(tty: u32) {
    let s = screen(tty);
    if VT_ROWS == 0 {
        return;
    }

    let mut row = 0u32;
    while row + 1 < VT_ROWS {
        let src = row + 1;
        ptr::copy_nonoverlapping(
            (*s).text[src as usize].as_ptr(),
            (*s).text[row as usize].as_mut_ptr(),
            VT_COLUMNS as usize,
        );
        ptr::copy_nonoverlapping(
            (*s).color[src as usize].as_ptr(),
            (*s).color[row as usize].as_mut_ptr(),
            VT_COLUMNS as usize,
        );
        row += 1;
    }
    let mut column = 0u32;
    while column < VT_COLUMNS {
        blank_cell(s, VT_ROWS - 1, column);
        column += 1;
    }
    (*s).cursor_row = VT_ROWS - 1;
    if tty == VT_ACTIVE_SCREEN {
        vt_redraw(tty);
    }
}

#[no_mangle]
pub unsafe extern "C" fn vt_framebuffer() -> *mut LimineFramebuffer {
    VT_FRAMEBUFFER
}

#[no_mangle]
pub unsafe extern "C" fn vt_init(framebuffer: *mut LimineFramebuffer) {
    VT_FRAMEBUFFER = framebuffer;
    VT_COLUMNS = 1;
    VT_ROWS = 1;
    VT_ACTIVE_SCREEN = VT_KERNEL;

    if !VT_FRAMEBUFFER.is_null() {
        let width = (*VT_FRAMEBUFFER).width as u32;
        let height = (*VT_FRAMEBUFFER).height as u32;
        let usable_width = if width > MARGIN_X * 2 { width - MARGIN_X * 2 } else { CELL_WIDTH };
        let usable_height = if height > MARGIN_Y * 2 { height - MARGIN_Y * 2 } else { 16 };
        VT_COLUMNS = usable_width / CELL_WIDTH;
        VT_ROWS = usable_height / LINE_HEIGHT;
        if VT_COLUMNS < 1 { VT_COLUMNS = 1; }
        if VT_ROWS < 1 { VT_ROWS = 1; }
        if VT_COLUMNS > MAX_COLS as u32 { VT_COLUMNS = MAX_COLS as u32; }
        if VT_ROWS > MAX_ROWS as u32 { VT_ROWS = MAX_ROWS as u32; }
    }

    let mut tty = 0u32;
    while tty < VT_COUNT {
        clear_screen_state(screen(tty));
        tty += 1;
    }
    vt_redraw(VT_ACTIVE_SCREEN);
}

#[no_mangle]
pub unsafe extern "C" fn vt_set_active(tty: u32) {
    if !valid(tty) || tty == VT_ACTIVE_SCREEN {
        return;
    }
    VT_ACTIVE_SCREEN = tty;
    vt_redraw(tty);
}

#[no_mangle]
pub unsafe extern "C" fn vt_active() -> u32 {
    VT_ACTIVE_SCREEN
}

#[no_mangle]
pub unsafe extern "C" fn vt_putc(tty: u32, character: c_char, color: u32) {
    if !valid(tty) {
        return;
    }
    let ch = character as u8;
    let s = screen(tty);

    if ch == b'\r' {
        (*s).cursor_column = 0;
        return;
    }
    if ch == b'\n' {
        (*s).cursor_column = 0;
        if (*s).cursor_row + 1 >= VT_ROWS {
            scroll(tty);
        } else {
            (*s).cursor_row += 1;
        }
        return;
    }
    if ch == b'\t' {
        let spaces = 4 - ((*s).cursor_column % 4);
        let mut i = 0;
        while i < spaces {
            vt_putc(tty, b' ' as c_char, color);
            i += 1;
        }
        return;
    }
    if ch < 0x20 || ch > 0x7E {
        return;
    }
    if (*s).cursor_column >= VT_COLUMNS {
        vt_putc(tty, b'\n' as c_char, color);
    }

    let row = (*s).cursor_row;
    let column = (*s).cursor_column;
    (*s).text[row as usize][column as usize] = ch;
    (*s).color[row as usize][column as usize] = color;
    (*s).cursor_column += 1;

    if tty == VT_ACTIVE_SCREEN {
        draw_cell(tty, row, column);
    }
}

#[no_mangle]
pub unsafe extern "C" fn vt_putc_active(character: c_char, color: u32) {
    vt_putc(VT_ACTIVE_SCREEN, character, color);
}

#[no_mangle]
pub unsafe extern "C" fn vt_backspace(tty: u32) {
    if !valid(tty) {
        return;
    }
    let s = screen(tty);
    if (*s).cursor_column == 0 {
        return;
    }
    (*s).cursor_column -= 1;
    let row = (*s).cursor_row;
    let column = (*s).cursor_column;
    blank_cell(s, row, column);
    if tty == VT_ACTIVE_SCREEN {
        draw_cell(tty, row, column);
    }
}

#[no_mangle]
pub unsafe extern "C" fn vt_backspace_active() {
    vt_backspace(VT_ACTIVE_SCREEN);
}

#[no_mangle]
pub unsafe extern "C" fn vt_clear(tty: u32) {
    if !valid(tty) {
        return;
    }
    clear_screen_state(screen(tty));
    if tty == VT_ACTIVE_SCREEN {
        vt_redraw(tty);
    }
}

#[no_mangle]
pub unsafe extern "C" fn vt_clear_active() {
    vt_clear(VT_ACTIVE_SCREEN);
}
