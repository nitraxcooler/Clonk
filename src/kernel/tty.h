#ifndef CLONK_TTY_H
#define CLONK_TTY_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define TTY_LINE_LIMIT 256U
#define TTY_INPUT_LIMIT 512U

void tty_init(void);
void tty_set_echo(bool enabled);
void tty_reset_line(void);
bool tty_handle_keypress(char key);
bool tty_has_pending_input(void);
bool tty_try_read_char(char *out);

#endif
