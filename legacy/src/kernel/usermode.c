#include "kernel/usermode.h"

extern uint8_t _binary_build_userspace_init_elf_start[];
extern uint8_t _binary_build_userspace_init_elf_end[];

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "abi/syscall.h"
#include "arch/x86_64/gdt.h"
#include "arch/x86_64/io.h"
#include "boot/limine.h"
#include "drivers/keyboard/keyboard.h"
#include "fs/vfs.h"
#include "kernel/elf.h"
#include "kernel/heap.h"
#include "kernel/panic.h"
#include "kernel/process.h"
#include "kernel/usercopy.h"
#include "kernel/vt.h"
#include "kernel/time.h"
#include "kernel/userfs.h"
#include "kernel/vmm.h"
#include "lib/mem.h"
#include "lib/string.h"

#define USER_OUTPUT_COLOR 0xFFFFFFU

extern volatile struct limine_module_request limine_module_request;
volatile uint64_t arch_saved_kernel_rsp;
volatile uint64_t arch_saved_kernel_rflags;
void arch_enter_user(uint64_t entry_point, uint64_t stack_pointer);
void arch_return_to_kernel(void) __attribute__((noreturn));

static void serial_write(const char *text) {
    while (*text != '\0') outb(0x3F8, (uint8_t)*text++);
}

static void serial_decimal(uint64_t value) {
    char digits[20];
    size_t count = 0U;
    do {
        digits[count++] = (char)('0' + value % 10U);
        value /= 10U;
    } while (value != 0U);
    while (count != 0U) outb(0x3F8, (uint8_t)digits[--count]);
}

static bool string_contains(const char *text, const char *needle) {
    if (text == NULL || needle == NULL) return false;
    for (; *text != '\0'; ++text) {
        const char *a = text;
        const char *b = needle;
        while (*a != '\0' && *b != '\0' && *a == *b) {
            ++a;
            ++b;
        }
        if (*b == '\0') return true;
    }
    return false;
}

static struct limine_file *find_module(const char *name) {
    if (limine_module_request.response == NULL) return NULL;
    struct limine_module_response *response = limine_module_request.response;
    for (uint64_t i = 0; i < response->module_count; ++i) {
        struct limine_file *module = response->modules[i];
        if (module != NULL &&
            (string_contains(module->path, name) ||
             string_contains(module->string, name))) return module;
    }
    return NULL;
}

static struct limine_file *find_init_module(void) {
    return find_module("init.elf");
}

typedef struct {
    size_t argc;
    char *strings[CLONK_SPAWN_MAX_ARGC];
} spawn_argv_storage;

static void free_spawn_argv(spawn_argv_storage *argv_store) {
    if (argv_store == NULL) return;
    for (size_t i = 0; i < argv_store->argc; ++i) {
        if (argv_store->strings[i] != NULL) {
            kfree(argv_store->strings[i]);
            argv_store->strings[i] = NULL;
        }
    }
    argv_store->argc = 0U;
}

