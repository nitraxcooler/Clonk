/*
 * cwd_test.c — Ring 3 test for per-process working directories.
 *
 * Reports the inherited CWD, changes it, then reports the new CWD.  The
 * parent shell can check that its own directory was not affected.
 * No libc. No runtime. Just raw syscalls.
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
    (void)syscall2(CLONK_SYS_WRITE, (uint64_t)(uintptr_t)text, length);
}

static void report_cwd(const char *label) {
    char cwd[CLONK_FS_MAX_PATH];
    write_text(label);
    if (syscall2(CLONK_SYS_GETCWD, (uint64_t)(uintptr_t)cwd,
                 sizeof(cwd)) == 0) {
        write_text(cwd);
    } else {
        write_text("(getcwd failed)");
    }
    write_text("\n");
}

void _start(void) {
    static const char target[] = "/";

    report_cwd("child cwd before: ");
    if (syscall2(CLONK_SYS_CHDIR, (uint64_t)(uintptr_t)target, 0U) != 0) {
        write_text("child chdir failed\n");
    }
    report_cwd("child cwd after:  ");

    (void)syscall2(CLONK_SYS_EXIT, 0U, 0U);
    for (;;) __asm__ volatile ("pause");
}
