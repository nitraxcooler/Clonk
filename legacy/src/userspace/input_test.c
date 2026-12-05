#include "abi/syscall.h"

#include <stddef.h>
#include <stdbool.h>
#include <stdint.h>

static inline int64_t syscall2(uint64_t number, uint64_t arg1, uint64_t arg2) {
    register uint64_t rax __asm__("rax") = number;
    register uint64_t rdi __asm__("rdi") = arg1;
    register uint64_t rsi __asm__("rsi") = arg2;
    register uint64_t rdx __asm__("rdx") = 0U;
    __asm__ volatile ("int $0x80" : "+a"(rax) :
                      "D"(rdi), "S"(rsi), "d"(rdx) : "memory");
    return (int64_t)rax;
}

static void write_text(const char *text, size_t length) {
    size_t written = 0U;
    while (written < length) {
        size_t amount = length - written;
        if (amount > 256U) amount = 256U;
        (void)syscall2(CLONK_SYS_WRITE,
                       (uint64_t)(uintptr_t)(text + written), amount);
        written += amount;
    }
}

static bool read_line(char *buffer, size_t capacity) {
    size_t length = 0U;
    while (length + 1U < capacity) {
        char ch = 0;
        int64_t rc = syscall2(CLONK_SYS_READ, (uint64_t)(uintptr_t)&ch, 1U);
        if (rc <= 0) {
            break;
        }
        if (ch == '\n' || ch == '\r') {
            buffer[length] = '\0';
            return true;
        }
        buffer[length++] = ch;
    }
    buffer[length] = '\0';
    return length > 0U || capacity == 0U;
}

void _start(void) {
    static const char banner[] = "TTY test starting.\n\n";
    static const char prompt[] = "Enter first line: ";
    static const char prompt_two[] = "Enter second line: ";
    static const char expected[] = "Received: ";
    static const char complete[] = "\nTTY test complete.\n";
    char line[128];

    write_text(banner, sizeof(banner) - 1U);
    write_text(prompt, sizeof(prompt) - 1U);
    if (!read_line(line, sizeof(line))) {
        (void)syscall2(CLONK_SYS_EXIT, 1U, 0U);
        for (;;) __asm__ volatile ("pause");
    }
    write_text("\n", 1U);
    write_text(expected, sizeof(expected) - 1U);
    write_text(line, sizeof(line));
    write_text("\n", 1U);

    write_text(prompt_two, sizeof(prompt_two) - 1U);
    if (!read_line(line, sizeof(line))) {
        (void)syscall2(CLONK_SYS_EXIT, 1U, 0U);
        for (;;) __asm__ volatile ("pause");
    }
    write_text("\n", 1U);
    write_text(expected, sizeof(expected) - 1U);
    write_text(line, sizeof(line));
    write_text("\n", 1U);
    write_text(complete, sizeof(complete) - 1U);

    (void)syscall2(CLONK_SYS_EXIT, 0U, 0U);
    for (;;) __asm__ volatile ("pause");
}