static int64_t copy_argv_from_user(uint64_t address_space, uint64_t user_argv,
                                  uint64_t user_argc, const char *path,
                                  spawn_argv_storage *argv_store) {
    if (argv_store == NULL) return CLONK_PROCESS_ERR_INVALID;
    memset(argv_store, 0, sizeof(*argv_store));

    size_t argc = (user_argc == 0U) ? 1U : (size_t)user_argc;
    if (user_argc > CLONK_SPAWN_MAX_ARGC) return CLONK_PROCESS_ERR_PATH;
    if (user_argc == 0U && user_argv != 0U) return CLONK_PROCESS_ERR_PATH;

    if (user_argc == 0U) {
        size_t path_len = strlen(path);
        if (path_len == 0U || path_len > CLONK_SPAWN_MAX_ARG_LEN) {
            return CLONK_PROCESS_ERR_PATH;
        }
        argv_store->strings[0] = kmalloc(path_len + 1U);
        if (argv_store->strings[0] == NULL) return CLONK_PROCESS_ERR_NO_MEMORY;
        memcpy(argv_store->strings[0], path, path_len + 1U);
        argv_store->argc = 1U;
        return 0;
    }

    uint64_t *argv_ptrs = kmalloc(sizeof(uint64_t) * argc);
    if (argv_ptrs == NULL) return CLONK_PROCESS_ERR_NO_MEMORY;
    if (!user_copy_from(address_space, argv_ptrs, user_argv,
                        sizeof(uint64_t) * argc)) {
        kfree(argv_ptrs);
        return CLONK_PROCESS_ERR_PATH;
    }

    size_t total_bytes = 0U;
    for (size_t i = 0; i < argc; ++i) {
        uint64_t pointer = argv_ptrs[i];
        if (pointer == 0U || pointer >= 0x0000800000000000ULL) {
            kfree(argv_ptrs);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_PATH;
        }

        size_t length = 0U;
        while (length < CLONK_SPAWN_MAX_ARG_LEN) {
            char ch = 0;
            if (!user_copy_from(address_space, &ch, pointer + (uint64_t)length, 1U)) {
                kfree(argv_ptrs);
                free_spawn_argv(argv_store);
                return CLONK_PROCESS_ERR_PATH;
            }
            if (ch == '\0') break;
            ++length;
        }
        if (length == 0U || length > CLONK_SPAWN_MAX_ARG_LEN) {
            kfree(argv_ptrs);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_PATH;
        }
        if (total_bytes + length + 1U > CLONK_SPAWN_MAX_ARG_BYTES) {
            kfree(argv_ptrs);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_PATH;
        }

        argv_store->strings[i] = kmalloc(length + 1U);
        if (argv_store->strings[i] == NULL) {
            kfree(argv_ptrs);
            free_spawn_argv(argv_store);
            return CLONK_PROCESS_ERR_NO_MEMORY;
        }
        size_t copied = 0U;
        while (copied < length) {
            char ch = 0;
            if (!user_copy_from(address_space, &ch, pointer + (uint64_t)copied, 1U)) {
                kfree(argv_ptrs);
                free_spawn_argv(argv_store);
                return CLONK_PROCESS_ERR_PATH;
            }
            argv_store->strings[i][copied++] = ch;
        }
        argv_store->strings[i][length] = '\0';
        total_bytes += length + 1U;
    }
    argv_store->argc = argc;
    kfree(argv_ptrs);
    return 0;
}

