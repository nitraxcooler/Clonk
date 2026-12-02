#ifndef CLONK_KERNEL_VT_H
#define CLONK_KERNEL_VT_H

#include <stdint.h>

#include "boot/limine.h"

#define CLONK_VT_COUNT 4U
#define CLONK_VT_KERNEL 0U
#define CLONK_VT_USER   1U

void vt_init(struct limine_framebuffer *framebuffer);
void vt_set_active(uint32_t tty);
uint32_t vt_active(void);

void vt_putc(uint32_t tty, char character, uint32_t color);
void vt_putc_active(char character, uint32_t color);
void vt_backspace(uint32_t tty);
void vt_backspace_active(void);
void vt_clear(uint32_t tty);
void vt_clear_active(void);
void vt_redraw(uint32_t tty);

#endif
