#include "keyboard.h"

#include <stddef.h>
#include <stdint.h>

#include "arch/x86_64/io.h"
#include "kernel/process.h"
#include "kernel/tty.h"
#include "kernel/vt.h"
#include "shell/shell.h"

extern void kputc(char c, uint32_t fg_color);
extern void kprint(const char *text, uint32_t fg_color);
extern void kbackspace(void);

static volatile bool user_mode_active;
static volatile bool user_respawn_requested;
static bool shift_pressed;
static bool arrow_prefix;
static char kernel_line[CLONK_VT_COUNT][TTY_LINE_LIMIT];
static size_t kernel_line_length[CLONK_VT_COUNT];
static bool kernel_esc_state[CLONK_VT_COUNT];
static uint8_t kernel_esc_len[CLONK_VT_COUNT];
static int kernel_history_nav[CLONK_VT_COUNT];
static char kernel_history_draft[CLONK_VT_COUNT][TTY_LINE_LIMIT];

static const char scancode_ascii[128] = {
   0, 27, '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '-', '=', '\b',
   '\t', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p', '[', ']', '\n',
   0, 'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', ';', '\'', '`',
   0, '\\', 'z', 'x', 'c', 'v', 'b', 'n', 'm', ',', '.', '/', 0,
   '*', 0, ' '
};

static char shifted_ascii(char character) {
    if (character >= 'a' && character <= 'z') {
        return (char)(character - 'a' + 'A');
    }
    switch (character) {
        case '1': return '!';
        case '2': return '@';
        case '3': return '#';
        case '4': return '$';
        case '5': return '%';
        case '6': return '^';
        case '7': return '&';
        case '8': return '*';
        case '9': return '(';
        case '0': return ')';
        case '-': return '_';
        case '=': return '+';
        case '[': return '{';
        case ']': return '}';
        case '\\': return '|';
        case ';': return ':';
        case '\'': return '"';
        case '`': return '~';
        case ',': return '<';
        case '.': return '>';
        case '/': return '?';
        default: return character;
    }
}

static uint64_t irq_save_disable(void) {
   uint64_t flags;
   __asm__ volatile ("pushfq; popq %0; cli"
                     : "=r"(flags) : : "memory");
   return flags;
}

static void irq_restore(uint64_t flags) {
   __asm__ volatile ("pushq %0; popfq" : : "r"(flags) : "memory", "cc");
}

static void keyboard_serial_write(const char *text) {
   while (*text != '\0') outb(0x3F8, (uint8_t)*text++);
}

static void keyboard_serial_decimal(uint32_t value) {
   char digits[10];
   size_t count = 0U;
   do {
       digits[count++] = (char)('0' + (value % 10U));
       value /= 10U;
   } while (value != 0U);
   while (count != 0U) outb(0x3F8, (uint8_t)digits[--count]);
}

bool keyboard_take_user_respawn_request(void) {
   if (!user_respawn_requested) return false;
   user_respawn_requested = false;
   return true;
}

void keyboard_init(void) {
   while (inb(0x64) & 2U) {}
   outb(0x64, 0xAE);
   while (inb(0x64) & 1U) {
       (void)inb(0x60);
   }
   for (uint32_t tty = 0U; tty < CLONK_VT_COUNT; ++tty) {
       kernel_line[tty][0] = '\0';
       kernel_line_length[tty] = 0U;
       kernel_esc_state[tty] = false;
       kernel_esc_len[tty] = 0U;
       kernel_history_nav[tty] = 0;
       kernel_history_draft[tty][0] = '\0';
   }
}

/* Replace the kernel shell's current line with the given text, erasing the
   on-screen line first so history navigation does not append. */
static void kernel_replace_line(uint32_t tty, const char *text) {
   while (kernel_line_length[tty] > 0U) {
       kbackspace();
       --kernel_line_length[tty];
   }
   size_t length = 0U;
   while (text[length] != '\0' && length < TTY_LINE_LIMIT - 1U) {
       kernel_line[tty][length] = text[length];
       kputc(text[length], 0x00FFFFU);
       ++length;
   }
   kernel_line_length[tty] = length;
   kernel_line[tty][length] = '\0';
}