static int64_t spawn_vfs_file(uint64_t address_space, uint64_t user_path,
                              uint64_t user_argv, uint64_t user_argc) {
    char path[CLONK_FS_MAX_PATH];
    if (userfs_copy_path(address_space, user_path, path) != 0) {
        return CLONK_PROCESS_ERR_PATH;
    }

    spawn_argv_storage argv_store;
    memset(&argv_store, 0, sizeof(argv_store));
    bool has_args = (user_argv != 0U || user_argc != 0U);
    if (has_args) {
        int64_t argv_rc = copy_argv_from_user(address_space, user_argv, user_argc,
                                              path, &argv_store);
        if (argv_rc != 0) return argv_rc;
    } else {
        int64_t argv_rc = copy_argv_from_user(address_space, 0U, 0U, path, &argv_store);
        if (argv_rc != 0) return argv_rc;
    }

    const char *argv[CLONK_SPAWN_MAX_ARGC + 1U];
    size_t argv_count = argv_store.argc;
    for (size_t i = 0; i < argv_count; ++i) argv[i] = argv_store.strings[i];
    argv[argv_count] = NULL;

    vfs_file file;
    memset(&file, 0, sizeof(file));
    int rc = vfs_open(path, &file);
    if (rc != 0) {
        free_spawn_argv(&argv_store);
        if (rc == VFS_ERR_NOT_FOUND) return CLONK_PROCESS_ERR_NOT_FOUND;
        if (rc == VFS_ERR_INVALID) return CLONK_PROCESS_ERR_PATH;
        if (rc == VFS_ERR_IS_DIRECTORY) {
            return CLONK_PROCESS_ERR_IS_DIRECTORY;
        }
        if (rc == VFS_ERR_NOT_DIRECTORY) return CLONK_PROCESS_ERR_PATH;
        if (rc == VFS_ERR_NO_MEMORY) return CLONK_PROCESS_ERR_NO_MEMORY;
        return CLONK_PROCESS_ERR_IO;
    }

    if (file.type != VFS_TYPE_FILE) {
        vfs_close(&file);
        free_spawn_argv(&argv_store);
        return CLONK_PROCESS_ERR_IS_DIRECTORY;
    }
    if (file.size == 0U) {
        vfs_close(&file);
        free_spawn_argv(&argv_store);
        return CLONK_PROCESS_ERR_INVALID;
    }
    if (file.size > PROCESS_EXECUTABLE_MAX_SIZE ||
        file.size > (uint64_t)SIZE_MAX) {
        vfs_close(&file);
        free_spawn_argv(&argv_store);
        return CLONK_PROCESS_ERR_IMAGE_LIMIT;
    }

    size_t image_size = (size_t)file.size;
    uint8_t *image = (uint8_t *)kmalloc(image_size);
    if (image == NULL) {
        vfs_close(&file);
        free_spawn_argv(&argv_store);
        return CLONK_PROCESS_ERR_NO_MEMORY;
    }

    uint64_t offset = 0U;
    bool read_ok = true;
    while (offset < file.size) {
        uint64_t request = file.size - offset;
        if (request > CLONK_FS_MAX_TRANSFER) request = CLONK_FS_MAX_TRANSFER;
        uint64_t received = 0U;
        rc = vfs_read(&file, offset, request, image + (size_t)offset, &received);
        if (rc != 0 || received == 0U || received > request ||
            received > file.size - offset) {
            read_ok = false;
            break;
        }
        offset += received;
    }

    vfs_close(&file);
    if (!read_ok || offset != (uint64_t)image_size) {
        kfree(image);
        free_spawn_argv(&argv_store);
        return CLONK_PROCESS_ERR_IO;
    }

    int64_t result = process_spawn_image_with_argv(image, image_size,
                                                   (const char *const *)argv,
                                                   (int)argv_count);
    kfree(image);
    free_spawn_argv(&argv_store);
    return result;
}

void process_return_to_kernel(void) {
    arch_return_to_kernel();
}

void usermode_run_init(void) {
    const void *init_addr = NULL;
    size_t init_size = 0;
    struct limine_file *module = find_init_module();
    if (module != NULL && module->address != NULL && module->size > 0U) {
        init_addr = module->address; init_size = (size_t)module->size;
    } else {
        init_addr = _binary_build_userspace_init_elf_start;
        init_size = (size_t)(_binary_build_userspace_init_elf_end - _binary_build_userspace_init_elf_start);
    }
    if (init_addr == NULL || init_size == 0U) kernel_panic("INIT_MODULE_MISSING");
    uint64_t entry_point = 0U, stack_pointer = 0U, address_space = 0U;
    if (!elf_load_user(init_addr, init_size, &address_space, &entry_point, &stack_pointer)) {
        kernel_panic("INIT_ELF_INVALID");
    }
    if (!process_manager_start_init(address_space)) {
        (void)vm_destroy_address_space(address_space);
        kernel_panic("INIT_PROCESS_CREATE_FAILED");
    }

    keyboard_set_user_mode(true);
    serial_write("USER: entering /init\n");
    vm_switch_address_space(address_space);
    arch_set_kernel_stack(arch_kernel_stack_top());
    arch_enter_user(entry_point, stack_pointer);
    keyboard_set_user_mode(false);
    serial_write("USER: /init exited; kernel resumed\n");
    process_reap_deferred_stacks();
}

