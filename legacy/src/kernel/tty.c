#include "kernel/tty.h"

#include <stddef.h>

#include "lib/mem.h"

#define TTY_QUEUE_SIZE 512U

static char tty_input_queue[CLONK_VT_COUNT][TTY_QUEUE_SIZE];
static uint16_t tty_queue_head[CLONK_VT_COUNT];
static uint16_t tty_queue_tail[CLONK_VT_COUNT];

void tty_init(void) {
    memset(tty_input_queue, 0, sizeof(tty_input_queue));
    memset(tty_queue_head, 0, sizeof(tty_queue_head));
    memset(tty_queue_tail, 0, sizeof(tty_queue_tail));
    vt_set_active(CLONK_VT_KERNEL);
}

uint32_t tty_active_index(void) { return vt_active(); }

void tty_switch(uint32_t tty) { vt_set_active(tty); }

bool tty_queue_char(uint32_t tty, char character) {
    if (tty >= CLONK_VT_COUNT || character == '\0') return false;
    uint16_t next = (uint16_t)((tty_queue_head[tty] + 1U) % TTY_QUEUE_SIZE);
    if (next == tty_queue_tail[tty]) return false;
    tty_input_queue[tty][tty_queue_head[tty]] = character;
    tty_queue_head[tty] = next;
    return true;
}

bool tty_try_read_char(uint32_t tty, char *out) {
    if (out == NULL || tty >= CLONK_VT_COUNT) return false;
    if (tty_queue_tail[tty] == tty_queue_head[tty]) return false;
    *out = tty_input_queue[tty][tty_queue_tail[tty]];
    tty_queue_tail[tty] =
        (uint16_t)((tty_queue_tail[tty] + 1U) % TTY_QUEUE_SIZE);
    return true;
}

bool tty_has_pending_input(uint32_t tty) {
    if (tty >= CLONK_VT_COUNT) return false;
    return tty_queue_tail[tty] != tty_queue_head[tty];
}

bool tty_any_pending_input(void) {
    for (uint32_t tty = 0U; tty < CLONK_VT_COUNT; ++tty) {
        if (tty_has_pending_input(tty)) return true;
    }
    return false;
}
