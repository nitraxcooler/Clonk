#include "abi/syscall.h"

#include <stdint.h>

static inline int64_t syscall0(uint64_t number) {
    register uint64_t rax __asm__("rax") = number;
    register uint64_t rdi __asm__("rdi") = 0U;
    register uint64_t rsi __asm__("rsi") = 0U;
    register uint64_t rdx __asm__("rdx") = 0U;
    __asm__ volatile ("int $0x80" : "+a"(rax) :
                      "D"(rdi), "S"(rsi), "d"(rdx) : "memory");
    return (int64_t)rax;
}

/* A quiet process used to exercise process listing and terminate-only kill. */
void _start(void) {
    for (;;) {
        (void)syscall0(CLONK_SYS_YIELD);
    }
}