int64_t syscall_dispatch(const uint64_t *saved_registers) {
    uint64_t number = saved_registers[14];
    uint64_t arg1 = saved_registers[9];
    uint64_t arg2 = saved_registers[10];
    uint64_t arg3 = saved_registers[11];
    uint64_t address_space = process_current_address_space();

    if (address_space == 0U || vm_get_active_pml4() != address_space) {
        kernel_panic("SYSCALL_WITHOUT_CURRENT_PROCESS");
    }
    if (number == CLONK_SYS_WRITE) {
        if (arg2 > 256U || !vm_user_range_valid(address_space, arg1, arg2)) {
            return -1;
        }
        char text[256];
        if (!user_copy_from(address_space, text, arg1, (size_t)arg2)) {
            return -1;
        }
        uint32_t tty = process_current_tty();
        for (uint64_t i = 0; i < arg2; ++i) {
            if (text[i] == '\b') {
                outb(0x3F8, '\b');
                vt_backspace(tty);
            } else {
                outb(0x3F8, (uint8_t)text[i]);
                vt_putc(tty, text[i], USER_OUTPUT_COLOR);
            }
        }
        return 0;
    }
    if (number == CLONK_SYS_READ) {
        uint64_t flags;
        if (arg2 != 1U || !vm_user_range_valid(address_space, arg1, 1U) ||
            !vm_user_range_writable(address_space, arg1, 1U) ||
            !vm_get_page_flags_in(address_space, arg1, &flags) ||
            (flags & VMM_PAGE_USER) == 0U) {
            return -1;
        }
        char character;
        if (keyboard_try_read_char(process_current_tty(), &character)) {
            if (!user_copy_to(address_space, arg1, &character, 1U)) return -1;
            return 1;
        }
        uint64_t *saved_regs = saved_registers;
        if (!process_block_current_on_keyboard_wait(arg1, saved_regs)) {
            return -1;
        }
        return 0;
    }
    if (number == CLONK_SYS_CLEAR) {
        if (arg1 != 0U || arg2 != 0U) return -1;
        vt_clear(process_current_tty());
        return 0;
    }
    if (number == CLONK_SYS_EXIT) {
        if (process_current_pid() == 1U) {
            if (!process_prepare_init_exit()) return -1;
            keyboard_set_user_mode(false);
            process_return_to_kernel();
        }
        if (!process_exit_current((int64_t)arg1)) return -1;
        return 0;
    }
    if (number == CLONK_SYS_SPAWN) {
        if (arg3 > CLONK_SPAWN_MAX_ARGC) return CLONK_PROCESS_ERR_PATH;
        if (arg3 == 0U) {
            if (arg2 != 0U) return CLONK_PROCESS_ERR_PATH;
            return spawn_vfs_file(address_space, arg1, 0U, 0U);
        }
        return spawn_vfs_file(address_space, arg1, arg2, arg3);
    }
    if (number == CLONK_SYS_WAIT) {
        if (arg3 != 0U) return -1;
        return process_wait(arg1, arg2);
    }
    if (number == CLONK_SYS_YIELD) {
        if (arg1 != 0U || arg2 != 0U || arg3 != 0U) return -1;
        process_request_yield();
        return 0;
    }
    if (number == CLONK_SYS_GETPID) {
        if (arg1 != 0U || arg2 != 0U || arg3 != 0U) return -1;
        return (int64_t)process_current_pid();
    }
    if (number == CLONK_SYS_GETCWD) {
        if (arg2 == 0U || arg2 > CLONK_FS_MAX_PATH ||
            !vm_user_range_valid(address_space, arg1, arg2) ||
            !vm_user_range_writable(address_space, arg1, arg2)) {
            return CLONK_FS_ERR_INVALID;
        }
        char *cwd = process_current_cwd();
        if (cwd == NULL) return CLONK_FS_ERR_INVALID;
        size_t length = 0;
        while (cwd[length] != '\0') ++length;
        if (length + 1U > arg2) return CLONK_FS_ERR_LIMIT;
        if (!user_copy_to(address_space, arg1, cwd, length + 1U)) {
            return CLONK_FS_ERR_INVALID;
        }
        return 0;
    }
    if (number == CLONK_SYS_CHDIR) {
        if (arg2 != 0U || arg3 != 0U) return -1;
        char path[CLONK_FS_MAX_PATH];
        const uint64_t user_limit = 0x0000800000000000ULL;
        if (arg1 >= user_limit) return CLONK_FS_ERR_PATH;
        for (size_t i = 0; i < CLONK_FS_MAX_PATH; ++i) {
            if ((uint64_t)i > user_limit - arg1 ||
                !user_copy_from(address_space, &path[i], arg1 + (uint64_t)i, 1U)) {
                return CLONK_FS_ERR_PATH;
            }
            if (path[i] == '\0') break;
            if (i + 1U == CLONK_FS_MAX_PATH) return CLONK_FS_ERR_PATH;
        }
        char *cwd = process_current_cwd();
        if (cwd == NULL) return CLONK_FS_ERR_INVALID;
        return userfs_map_vfs_error(
            vfs_chdir(path, cwd, cwd, CLONK_FS_MAX_PATH));
    }
    if (number == CLONK_SYS_GETPROCS) {
        if (arg3 != 0U || arg2 > CLONK_PROCESS_INFO_LIMIT) {
            return CLONK_FS_ERR_INVALID;
        }
        size_t capacity = (size_t)arg2;
        size_t bytes = capacity * sizeof(clonk_process_info);
        if (bytes != 0U &&
            !vm_user_range_writable(address_space, arg1, (uint64_t)bytes)) {
            return CLONK_FS_ERR_INVALID;
        }
        clonk_process_info entries[CLONK_PROCESS_INFO_LIMIT];
        memset(entries, 0, sizeof(entries));
        size_t count = process_snapshot(entries, capacity);
        if (bytes != 0U &&
            !user_copy_to(address_space, arg1, entries, bytes)) {
            return CLONK_FS_ERR_INVALID;
        }
        return (int64_t)count;
    }
    if (number == CLONK_SYS_KILL) {
        if (arg3 != 0U) return CLONK_PROCESS_ERR_INVALID;
        return process_kill(arg1, arg2);
    }
    if (number == CLONK_SYS_GETTIME) {
        if (arg2 != 0U || arg3 != 0U ||
            !vm_user_range_writable(address_space, arg1,
                                     sizeof(clonk_time_info))) {
            return CLONK_FS_ERR_INVALID;
        }
        clonk_time_info info;
        time_now(&info);
        if (!user_copy_to(address_space, arg1, &info, sizeof(info))) {
            return CLONK_FS_ERR_INVALID;
        }
        return 0;
    }
    if (number == CLONK_SYS_PANIC) {
        const char *reason = (const char *)(uintptr_t)arg1;
        if (reason == NULL) reason = "Kernel Panic";
        kernel_panic(reason);
        return -1;
    }
    int64_t filesystem_result;
    if (userfs_handle_syscall(process_current_userfs(), number, arg1, arg2,
                              arg3, address_space, &filesystem_result)) {
        return filesystem_result;
    }
    return -1;
}

uint64_t *user_process_fault(uint64_t *saved_registers, uint64_t vector,
                             uint64_t rip, uint64_t error_code) {
    (void)rip;
    (void)error_code;
    uint64_t pid = process_current_pid();
    if (pid == 0U) kernel_panic("USER_EXCEPTION_WITHOUT_PROCESS");
    serial_write("USER: process ");
    serial_decimal(pid);
    serial_write(" terminated by exception ");
    serial_decimal(vector);
    serial_write("\n");
    (void)saved_registers;
    return process_terminate_current(-((int64_t)vector + 128));
}
