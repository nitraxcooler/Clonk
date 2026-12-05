#ifndef CLONK_TTY_H
#define CLONK_TTY_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "kernel/vt.h"

#define TTY_LINE_LIMIT 256U
#define TTY_INPUT_LIMIT 512U

void tty_init(void);
uint32_t tty_active_index(void);
void tty_switch(uint32_t tty);

bool tty_queue_char(uint32_t tty, char character);
bool tty_try_read_char(uint32_t tty, char *out);
bool tty_has_pending_input(uint32_t tty);
bool tty_any_pending_input(void);

#endif
