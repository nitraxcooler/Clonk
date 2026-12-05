/*
 * argv_test.c — Ring 3 test for SPAWN argument vectors.
 *
 * Reads the argc/argv array prepared by process_spawn_image_with_argv() and
 * prints it.  No libc. No runtime. Just raw syscalls.
 */
#include "abi/syscall.h"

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

static void write_text(const char *text) {
    uint64_t length = 0U;
    while (text[length] != '\0') ++length;
    if (length != 0U) {
        (void)syscall2(CLONK_SYS_WRITE, (uint64_t)(uintptr_t)text, length);
    }
}

static void write_u64(uint64_t value) {
    char digits[20];
    uint64_t count = 0U;
    do {
        digits[count++] = (char)('0' + value % 10U);
        value /= 10U;
    } while (value != 0U);
    while (count != 0U) {
        char digit = digits[--count];
        (void)syscall2(CLONK_SYS_WRITE, (uint64_t)(uintptr_t)&digit, 1U);
    }
}

void argv_main(uint64_t initial_rsp) {
    const uint64_t *stack = (const uint64_t *)(uintptr_t)initial_rsp;
    uint64_t argc = stack[0];

    write_text("child argc: ");
    write_u64(argc);
    write_text("\n");

    if (argc > CLONK_SPAWN_MAX_ARGC) {
        write_text("argv: argc out of range\n");
        (void)syscall2(CLONK_SYS_EXIT, 1U, 0U);
        for (;;) __asm__ volatile ("pause");
    }

    for (uint64_t i = 0U; i < argc; ++i) {
        const char *argument = (const char *)(uintptr_t)stack[1U + i];
        write_text("argv[");
        write_u64(i);
        write_text("]: ");
        write_text(argument);
        write_text("\n");
    }

    if (stack[1U + argc] == 0U) {
        write_text("argv terminator: ok\n");
    } else {
        write_text("argv terminator: missing\n");
    }

    (void)syscall2(CLONK_SYS_EXIT, 0U, 0U);
    for (;;) __asm__ volatile ("pause");
}

__attribute__((naked)) void _start(void) {
    __asm__ volatile (
        "mov %rsp, %rdi\n"
        "and $-16, %rsp\n"
        "call argv_main\n"
        "ud2\n"
    );
}
