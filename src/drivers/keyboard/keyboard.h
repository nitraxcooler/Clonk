#ifndef CLONK_KEYBOARD_H
#define CLONK_KEYBOARD_H

#include <stdbool.h>
#include <stdint.h>

void keyboard_init(void);
void keyboard_handler(void);
void keyboard_set_user_mode(bool active);
bool keyboard_has_pending_char(void);
bool keyboard_try_read_char(uint32_t tty, char *character_out);
bool keyboard_read_user_char(uint64_t user_buffer, uint64_t *saved_frame,
                            char *character_out);
void keyboard_process_pending(void);
void keyboard_wait_for_event(void);
bool keyboard_take_user_respawn_request(void);

#endif