static bool keyboard_function_key(uint8_t code, uint32_t *tty) {
   if (code < 0x3BU || code > 0x3EU) return false;
   *tty = (uint32_t)(code - 0x3BU);
   return *tty < CLONK_VT_COUNT;
}

void keyboard_handler(void) {
   uint8_t scancode = inb(0x60);
   outb(0x20, 0x20);

   uint8_t code = scancode & 0x7FU;
   bool released = (scancode & 0x80U) != 0U;
   if (code == 0x2AU || code == 0x36U) {
       shift_pressed = !released;
       return;
   }
   /* Extended key sequences: E0 prefix, then AT scancode (0x48 up / 0x50 down). */
   if (scancode == 0xE0) {
       arrow_prefix = true;
       return;
   }
   if (released) {
       arrow_prefix = false;
       return;
   }
   if (arrow_prefix && !released) {
       if (code == 0x48U || code == 0x52U || code == 0x72U) {
           /* Up arrow: queue ESC [ A */
           uint32_t tty = tty_active_index();
           if (user_mode_active && process_has_keyboard_waiters(tty)) {
               process_wake_keyboard_waiter(tty, '\x1b');
           } else {
               (void)tty_queue_char(tty, '\x1b');
           }
           if (user_mode_active && process_has_keyboard_waiters(tty)) {
               process_wake_keyboard_waiter(tty, '[');
           } else {
               (void)tty_queue_char(tty, '[');
           }
           if (user_mode_active && process_has_keyboard_waiters(tty)) {
               process_wake_keyboard_waiter(tty, 'A');
           } else {
               (void)tty_queue_char(tty, 'A');
           }
           arrow_prefix = false;
           return;
       } else if (code == 0x54U || code == 0x50U) {
           /* Down arrow: queue ESC [ B */
           uint32_t tty = tty_active_index();
           if (user_mode_active && process_has_keyboard_waiters(tty)) {
               process_wake_keyboard_waiter(tty, '\x1b');
           } else {
               (void)tty_queue_char(tty, '\x1b');
           }
           if (user_mode_active && process_has_keyboard_waiters(tty)) {
               process_wake_keyboard_waiter(tty, '[');
           } else {
               (void)tty_queue_char(tty, '[');
           }
           if (user_mode_active && process_has_keyboard_waiters(tty)) {
               process_wake_keyboard_waiter(tty, 'B');
           } else {
               (void)tty_queue_char(tty, 'B');
           }
           arrow_prefix = false;
           return;
       }
       arrow_prefix = false;
   }
   if (code >= 0x80U) return;

   uint64_t flags = irq_save_disable();

   uint32_t target_tty;
   if (keyboard_function_key(code, &target_tty)) {
       if (target_tty != tty_active_index()) {
           tty_switch(target_tty);
           keyboard_serial_write("TTY: switched to tty");
           keyboard_serial_decimal(target_tty + 1U);
           keyboard_serial_write("\n");
       }
       if (user_mode_active && target_tty != CLONK_VT_USER) {
           /* Hand off to the kernel shell on the newly focused tty.
            * Request termination from IRQ context; the next timer/syscall
            * return will switch away from the userspace process. */
           user_mode_active = false;
           user_respawn_requested = false;
           (void)process_request_terminate_current(0);
       } else if (!user_mode_active && target_tty == CLONK_VT_USER) {
           /* Ask the kernel loop to relaunch the userspace shell. */
           if (!user_respawn_requested) {
               user_respawn_requested = true;
           }
       }
       irq_restore(flags);
       return;
   }

   char character = scancode_ascii[code];
   if (shift_pressed) character = shifted_ascii(character);
   if (character != '\0') {
       uint32_t tty = tty_active_index();
       if (user_mode_active && process_has_keyboard_waiters(tty)) {
           process_wake_keyboard_waiter(tty, character);
       } else {
           (void)tty_queue_char(tty, character);
       }
   }

   irq_restore(flags);
}

void keyboard_set_user_mode(bool active) {
   uint64_t flags = irq_save_disable();
   user_mode_active = active;
   irq_restore(flags);
}

