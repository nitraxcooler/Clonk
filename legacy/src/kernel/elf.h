#ifndef ELF_H
#define ELF_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define USER_MIN_ADDRESS 0x0000000000400000ULL
#define USER_MAX_ADDRESS 0x0000800000000000ULL
#define USER_STACK_TOP 0x00007FFFFFFFE000ULL
#define USER_STACK_PAGES 4U
#define USER_STACK_BOTTOM (USER_STACK_TOP - USER_STACK_PAGES * 4096ULL)
#define USER_STACK_GUARD_BOTTOM (USER_STACK_BOTTOM - 4096ULL)

bool elf_load_user(const void *image, size_t image_size, uint64_t *address_space,
                   uint64_t *entry_point, uint64_t *stack_pointer);
void elf_self_test(void);

#endif
