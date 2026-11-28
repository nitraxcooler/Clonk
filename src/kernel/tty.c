#include "kernel/tty.h"

#include <stddef.h>
#include <stdint.h>

#define TTY_QUEUE_SIZE 512U

static char tty_line[TTY_LINE_LIMIT];
static size_t tty_line_len;
static char tty_input_queue[TTY_QUEUE_SIZE];
static size_t tty_queue_head;
static size_t tty_queue_tail;
static bool tty_echo_enabled = true;

static void tty_queue_char(char ch) {
    size_t next = (tty_queue_head + 1U) % TTY_QUEUE_SIZE;
    if (next == tty_queue_tail) return;
    tty_input_queue[tty_queue_head] = ch;
    tty_queue_head = next;
}

static bool tty_dequeue_char(char *out) {
    if (tty_queue_tail == tty_queue_head) return false;
    *out = tty_input_queue[tty_queue_tail];
    tty_queue_tail = (tty_queue_tail + 1U) % TTY_QUEUE_SIZE;
    return true;
}

static void tty_emit_char(char ch) {
    extern void kputc(char c, uint32_t fg_color);
    if (ch == '\n') {
        kputc('\n', 0xFFFFFFU);
        return;
    }
    kputc(ch, 0xFFFFFFU);
}

void tty_init(void) {
    tty_queue_head = 0U;
    tty_queue_tail = 0U;
    tty_line_len = 0U;
    tty_echo_enabled = true;
    tty_line[0] = '\0';
}

void tty_set_echo(bool enabled) {
    tty_echo_enabled = enabled;
}

void tty_reset_line(void) {
    tty_line_len = 0U;
    tty_line[0] = '\0';
}

bool tty_handle_keypress(char key) {
    if (key == '\0') return false;

    if (key == '\b') {
        if (tty_line_len > 0U) {
            --tty_line_len;
            tty_line[tty_line_len] = '\0';
            if (tty_echo_enabled) {
                extern void kbackspace(void);
                kbackspace();
            }
        }
        return true;
    }

    if (key == '\n' || key == '\r') {
        if (tty_echo_enabled) tty_emit_char('\n');
        for (size_t i = 0; i < tty_line_len; ++i) {
            tty_queue_char(tty_line[i]);
        }
        tty_queue_char('\n');
        tty_reset_line();
        return true;
    }

    if (key >= 0x20 && key < 0x7F && tty_line_len + 1U < TTY_LINE_LIMIT) {
        tty_line[tty_line_len++] = key;
        tty_line[tty_line_len] = '\0';
        if (tty_echo_enabled) tty_emit_char(key);
        return true;
    }

    return false;
}

bool tty_has_pending_input(void) {
    return tty_queue_tail != tty_queue_head;
}

bool tty_try_read_char(char *out) {
    if (out == NULL) return false;
    return tty_dequeue_char(out);
}