bool keyboard_has_pending_char(void) {
   return tty_has_pending_input(tty_active_index());
}

bool keyboard_try_read_char(uint32_t tty, char *character_out) {
   return tty_try_read_char(tty, character_out);
}

bool keyboard_read_user_char(uint64_t user_buffer, uint64_t *saved_frame,
                            char *character_out) {
   if (character_out == NULL || saved_frame == NULL) return false;
   uint64_t flags = irq_save_disable();
   if (tty_try_read_char(tty_active_index(), character_out)) {
       irq_restore(flags);
       return true;
   }
   if (!user_mode_active) {
       irq_restore(flags);
       return false;
   }
   if (!process_block_current_on_keyboard_wait(user_buffer, saved_frame)) {
       irq_restore(flags);
       return false;
   }
   irq_restore(flags);
   return false;
}

void keyboard_process_pending(void) {
   if (user_mode_active) return;

   uint32_t tty = tty_active_index();
   char character;
   if (!tty_try_read_char(tty, &character)) return;

   if (kernel_esc_state[tty]) {
       if (kernel_esc_len[tty] == 0U && character == '[') {
           kernel_esc_len[tty] = 1U;
           return;
       }
       if (kernel_esc_len[tty] == 1U) {
           if (character == 'A') {
               if (kernel_history_nav[tty] < shell_history_size()) {
                   if (kernel_history_nav[tty] == 0) {
                       for (size_t i = 0U; i < TTY_LINE_LIMIT; ++i) {
                           kernel_history_draft[tty][i] = kernel_line[tty][i];
                       }
                   }
                   ++kernel_history_nav[tty];
                   kernel_replace_line(tty, shell_history_entry(kernel_history_nav[tty] - 1));
               }
               kernel_esc_state[tty] = false;
               kernel_esc_len[tty] = 0U;
               return;
           }
           if (character == 'B') {
               if (kernel_history_nav[tty] > 0) {
                   --kernel_history_nav[tty];
                   if (kernel_history_nav[tty] == 0) {
                       kernel_replace_line(tty, kernel_history_draft[tty]);
                   } else {
                       kernel_replace_line(tty, shell_history_entry(kernel_history_nav[tty] - 1));
                   }
               }
               kernel_esc_state[tty] = false;
               kernel_esc_len[tty] = 0U;
               return;
           }
       }
       kernel_esc_state[tty] = false;
       kernel_esc_len[tty] = 0U;
       return;
   }
   if (character == '\x1b') {
       kernel_esc_state[tty] = true;
       kernel_esc_len[tty] = 0U;
       return;
   }

   if (character == '\n') {
       kputc('\n', 0xFFFFFFU);
       kernel_line[tty][kernel_line_length[tty]] = '\0';
       if (kernel_line_length[tty] != 0U) {
           keyboard_serial_write("TTY");
           keyboard_serial_decimal(tty + 1U);
           keyboard_serial_write(" kernel command: ");
           keyboard_serial_write(kernel_line[tty]);
           keyboard_serial_write("\n");
           shell_handle_command(kernel_line[tty]);
       }
       kernel_line_length[tty] = 0U;
       kernel_line[tty][0] = '\0';
       kernel_history_nav[tty] = 0;
       kernel_esc_state[tty] = false;
       kernel_esc_len[tty] = 0U;
       kprint("Clonk:> ", 0x00FFFFU);
   } else if (character == '\b') {
       if (kernel_line_length[tty] > 0U) {
           --kernel_line_length[tty];
           kernel_line[tty][kernel_line_length[tty]] = '\0';
           kbackspace();
       }
   } else if (character != '\0' &&
              kernel_line_length[tty] < TTY_LINE_LIMIT - 1U) {
       kernel_line[tty][kernel_line_length[tty]++] = character;
       kernel_line[tty][kernel_line_length[tty]] = '\0';
       kputc(character, 0x00FFFFU);
   }
}

void keyboard_wait_for_event(void) {
   __asm__ volatile ("cli" : : : "memory");
   if (!tty_any_pending_input()) {
       __asm__ volatile ("sti; hlt" : : : "memory");
   } else {
       __asm__ volatile ("sti" : : : "memory");
   }
}
