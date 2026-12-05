#include "kernel/vt.h"

#include <stdbool.h>
#include <stddef.h>

#include "graphics/font.h"
#include "lib/mem.h"

/*
 * Each virtual terminal keeps its own character grid.  The framebuffer is
 * only a view of the active terminal; switching consoles redraws that view
 * from the saved grid instead of clearing or overwriting another console.
 */
#define VT_MAX_COLS 160U
#define VT_MAX_ROWS 64U
#define VT_CELL_WIDTH 8U
#define VT_LINE_HEIGHT 18U
#define VT_MARGIN_X 10U
#define VT_MARGIN_Y 10U

typedef struct {
    uint8_t text[VT_MAX_ROWS][VT_MAX_COLS];
    uint32_t color[VT_MAX_ROWS][VT_MAX_COLS];
    uint32_t cursor_column;
    uint32_t cursor_row;
} vt_screen;

static struct limine_framebuffer *vt_framebuffer;
static uint32_t vt_columns;
static uint32_t vt_rows;
static uint32_t vt_active_screen;
static vt_screen vt_screens[CLONK_VT_COUNT];

static bool vt_valid(uint32_t tty) { return tty < CLONK_VT_COUNT; }

static void vt_clear_screen_state(vt_screen *screen) {
    if (screen == NULL) return;
    memset(screen->text, ' ', sizeof(screen->text));
    memset(screen->color, 0, sizeof(screen->color));
    screen->cursor_column = 0U;
    screen->cursor_row = 0U;
}

static void vt_blank_cell(vt_screen *screen, uint32_t row, uint32_t column) {
    screen->text[row][column] = (uint8_t)' ';
    screen->color[row][column] = 0U;
}

static void vt_put_pixel(uint32_t x, uint32_t y, uint32_t color) {
    volatile uint8_t *fb = (volatile uint8_t *)vt_framebuffer->address;
    uint64_t offset = (uint64_t)y * vt_framebuffer->pitch + (uint64_t)x * ((vt_framebuffer->bpp + 7U) / 8U);
    uint32_t bytespp = (vt_framebuffer->bpp + 7U) / 8U;
    if (bytespp == 4U) {
        *(volatile uint32_t *)(fb + offset) = color;
    } else if (bytespp == 3U) {
        fb[offset + 0] = (uint8_t)(color & 0xFFU);
        fb[offset + 1] = (uint8_t)((color >> 8) & 0xFFU);
        fb[offset + 2] = (uint8_t)((color >> 16) & 0xFFU);
    } else if (bytespp == 2U) {
        /* VGA-like 16bpp fallback (not expected for GUI path). */
        uint16_t v = (uint16_t)(((color >> 3) & 0x1FU) | (((color >> 10) & 0x3FU) << 5) | (((color >> 19) & 0x1FU) << 11));
        *(volatile uint16_t *)(fb + offset) = v;
    }
}

static void vt_draw_cell(uint32_t tty, uint32_t row, uint32_t column) {
    if (!vt_valid(tty) || vt_framebuffer == NULL) return;
    if (row >= vt_rows || column >= vt_columns) return;

    uint32_t x = VT_MARGIN_X + column * VT_CELL_WIDTH;
    uint32_t y = VT_MARGIN_Y + row * VT_LINE_HEIGHT;
    if (x > vt_framebuffer->width || vt_framebuffer->width - x < VT_CELL_WIDTH ||
        y > vt_framebuffer->height || vt_framebuffer->height - y < 16U) {
        return;
    }

    uint8_t character = vt_screens[tty].text[row][column];
    uint32_t foreground = vt_screens[tty].color[row][column];

    for (uint32_t glyph_row = 0U; glyph_row < 16U; ++glyph_row) {
        uint8_t glyph = font8x16[character][glyph_row];
        for (uint32_t glyph_column = 0U; glyph_column < VT_CELL_WIDTH; ++glyph_column) {
            uint32_t color = (glyph & (1U << (7U - glyph_column))) ? foreground : 0U;
            vt_put_pixel(x + glyph_column, y + glyph_row, color);
        }
    }
}

void vt_redraw(uint32_t tty) {
    if (!vt_valid(tty) || vt_framebuffer == NULL) return;

    /* Clear screen. */
    volatile uint8_t *fb = (volatile uint8_t *)vt_framebuffer->address;
    uint64_t total = (uint64_t)vt_framebuffer->pitch * (uint64_t)vt_framebuffer->height;
    for (uint64_t i = 0; i < total; ++i) fb[i] = 0;

    for (uint32_t row = 0U; row < vt_rows; ++row) {
        for (uint32_t column = 0U; column < vt_columns; ++column) {
            vt_draw_cell(tty, row, column);
        }
    }
}

