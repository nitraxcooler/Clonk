#ifndef CLONK_KERNEL_PROCESS_H
#define CLONK_KERNEL_PROCESS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "kernel/userfs.h"

#define PROCESS_TABLE_LIMIT 8U
#define PROCESS_EXECUTABLE_MAX_SIZE (1024U * 1024U)

typedef struct {
    uint64_t entries[PROCESS_TABLE_LIMIT];
    size_t count;
} wait_queue;

void waitqueue_init(wait_queue *queue);
bool waitqueue_add(wait_queue *queue, uint64_t pid);
bool waitqueue_remove(wait_queue *queue, uint64_t pid);
uint64_t waitqueue_wake_one(wait_queue *queue);
void waitqueue_wake_all(wait_queue *queue);
bool waitqueue_has_waiters(const wait_queue *queue);
bool waitqueue_contains(const wait_queue *queue, uint64_t pid);

void process_keyboard_wait_init(void);
bool process_has_keyboard_waiters(uint32_t tty);
bool process_block_current_on_keyboard_wait(uint64_t user_buffer, uint64_t *frame);
void process_wake_keyboard_waiter(uint32_t tty, char character);
uint32_t process_current_tty(void);
void process_set_current_tty(uint32_t tty);

bool process_manager_start_init(uint64_t address_space);
uint64_t process_current_address_space(void);
uint64_t process_current_pid(void);
userfs_context *process_current_userfs(void);
char *process_current_cwd(void);
int64_t process_spawn_image(const void *image, size_t image_size);
int64_t process_spawn_image_with_argv(const void *image, size_t image_size,
                                      const char *const argv[], int argc);
int64_t process_wait(uint64_t pid, uint64_t status_address);
size_t process_snapshot(clonk_process_info *entries, size_t capacity);
int64_t process_kill(uint64_t pid, uint64_t signal);
void process_request_yield(void);
uint64_t *process_syscall_return(uint64_t *frame);
uint64_t *process_timer_interrupt(uint64_t *frame);
bool process_exit_current(int64_t status);
uint64_t *process_terminate_current(int64_t status);
bool process_request_terminate_current(int64_t status);
bool process_prepare_init_exit(void);
void process_reap_deferred_stacks(void);
void process_return_to_kernel(void) __attribute__((noreturn));

#endif