static void vt_scroll(uint32_t tty) {
    vt_screen *screen = &vt_screens[tty];
    if (vt_rows == 0U) return;

    for (uint32_t row = 0U; row + 1U < vt_rows; ++row) {
        memcpy(screen->text[row], screen->text[row + 1U], vt_columns);
        memcpy(screen->color[row], screen->color[row + 1U],
               vt_columns * sizeof(uint32_t));
    }
    for (uint32_t column = 0U; column < vt_columns; ++column) {
        vt_blank_cell(screen, vt_rows - 1U, column);
    }
    screen->cursor_row = vt_rows - 1U;
    if (tty == vt_active_screen) vt_redraw(tty);
}

void vt_init(struct limine_framebuffer *framebuffer) {
    vt_framebuffer = framebuffer;
    vt_columns = 1U;
    vt_rows = 1U;
    vt_active_screen = CLONK_VT_KERNEL;

    if (vt_framebuffer != NULL) {
        uint32_t usable_width = vt_framebuffer->width > (VT_MARGIN_X * 2U)
            ? vt_framebuffer->width - (VT_MARGIN_X * 2U)
            : VT_CELL_WIDTH;
        uint32_t usable_height = vt_framebuffer->height > (VT_MARGIN_Y * 2U)
            ? vt_framebuffer->height - (VT_MARGIN_Y * 2U)
            : 16U;
        vt_columns = usable_width / VT_CELL_WIDTH;
        vt_rows = usable_height / VT_LINE_HEIGHT;
        if (vt_columns < 1U) vt_columns = 1U;
        if (vt_rows < 1U) vt_rows = 1U;
        if (vt_columns > VT_MAX_COLS) vt_columns = VT_MAX_COLS;
        if (vt_rows > VT_MAX_ROWS) vt_rows = VT_MAX_ROWS;
    }

    for (uint32_t tty = 0U; tty < CLONK_VT_COUNT; ++tty) {
        vt_clear_screen_state(&vt_screens[tty]);
    }
    vt_redraw(vt_active_screen);
}

void vt_set_active(uint32_t tty) {
    if (!vt_valid(tty) || tty == vt_active_screen) return;
    vt_active_screen = tty;
    vt_redraw(tty);
}

uint32_t vt_active(void) { return vt_active_screen; }

void vt_putc(uint32_t tty, char character, uint32_t color) {
    if (!vt_valid(tty)) return;
    vt_screen *screen = &vt_screens[tty];

    if (character == '\r') {
        screen->cursor_column = 0U;
        return;
    }
    if (character == '\n') {
        screen->cursor_column = 0U;
        if (screen->cursor_row + 1U >= vt_rows) {
            vt_scroll(tty);
        } else {
            ++screen->cursor_row;
        }
        return;
    }
    if (character == '\t') {
        uint32_t spaces = 4U - (screen->cursor_column % 4U);
        for (uint32_t i = 0U; i < spaces; ++i) {
            vt_putc(tty, ' ', color);
        }
        return;
    }
    if ((unsigned char)character < 0x20U || (unsigned char)character > 0x7EU) {
        return;
    }
    if (screen->cursor_column >= vt_columns) {
        vt_putc(tty, '\n', color);
    }

    uint32_t row = screen->cursor_row;
    uint32_t column = screen->cursor_column;
    screen->text[row][column] = (uint8_t)character;
    screen->color[row][column] = color;
    ++screen->cursor_column;

    if (tty == vt_active_screen) vt_draw_cell(tty, row, column);
}

void vt_putc_active(char character, uint32_t color) {
    vt_putc(vt_active_screen, character, color);
}

void vt_backspace(uint32_t tty) {
    if (!vt_valid(tty)) return;
    vt_screen *screen = &vt_screens[tty];
    if (screen->cursor_column == 0U) return;

    --screen->cursor_column;
    uint32_t row = screen->cursor_row;
    uint32_t column = screen->cursor_column;
    vt_blank_cell(screen, row, column);
    if (tty == vt_active_screen) vt_draw_cell(tty, row, column);
}

void vt_backspace_active(void) { vt_backspace(vt_active_screen); }

void vt_clear(uint32_t tty) {
    if (!vt_valid(tty)) return;
    vt_clear_screen_state(&vt_screens[tty]);
    if (tty == vt_active_screen) vt_redraw(tty);
}

void vt_clear_active(void) { vt_clear(vt_active_screen); }
