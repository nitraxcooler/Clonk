#include "abi/syscall.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define INPUT_BUFFER_SIZE 512U
#define TEXT_BUFFER_SIZE 16384U
#define MAX_LINE_RECORDS 1024U
#define HISTORY_LIMIT 20U
#define MAX_COMMAND_TOKENS 16U
#define MAX_COMMAND_PATHS 8U
#define MAX_REMOVE_ENTRIES 64U
#define MAX_PIPELINE_STAGES 8U
#define MAX_CUT_FIELDS 256U
#define CONTROL_BUFFER_SIZE 2048U
#define MAX_CONTROL_STATEMENTS 64U
#define MAX_SHELL_VARS 32U
#define MAX_VAR_NAME 64U
#define MAX_VAR_VALUE CLONK_FS_MAX_PATH
#define MAX_LOOP_ITERATIONS 1000U
#define MAX_EXECUTE_NESTING 16U



/* Shell variable table. */
static char shell_var_names[MAX_SHELL_VARS][MAX_VAR_NAME];
static char shell_var_values[MAX_SHELL_VARS][MAX_VAR_VALUE];
static uint8_t shell_var_count = 0;

static char input_buffer[INPUT_BUFFER_SIZE];
static char *command_tokens[MAX_COMMAND_TOKENS];
static char command_paths[MAX_COMMAND_PATHS][CLONK_FS_MAX_PATH];
static uint8_t text_buffer[TEXT_BUFFER_SIZE];
static uint8_t text_buffer2[TEXT_BUFFER_SIZE];
static uint8_t transfer_buffer[CLONK_FS_MAX_TRANSFER];
static size_t line_offsets[MAX_LINE_RECORDS];
static size_t line_lengths[MAX_LINE_RECORDS];
static char history_lines[HISTORY_LIMIT][INPUT_BUFFER_SIZE];
static size_t history_count;
static size_t history_nav_index;
static bool history_nav_active;
static char history_nav_buffer[INPUT_BUFFER_SIZE];
static char history_draft_buffer[INPUT_BUFFER_SIZE];
static char previous_cwd[CLONK_FS_MAX_PATH];
static bool previous_cwd_valid;
static char read_validation_buffer;
static char filesystem_validation_buffer[CLONK_FS_MAX_PATH + 1U];
static uint8_t filesystem_boundary_buffer[2U * 4096U] __attribute__((aligned(4096)));
static char control_buffer[CONTROL_BUFFER_SIZE];
static char control_scratch[CONTROL_BUFFER_SIZE];
static char *control_statements[2U * MAX_CONTROL_STATEMENTS];
/* Each execute_line() call works on its own copy so loop bodies and
   conditions can be re-evaluated without being consumed by the parsers. */
static char execute_line_buffers[MAX_EXECUTE_NESTING][CONTROL_BUFFER_SIZE];
static size_t execute_line_depth;
/* Exit status of the most recently executed shell command (0 = success). */
static int command_status;

static inline int64_t syscall2(uint64_t number, uint64_t arg1, uint64_t arg2) {
    register uint64_t rax __asm__("rax") = number;
    register uint64_t rdi __asm__("rdi") = arg1;
    register uint64_t rsi __asm__("rsi") = arg2;
    register uint64_t rdx __asm__("rdx") = 0U;
    __asm__ volatile ("int $0x80" : "+a"(rax) :
                      "D"(rdi), "S"(rsi), "d"(rdx) : "memory");
    return (int64_t)rax;
}

static inline int64_t syscall3(uint64_t number, uint64_t arg1, uint64_t arg2,
                               uint64_t arg3) {
    register uint64_t rax __asm__("rax") = number;
    register uint64_t rdi __asm__("rdi") = arg1;
    register uint64_t rsi __asm__("rsi") = arg2;
    register uint64_t rdx __asm__("rdx") = arg3;
    __asm__ volatile ("int $0x80" : "+a"(rax) : "D"(rdi), "S"(rsi), "d"(rdx) : "memory");
    return (int64_t)rax;
}

static int64_t syscall0(uint64_t number) {
    return syscall2(number, 0, 0);
}

static int64_t fd_read(uint64_t descriptor, void *buffer, size_t length) {
    return syscall3(CLONK_SYS_READ_FD, descriptor,
                    (uint64_t)(uintptr_t)buffer, length);
}

static int64_t fd_write(uint64_t descriptor, const void *buffer, size_t length) {
    return syscall3(CLONK_SYS_WRITE_FD, descriptor,
                    (uint64_t)(uintptr_t)buffer, length);
}

static int64_t fd_pipe(uint64_t fds[2]) {
    return syscall2(CLONK_SYS_PIPE, (uint64_t)(uintptr_t)fds, 0U);
}

static int64_t fd_dup2(uint64_t old_descriptor, uint64_t new_descriptor) {
    return syscall2(CLONK_SYS_DUP2, old_descriptor, new_descriptor);
}

static void print_filesystem_error(const char *command, int64_t error);
static void write_padded_number(uint64_t value, size_t width);

static size_t text_length(const char *text) {
    size_t length = 0;
    while (text[length] != '\0') {
        ++length;
    }
    return length;
}

static bool strings_equal(const char *left, size_t left_length, const char *right) {
    size_t i = 0;
    while (i < left_length && right[i] != '\0' && left[i] == right[i]) {
        ++i;
    }
    return i == left_length && right[i] == '\0';
}

static bool shell_strings_equal(const char *left, const char *right) {
    size_t i = 0U;
    while (left[i] != '\0' && right[i] != '\0' && left[i] == right[i]) {
        ++i;
    }
    return left[i] == '\0' && right[i] == '\0';
}

static bool shell_var_name_valid(const char *name) {
    if (name == NULL || name[0] == '\0') {
        return false;
    }
    char c = name[0];
    if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c == '_')) {
        return false;
    }
    for (size_t i = 1U; name[i] != '\0'; ++i) {
        c = name[i];
        if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
              (c >= '0' && c <= '9') || c == '_')) {
            return false;
        }
    }
    return true;
}

static bool shell_var_set(const char *name, const char *value) {
    if (!shell_var_name_valid(name) || value == NULL) {
        return false;
    }
    for (size_t i = 0; i < shell_var_count; ++i) {
        if (!shell_strings_equal(shell_var_names[i], name)) {
            continue;
        }
        size_t j = 0U;
        while (value[j] != '\0' && j + 1U < MAX_VAR_VALUE) {
            shell_var_values[i][j] = value[j];
            ++j;
        }
        shell_var_values[i][j] = '\0';
        return true;
    }
    if (shell_var_count >= MAX_SHELL_VARS) {
        return false;
    }
    size_t j = 0U;
    while (name[j] != '\0' && j + 1U < MAX_VAR_NAME) {
        shell_var_names[shell_var_count][j] = name[j];
        ++j;
    }
    shell_var_names[shell_var_count][j] = '\0';
    j = 0U;
    while (value[j] != '\0' && j + 1U < MAX_VAR_VALUE) {
        shell_var_values[shell_var_count][j] = value[j];
        ++j;
    }
    shell_var_values[shell_var_count][j] = '\0';
    ++shell_var_count;
    return true;
}

static bool shell_var_unset(const char *name) {
    for (size_t i = 0; i < shell_var_count; ++i) {
        if (!shell_strings_equal(shell_var_names[i], name)) {
            continue;
        }
        for (size_t j = i; j + 1U < shell_var_count; ++j) {
            size_t k = 0U;
            while (shell_var_names[j + 1U][k] != '\0' && k + 1U < MAX_VAR_NAME) {
                shell_var_names[j][k] = shell_var_names[j + 1U][k];
                ++k;
            }
            shell_var_names[j][k] = '\0';
            k = 0U;
            while (shell_var_values[j + 1U][k] != '\0' &&
                   k + 1U < MAX_VAR_VALUE) {
                shell_var_values[j][k] = shell_var_values[j + 1U][k];
                ++k;
            }
            shell_var_values[j][k] = '\0';
        }
        --shell_var_count;
        shell_var_names[shell_var_count][0] = '\0';
        shell_var_values[shell_var_count][0] = '\0';
        return true;
    }
    return false;
}

/*
 * Shell variable substitution: replace $NAME in text with the variable
 * value, writing at most capacity-1 chars into output (plus null). Undefined
 * names expand to nothing. A '$' not followed by a name is copied literally.
 * Returns the number of bytes written (excluding null terminator).
 */
static size_t shvar_substitute(const char *text, char *output, size_t capacity) {
    if (output == NULL || capacity == 0U) {
        return 0U;
    }
    if (text == NULL) {
        output[0] = '\0';
        return 0U;
    }

    size_t i = 0U;
    size_t j = 0U;
    while (text[i] != '\0' && j + 1U < capacity) {
        if (text[i] != '$') {
            output[j++] = text[i++];
            continue;
        }
        size_t start = i + 1U;
        size_t end = start;
        if (text[end] != '\0' &&
            ((text[end] >= 'a' && text[end] <= 'z') ||
             (text[end] >= 'A' && text[end] <= 'Z') ||
             (text[end] >= '0' && text[end] <= '9') ||
             text[end] == '_')) {
            ++end;
            while (text[end] != '\0' &&
                   ((text[end] >= 'a' && text[end] <= 'z') ||
                    (text[end] >= 'A' && text[end] <= 'Z') ||
                    (text[end] >= '0' && text[end] <= '9') ||
                    text[end] == '_')) {
                ++end;
            }
        }
        if (end == start) {
            output[j++] = '$';
            ++i;
            continue;
        }

        char var_name[MAX_VAR_NAME];
        size_t name_length = end - start;
        if (name_length >= MAX_VAR_NAME) {
            name_length = MAX_VAR_NAME - 1U;
        }
        for (size_t m = 0U; m < name_length; ++m) {
            var_name[m] = text[start + m];
        }
        var_name[name_length] = '\0';

        const char *value = NULL;
        for (size_t k = 0; k < shell_var_count; ++k) {
            if (shell_strings_equal(shell_var_names[k], var_name)) {
                value = shell_var_values[k];
                break;
            }
        }
        if (value != NULL) {
            for (size_t m = 0U; value[m] != '\0' && j + 1U < capacity; ++m) {
                output[j++] = value[m];
            }
        }
        i = end;
    }
    output[j] = '\0';
    return j;
}

/*
 * Return true when the first whitespace-delimited word in text equals word.
 * On success, *rest points at the first character after that word.
 */
static bool word_at_start(const char *text, const char *word,
                          const char **rest) {
    while (*text == ' ' || *text == '\t') ++text;
    size_t length = text_length(word);
    for (size_t i = 0U; i < length; ++i) {
        if (text[i] != word[i]) return false;
    }
    if (text[length] != '\0' && text[length] != ' ' &&
        text[length] != '\t' && text[length] != '\n' &&
        text[length] != ';') {
        return false;
    }
    if (rest != NULL) {
        const char *cursor = text + length;
        while (*cursor == ' ' || *cursor == '\t') ++cursor;
        *rest = cursor;
    }
    return true;
}

static bool write_text(const char *text) {
    size_t length = text_length(text);
    size_t written = 0;
    while (written < length) {
        size_t amount = length - written;
        if (amount > 256U) {
            amount = 256U;
        }
        if (fd_write(CLONK_FD_STDOUT, text + written, amount) != (int64_t)amount) {
            return false;
        }
        written += amount;
    }
    return true;
}

static bool write_bytes(const void *buffer, size_t length) {
    size_t written = 0;
    while (written < length) {
        size_t amount = length - written;
        if (amount > 256U) amount = 256U;
        if (fd_write(CLONK_FD_STDOUT, (const uint8_t *)buffer + written,
                     amount) != (int64_t)amount) {
            return false;
        }
        written += amount;
    }
    return true;
}

static bool write_character(char character) {
    return fd_write(CLONK_FD_STDOUT, &character, 1U) == 1;
}

static void write_signed_number(int64_t number) {
    char digits[20];
    size_t count = 0U;
    uint64_t value;
    if (number < 0) {
        (void)write_character('-');
        value = (uint64_t)(-(number + 1)) + 1U;
    } else {
        value = (uint64_t)number;
    }
    do {
        digits[count++] = (char)('0' + value % 10U);
        value /= 10U;
    } while (value != 0U);
    while (count != 0U) (void)write_character(digits[--count]);
}

static void write_unsigned_number(uint64_t number) {
    char digits[20];
    size_t count = 0U;
    do {
        digits[count++] = (char)('0' + number % 10U);
        number /= 10U;
    } while (number != 0U);
    while (count != 0U) (void)write_character(digits[--count]);
}

static int syscall_validation_self_test(void) {
    const uint64_t user_limit = 0x0000800000000000ULL;
    const uint64_t stack_top = 0x00007FFFFFFFE000ULL;
    static const char readable[] = "valid";

    if (syscall2(CLONK_SYS_WRITE, 0xFFFFFFFF80000000ULL, 1U) != -1 ||
        syscall2(CLONK_SYS_WRITE, 0x0000000000500000ULL, 1U) != -1 ||
        syscall2(CLONK_SYS_WRITE, user_limit - 1U, 2U) != -1 ||
        syscall2(CLONK_SYS_WRITE, user_limit - 1U, UINT64_MAX) != -1 ||
        syscall2(CLONK_SYS_WRITE, stack_top - 1U, 2U) != -1 ||
        syscall2(CLONK_SYS_WRITE, (uint64_t)(uintptr_t)readable, 257U) != -1 ||
        syscall2(CLONK_SYS_WRITE, 0x0000000000500000ULL, 0U) != 0 ||
        syscall2(CLONK_SYS_READ, 0x0000000000500000ULL, 1U) != -1 ||
        syscall2(CLONK_SYS_READ, (uint64_t)(uintptr_t)readable, 1U) != -1 ||
        syscall2(CLONK_SYS_READ, (uint64_t)(uintptr_t)&read_validation_buffer, 0U) != -1 ||
        syscall2(CLONK_SYS_CLEAR, 1U, 0U) != -1 ||
        syscall2(0xFFFFFFFFU, 0U, 0U) != -1) {
        return -1;
    }
    return 0;
}

static int64_t fs_open(const char *path, uint32_t flags) {
    return syscall2(CLONK_SYS_FS_OPEN, (uint64_t)(uintptr_t)path, flags);
}

static int64_t fs_read(uint64_t descriptor, void *buffer, size_t length) {
    return syscall3(CLONK_SYS_FS_READ, descriptor,
                   (uint64_t)(uintptr_t)buffer, length);
}

static int64_t fs_write(uint64_t descriptor, const void *buffer, size_t length) {
    return syscall3(CLONK_SYS_FS_WRITE, descriptor,
                    (uint64_t)(uintptr_t)buffer, length);
}

static int64_t fs_readdir(uint64_t descriptor, clonk_fs_dirent *entry) {
    return syscall2(CLONK_SYS_FS_READDIR, descriptor,
                    (uint64_t)(uintptr_t)entry);
}

static int64_t fs_close(uint64_t descriptor) {
    return syscall2(CLONK_SYS_FS_CLOSE, descriptor, 0U);
}

static int64_t fs_mkdir(const char *path) {
    return syscall2(CLONK_SYS_FS_MKDIR, (uint64_t)(uintptr_t)path, 0U);
}

static int64_t fs_unlink(const char *path) {
    return syscall2(CLONK_SYS_FS_UNLINK, (uint64_t)(uintptr_t)path, 0U);
}

static int64_t fs_rmdir(const char *path) {
    return syscall2(CLONK_SYS_FS_RMDIR, (uint64_t)(uintptr_t)path, 0U);
}

static int64_t sys_getcwd(char *buffer, size_t capacity) {
    return syscall2(CLONK_SYS_GETCWD, (uint64_t)(uintptr_t)buffer, capacity);
}

static int64_t sys_chdir(const char *path) {
    return syscall2(CLONK_SYS_CHDIR, (uint64_t)(uintptr_t)path, 0U);
}

static int64_t sys_getprocs(clonk_process_info *entries, size_t capacity) {
    return syscall2(CLONK_SYS_GETPROCS, (uint64_t)(uintptr_t)entries, capacity);
}

static int64_t sys_kill(uint64_t pid, uint64_t signal) {
    return syscall2(CLONK_SYS_KILL, pid, signal);
}

static int64_t sys_gettime(clonk_time_info *info) {
    return syscall2(CLONK_SYS_GETTIME, (uint64_t)(uintptr_t)info, 0U);
}

static int64_t sys_spawn(const char *path, const char *const argv[], size_t argc) {
    return syscall3(CLONK_SYS_SPAWN, (uint64_t)(uintptr_t)path,
                    (uint64_t)(uintptr_t)argv, argc);
}

static int64_t sys_wait(uint64_t pid, uint64_t status_address) {
    return syscall2(CLONK_SYS_WAIT, pid, status_address);
}

static int64_t sys_yield(void) {
    return syscall2(CLONK_SYS_YIELD, 0, 0);
}

static int64_t sys_getpid(void) {
    return syscall2(CLONK_SYS_GETPID, 0, 0);
}

/*
 * The filesystem syscall parser deliberately rejects "." / ".." components
 * and treats bare names as root-relative.  Resolve shell paths against the
 * current directory here so file commands behave consistently with `cd`.
 */
static bool resolve_shell_path(const char *input, char *output, size_t capacity) {
    if (input == NULL || output == NULL || capacity == 0U) return false;

    /* Expand $NAME once here so every command that takes a path (cat, rm,
       cd, cp, redirections, ...) accepts variables without duplicating the
       substitution logic at each call site. */
    char expanded[CLONK_FS_MAX_PATH];
    (void)shvar_substitute(input, expanded, sizeof(expanded));
    input = expanded;

    char joined[CLONK_FS_MAX_PATH];
    size_t length = text_length(input);
    if (length == 0U || length >= sizeof(joined)) return false;

    if (input[0] == '/') {
        for (size_t i = 0; i <= length; ++i) joined[i] = input[i];
    } else {
        char cwd[CLONK_FS_MAX_PATH];
        if (sys_getcwd(cwd, sizeof(cwd)) != 0) return false;
        size_t cwd_length = text_length(cwd);
        if (cwd_length + 1U + length >= sizeof(joined)) return false;
        size_t at = 0;
        for (size_t i = 0; i < cwd_length; ++i) joined[at++] = cwd[i];
        joined[at++] = '/';
        for (size_t i = 0; i < length; ++i) joined[at++] = input[i];
        joined[at] = '\0';
    }

    size_t starts[CLONK_FS_MAX_PATH / 2U];
    size_t depth = 0U;
    size_t pos = 1U;
    output[0] = '/';

    size_t i = 1U;
    while (joined[i] != '\0') {
        while (joined[i] == '/') ++i;
        if (joined[i] == '\0') break;

        size_t start = i;
        while (joined[i] != '\0' && joined[i] != '/') ++i;
        size_t component = i - start;

        if (component == 1U && joined[start] == '.') continue;
        if (component == 2U && joined[start] == '.' && joined[start + 1U] == '.') {
            if (depth > 0U) {
                pos = starts[--depth];
                while (pos > 1U && output[pos - 1U] == '/') --pos;
            }
            continue;
        }
        if (depth >= CLONK_FS_MAX_PATH / 2U) return false;
        if (pos + (pos > 1U ? 1U : 0U) + component + 1U > capacity) return false;
        if (pos > 1U) output[pos++] = '/';
        starts[depth++] = pos;
        for (size_t j = 0; j < component; ++j) output[pos++] = joined[start + j];
    }
    output[pos] = '\0';
    return true;
}

static int filesystem_syscall_self_test(void) {
    static const char test_path[] = "/USRCHK.TMP";
    static const char missing_path[] = "/NOFILEZZ.TXT";
    static const char traversal_path[] = "/../USRCHK.TMP";
    static const char test_directory[] = "/USRCHK.DIR";
    static const char test_child[] = "/USRCHK.DIR/CHILD.TMP";
    static const char read_only_buffer[] = "ro";
    static const clonk_fs_dirent read_only_entry;
    int64_t descriptors[CLONK_FS_HANDLE_LIMIT];
    int64_t descriptor = 0;
    int64_t directory = 0;
    int result = -1;
    for (size_t i = 0; i < CLONK_FS_HANDLE_LIMIT; ++i) descriptors[i] = 0;

    filesystem_validation_buffer[0] = '/';
    for (size_t i = 1; i < CLONK_FS_MAX_PATH; ++i) {
        filesystem_validation_buffer[i] = 'A';
    }
    filesystem_validation_buffer[CLONK_FS_MAX_PATH] = '\0';

    if (fs_open((const char *)(uintptr_t)0xFFFFFFFF80000000ULL,
                CLONK_FS_OPEN_READ) != CLONK_FS_ERR_PATH ||
        fs_open((const char *)(uintptr_t)0x0000000000500000ULL,
                CLONK_FS_OPEN_READ) != CLONK_FS_ERR_PATH ||
        fs_open(filesystem_validation_buffer, CLONK_FS_OPEN_READ) != CLONK_FS_ERR_PATH ||
        fs_open(traversal_path, CLONK_FS_OPEN_READ) != CLONK_FS_ERR_PATH ||
        fs_open("RELATIVE.TXT", CLONK_FS_OPEN_READ) != CLONK_FS_ERR_NOT_FOUND ||
        fs_open(test_path, 0U) != CLONK_FS_ERR_INVALID ||
        fs_open(missing_path, CLONK_FS_OPEN_READ) != CLONK_FS_ERR_NOT_FOUND ||
        fs_read(0U, filesystem_boundary_buffer, 1U) != CLONK_FS_ERR_BAD_HANDLE ||
        fs_write(0U, filesystem_boundary_buffer, 1U) != CLONK_FS_ERR_BAD_HANDLE ||
        fs_readdir(0U, (clonk_fs_dirent *)filesystem_boundary_buffer) !=
            CLONK_FS_ERR_BAD_HANDLE ||
        fs_close(0U) != CLONK_FS_ERR_BAD_HANDLE ||
        fs_mkdir((const char *)(uintptr_t)0xFFFFFFFF80000000ULL) != CLONK_FS_ERR_PATH ||
        fs_unlink(missing_path) != CLONK_FS_ERR_NOT_FOUND) {
        return -1;
    }

    descriptor = fs_open(test_path, CLONK_FS_OPEN_WRITE |
                                    CLONK_FS_OPEN_CREATE |
                                    CLONK_FS_OPEN_TRUNCATE);
    if (descriptor <= 0) goto cleanup;
    filesystem_boundary_buffer[4095] = 'A';
    filesystem_boundary_buffer[4096] = 'B';
    if (fs_write((uint64_t)descriptor,
                 (const void *)(uintptr_t)0xFFFFFFFF80000000ULL, 1U) !=
            CLONK_FS_ERR_INVALID ||
        fs_write((uint64_t)descriptor, filesystem_boundary_buffer + 4095U,
                 CLONK_FS_MAX_TRANSFER + 1U) != CLONK_FS_ERR_LIMIT ||
        fs_write((uint64_t)descriptor, filesystem_boundary_buffer + 4095U,
                 2U) != 2 ||
        fs_close((uint64_t)descriptor) != 0) {
        goto cleanup;
    }
    descriptor = 0;

    descriptor = fs_open(test_path, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) goto cleanup;
    if (fs_read((uint64_t)descriptor,
                (void *)(uintptr_t)0xFFFFFFFF80000000ULL, 1U) !=
            CLONK_FS_ERR_INVALID ||
        fs_read((uint64_t)descriptor,
                (void *)(uintptr_t)read_only_buffer, 1U) != CLONK_FS_ERR_INVALID ||
        fs_read((uint64_t)descriptor, filesystem_boundary_buffer,
                CLONK_FS_MAX_TRANSFER + 1U) != CLONK_FS_ERR_LIMIT ||
        fs_readdir((uint64_t)descriptor,
                   (clonk_fs_dirent *)filesystem_boundary_buffer) !=
            CLONK_FS_ERR_NOT_DIRECTORY ||
        fs_read((uint64_t)descriptor, filesystem_boundary_buffer + 4095U,
                2U) != 2 ||
        filesystem_boundary_buffer[4095] != 'A' ||
        filesystem_boundary_buffer[4096] != 'B' ||
        fs_read((uint64_t)descriptor, filesystem_boundary_buffer, 2U) != 0 ||
        fs_close((uint64_t)descriptor) != 0) {
        goto cleanup;
    }
    if (fs_close((uint64_t)descriptor) != CLONK_FS_ERR_BAD_HANDLE) goto cleanup;
    descriptor = 0;

    directory = fs_open("///", CLONK_FS_OPEN_READ);
    if (directory <= 0 ||
        fs_readdir((uint64_t)directory,
                   (clonk_fs_dirent *)(uintptr_t)&read_only_entry) !=
            CLONK_FS_ERR_INVALID ||
        fs_readdir((uint64_t)directory,
                   (clonk_fs_dirent *)(filesystem_boundary_buffer + 4096U -
                                      sizeof(clonk_fs_dirent) / 2U)) != 1 ||
        fs_close((uint64_t)directory) != 0) {
        goto cleanup;
    }
    directory = 0;

    for (size_t i = 0; i < CLONK_FS_HANDLE_LIMIT - CLONK_FD_RESERVED; ++i) {
        descriptors[i] = fs_open(test_path, CLONK_FS_OPEN_READ);
        if (descriptors[i] <= 0) goto cleanup;
    }
    if (fs_open(test_path, CLONK_FS_OPEN_READ) != CLONK_FS_ERR_LIMIT) goto cleanup;
    for (size_t i = 0; i < CLONK_FS_HANDLE_LIMIT - CLONK_FD_RESERVED; ++i) {
        if (fs_close((uint64_t)descriptors[i]) != 0) goto cleanup;
        descriptors[i] = 0;
    }

    if (fs_unlink(test_path) != 0 ||
        fs_open(test_path, CLONK_FS_OPEN_READ) != CLONK_FS_ERR_NOT_FOUND) {
        goto cleanup;
    }

    if (fs_mkdir(test_directory) != 0) goto cleanup;
    descriptor = fs_open(test_child, CLONK_FS_OPEN_WRITE | CLONK_FS_OPEN_CREATE);
    if (descriptor <= 0 || fs_close((uint64_t)descriptor) != 0) goto cleanup;
    descriptor = 0;
    if (fs_rmdir(test_directory) != CLONK_FS_ERR_NOT_EMPTY ||
        fs_unlink(test_child) != 0 ||
        fs_rmdir(test_directory) != 0) {
        goto cleanup;
    }
    result = 0;

cleanup:
    if (descriptor > 0) (void)fs_close((uint64_t)descriptor);
    if (directory > 0) (void)fs_close((uint64_t)directory);
    for (size_t i = 0; i < CLONK_FS_HANDLE_LIMIT; ++i) {
        if (descriptors[i] > 0) (void)fs_close((uint64_t)descriptors[i]);
    }
    if (result != 0) {
        (void)fs_unlink(test_path);
        (void)fs_unlink(test_child);
        (void)fs_rmdir(test_directory);
    }
    return result;
}

static void print_help(void) {
    static const char help[] =
        "Commands:\n"
        "  help             Show this help\n"
        "  panic            Trigger a kernel panic (for testing)\n"
        "  echo [-n] TEXT   Print TEXT\n"
        "  printf FORMAT [ARG...]  Print formatted text\n"
        "  clear            Clear the console\n"
        "  version          Show the Clonk version\n"
        "  uname [-s|-n|-r|-m|-a]  Show system information\n"
        "  pwd              Print the current directory\n"
        "  cd [PATH|-]      Change the current directory\n"
        "  ls [PATH]        List a directory\n"
        "  cat FILE...      Print files\n"
        "  touch PATH       Create an empty file\n"
        "  write PATH TEXT  Replace a file with TEXT\n"
        "  cp SOURCE DEST   Copy a file\n"
        "  mv SOURCE DEST   Move a file\n"
        "  mkdir PATH       Create a directory\n"
        "  mkdir -p PATH    Create a directory and missing parents\n"
        "  rm PATH          Remove a file\n"
        "  rm -r PATH       Remove a file or directory tree\n"
        "  unlink FILE      Remove a single file\n"
        "  rmdir PATH       Remove an empty directory\n"
        "  seq [START [INCREMENT]] END  Print a sequence\n"
        "  factor NUMBER... / expr A OP B  Factor numbers or evaluate integers\n"
        "  wc [-lwc] FILE...  Count lines, words and bytes\n"
        "  head [-n N] FILE / tail [-n N] FILE  Print file ends\n"
        "  grep [-ivncl] PATTERN FILE...  Print matching lines\n"
        "  sort [-nruf] [FILE] / uniq [-cdui] [FILE]\n"
        "  rev FILE / nl FILE / strings FILE / tr SET1 SET2 FILE\n"
        "  cut [-s] [-d DELIM] -f LIST [FILE]  Select fields\n"
        "  diff FILE1 FILE2 / basename PATH / dirname PATH\n"
        "  realpath PATH...  Print normalized absolute paths\n"
        "  history          Show recent commands\n"
        "  ps               List processes\n"
        "  kill PID [SIGNAL]  Send a terminate signal (default 15)\n"
        "  wait PID         Wait for a process to exit\n"
        "  date             Print the current UTC time\n"
        "  uptime           Show time since boot\n"
        "  pid              Show the current process ID\n"
        "  sleep SECONDS    Wait for SECONDS ticks-based seconds\n"
        "  tee [-a] FILE...  Write standard input to files and output\n"
        "  hexdump [FILE]   Show bytes and ASCII (reads stdin if no FILE)\n"
        "  od [-c] [FILE]   Dump bytes in octal or as characters\n"
        "  comm FILE1 FILE2 / join FILE1 FILE2  Compare or join sorted files\n"
        "  fold [-w WIDTH] [FILE] / expand [-t TABSTOP] [FILE]\n"
        "  tac [FILE] / paste FILE1 FILE2 / unexpand [-t TABSTOP] [FILE]\n"
        "  true / false     Return success or failure status\n"
        "  test EXPR / [ EXPR ]  Evaluate a conditional expression\n"
        "  if COND; then CMD; elif COND; then CMD; else CMD; fi\n"
        "  while COND; do BODY; done\n"
        "  for VAR in LIST; do BODY; done\n"
        "  set VAR VALUE      Set a shell variable\n"
        "  unset VAR          Unset a shell variable\n"
        "  export VAR         Mark a variable for export to child processes\n"
        "                   Conditional block; supports elif and nested if\n"
        "                   Multi-line form uses the > continuation prompt\n"
        "  exec PATH [ARG...]\n"
        "                   Load and run a filesystem ELF program\n"
        "  spawn PATH [ARG...]  Start an ELF program without waiting\n"
        "  run              Run the bundled process scheduler tests\n"
        "  exit             Return to the kernel shell\n"
        "F1/F4 switch virtual consoles (tty1..tty4).\n"
        "Paths may be relative to the current directory.\n"
        "Pipelines (|) and <, >, >> redirection are supported.\n"
        "Control operators ;, && and || chain commands by exit status.\n";
    (void)write_text(help);
}

static char *next_token(char **cursor) {
    while (**cursor == ' ' || **cursor == '\t') ++*cursor;
    if (**cursor == '\0') return NULL;

    char *token = *cursor;
    while (**cursor != '\0' && **cursor != ' ' && **cursor != '\t') ++*cursor;
    if (**cursor != '\0') {
        *(*cursor)++ = '\0';
        while (**cursor == ' ' || **cursor == '\t') ++*cursor;
    }
    return token;
}

static bool collect_tokens(char *cursor, char **tokens, size_t capacity,
                           size_t *count) {
    size_t total = 0U;
    char *token;
    while ((token = next_token(&cursor)) != NULL) {
        if (total == capacity) return false;
        tokens[total++] = token;
    }
    *count = total;
    return true;
}

static char redirect_input_path[CLONK_FS_MAX_PATH];
static char redirect_output_path[CLONK_FS_MAX_PATH];

static bool append_stage_token(char *clean, size_t capacity, size_t *length,
                               const char *token) {
    size_t token_length = text_length(token);
    size_t needed = token_length + (*length == 0U ? 1U : 2U);
    if (needed >= capacity - *length) return false;
    if (*length != 0U) clean[(*length)++] = ' ';
    for (size_t i = 0U; i < token_length; ++i) {
        clean[(*length)++] = token[i];
    }
    clean[*length] = '\0';
    return true;
}

static bool copy_redirect_path(const char *token, char *destination) {
    size_t length = text_length(token);
    if (length == 0U || length >= CLONK_FS_MAX_PATH) return false;
    for (size_t i = 0U; i <= length; ++i) destination[i] = token[i];
    return true;
}

static bool parse_stage_redirections(char *stage, const char **input_path,
                                     const char **output_path, bool *append) {
    char clean[INPUT_BUFFER_SIZE];
    size_t clean_length = 0U;
    char *cursor = stage;
    bool have_input = false;
    bool have_output = false;
    clean[0] = '\0';
    *input_path = NULL;
    *output_path = NULL;
    *append = false;

    for (;;) {
        while (*cursor == ' ' || *cursor == '\t') ++cursor;
        if (*cursor == '\0') break;

        char *token = cursor;
        while (*cursor != '\0' && *cursor != ' ' && *cursor != '\t') ++cursor;
        if (*cursor != '\0') *cursor++ = '\0';

        if (*token != '<' && *token != '>') {
            if (!append_stage_token(clean, sizeof(clean), &clean_length, token)) {
                return false;
            }
            continue;
        }

        char operator = *token++;
        bool append_mode = false;
        if (operator == '>' && *token == '>') {
            append_mode = true;
            ++token;
        }
        const char *path = token;
        if (*path == '\0') {
            while (*cursor == ' ' || *cursor == '\t') ++cursor;
            if (*cursor == '\0') return false;
            path = cursor;
            while (*cursor != '\0' && *cursor != ' ' && *cursor != '\t') ++cursor;
            if (*cursor != '\0') *cursor++ = '\0';
        }
        if (operator == '<') {
            if (have_input || !copy_redirect_path(path, redirect_input_path)) {
                return false;
            }
            have_input = true;
        } else {
            if (have_output || !copy_redirect_path(path, redirect_output_path)) {
                return false;
            }
            have_output = true;
            *append = append_mode;
        }
    }

    for (size_t i = 0U; i <= clean_length; ++i) stage[i] = clean[i];
    if (have_input) *input_path = redirect_input_path;
    if (have_output) *output_path = redirect_output_path;
    return true;
}

static bool apply_input_redirection(const char *path) {
    char resolved[CLONK_FS_MAX_PATH];
    if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
        (void)write_text("redirection: invalid input path\n");
        return false;
    }
    int64_t descriptor = fs_open(resolved, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) {
        print_filesystem_error("redirection", descriptor);
        return false;
    }
    if (fd_dup2((uint64_t)descriptor, CLONK_FD_STDIN) !=
        (int64_t)CLONK_FD_STDIN) {
        (void)fs_close((uint64_t)descriptor);
        (void)write_text("redirection: could not attach input\n");
        return false;
    }
    (void)fs_close((uint64_t)descriptor);
    return true;
}

static bool apply_output_redirection(const char *path, bool append) {
    char resolved[CLONK_FS_MAX_PATH];
    if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
        (void)write_text("redirection: invalid output path\n");
        return false;
    }
    uint32_t flags = CLONK_FS_OPEN_WRITE | CLONK_FS_OPEN_CREATE |
                     (append ? CLONK_FS_OPEN_APPEND : CLONK_FS_OPEN_TRUNCATE);
    int64_t descriptor = fs_open(resolved, flags);
    if (descriptor <= 0) {
        print_filesystem_error("redirection", descriptor);
        return false;
    }
    if (fd_dup2((uint64_t)descriptor, CLONK_FD_STDOUT) !=
        (int64_t)CLONK_FD_STDOUT) {
        (void)fs_close((uint64_t)descriptor);
        (void)write_text("redirection: could not attach output\n");
        return false;
    }
    (void)fs_close((uint64_t)descriptor);
    return true;
}

static bool save_standard_descriptors(uint64_t *saved_input,
                                      uint64_t *saved_output) {
    uint64_t input = 0U;
    uint64_t output = 0U;
    for (uint64_t fd = CLONK_FD_MAX; fd > CLONK_FD_RESERVED; --fd) {
        if (fd_dup2(CLONK_FD_STDIN, fd) == (int64_t)fd) {
            input = fd;
            break;
        }
    }
    for (uint64_t fd = CLONK_FD_MAX; fd > CLONK_FD_RESERVED; --fd) {
        if (fd == input) continue;
        if (fd_dup2(CLONK_FD_STDOUT, fd) == (int64_t)fd) {
            output = fd;
            break;
        }
    }
    if (input == 0U || output == 0U) {
        if (input != 0U) (void)fs_close(input);
        if (output != 0U) (void)fs_close(output);
        return false;
    }
    *saved_input = input;
    *saved_output = output;
    return true;
}

static void restore_standard_descriptors(uint64_t saved_input,
                                         uint64_t saved_output) {
    (void)fd_dup2(saved_input, CLONK_FD_STDIN);
    (void)fd_dup2(saved_output, CLONK_FD_STDOUT);
    (void)fs_close(saved_input);
    (void)fs_close(saved_output);
}

static bool resolve_command_paths(char **tokens, size_t count) {
    if (count > MAX_COMMAND_PATHS) return false;
    for (size_t i = 0U; i < count; ++i) {
        if (!resolve_shell_path(tokens[i], command_paths[i],
                                sizeof(command_paths[i]))) {
            return false;
        }
        tokens[i] = command_paths[i];
    }
    return true;
}

static const char *filesystem_error_text(int64_t error) {
    switch (error) {
        case CLONK_FS_ERR_INVALID: return "invalid arguments or buffer";
        case CLONK_FS_ERR_PATH: return "invalid path";
        case CLONK_FS_ERR_NOT_FOUND: return "path not found";
        case CLONK_FS_ERR_NOT_DIRECTORY: return "not a directory";
        case CLONK_FS_ERR_IS_DIRECTORY: return "is a directory";
        case CLONK_FS_ERR_EXISTS: return "already exists";
        case CLONK_FS_ERR_READ_ONLY: return "read-only filesystem";
        case CLONK_FS_ERR_NO_MEMORY: return "out of memory";
        case CLONK_FS_ERR_NO_SPACE: return "filesystem is full";
        case CLONK_FS_ERR_BAD_HANDLE: return "invalid descriptor";
        case CLONK_FS_ERR_LIMIT: return "resource or transfer limit reached";
        case CLONK_FS_ERR_IO: return "filesystem I/O error";
        case CLONK_FS_ERR_NOT_EMPTY: return "directory is not empty";
        default: return "filesystem operation failed";
    }
}

static void print_filesystem_error(const char *command, int64_t error) {
    command_status = 1;
    (void)write_text(command);
    (void)write_text(": ");
    (void)write_text(filesystem_error_text(error));
    (void)write_text("\n");
}

static bool texts_equal(const char *left, const char *right) {
    if (left == NULL || right == NULL) return false;
    while (*left != '\0' && *right != '\0') {
        if (*left != *right) return false;
        ++left;
        ++right;
    }
    return *left == '\0' && *right == '\0';
}

static bool parse_unsigned_number(const char *text, uint64_t *out) {
    if (text == NULL || out == NULL || *text == '\0') return false;
    uint64_t value = 0U;
    for (const char *cursor = text; *cursor != '\0'; ++cursor) {
        if (*cursor < '0' || *cursor > '9') return false;
        uint64_t digit = (uint64_t)(*cursor - '0');
        if (value > (UINT64_MAX - digit) / 10U) return false;
        value = value * 10U + digit;
    }
    *out = value;
    return true;
}

static bool parse_signed_number(const char *text, int64_t *out) {
    if (text == NULL || out == NULL || *text == '\0') return false;
    bool negative = false;
    if (*text == '-' || *text == '+') {
        negative = (*text == '-');
        ++text;
    }
    uint64_t value;
    if (!parse_unsigned_number(text, &value)) return false;
    uint64_t limit = negative ? ((uint64_t)INT64_MAX + 1U) : (uint64_t)INT64_MAX;
    if (value > limit) return false;
    if (negative) {
        if (value == ((uint64_t)INT64_MAX + 1U)) *out = INT64_MIN;
        else *out = -(int64_t)value;
    } else {
        *out = (int64_t)value;
    }
    return true;
}

static int64_t load_file(const char *path, uint8_t *buffer, size_t capacity,
                         size_t *length) {
    if (path == NULL || buffer == NULL || length == NULL || capacity == 0U) {
        return CLONK_FS_ERR_INVALID;
    }
    if (!resolve_shell_path(path, command_paths[0], sizeof(command_paths[0]))) {
        return CLONK_FS_ERR_PATH;
    }
    path = command_paths[0];
    int64_t descriptor = fs_open(path, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) return descriptor;
    size_t total = 0U;
    for (;;) {
        size_t remaining = capacity - total;
        if (remaining == 0U) {
            (void)fs_close((uint64_t)descriptor);
            return CLONK_FS_ERR_LIMIT;
        }
        size_t request = remaining < CLONK_FS_MAX_TRANSFER
            ? remaining : CLONK_FS_MAX_TRANSFER;
        int64_t rc = fs_read((uint64_t)descriptor, buffer + total, request);
        if (rc == 0) break;
        if (rc < 0 || (uint64_t)rc > request) {
            (void)fs_close((uint64_t)descriptor);
            return rc < 0 ? rc : CLONK_FS_ERR_OPERATION;
        }
        total += (size_t)rc;
    }
    if (fs_close((uint64_t)descriptor) != 0) return CLONK_FS_ERR_BAD_HANDLE;
    *length = total;
    return 0;
}

static int64_t load_stream(const char *path, uint8_t *buffer, size_t capacity,
                           size_t *length) {
    if (path != NULL) {
        return load_file(path, buffer, capacity, length);
    }
    if (buffer == NULL || length == NULL || capacity == 0U) {
        return CLONK_FS_ERR_INVALID;
    }

    size_t total = 0U;
    for (;;) {
        size_t remaining = capacity - total;
        if (remaining == 0U) return CLONK_FS_ERR_LIMIT;
        size_t request = remaining < CLONK_FS_MAX_TRANSFER
            ? remaining : CLONK_FS_MAX_TRANSFER;
        int64_t rc = fd_read(CLONK_FD_STDIN, buffer + total, request);
        if (rc == 0) break;
        if (rc < 0 || (uint64_t)rc > request) {
            return rc < 0 ? rc : CLONK_FS_ERR_OPERATION;
        }
        total += (size_t)rc;
    }
    *length = total;
    return 0;
}

static bool path_is_directory(const char *path) {
    if (path == NULL) return false;
    int64_t descriptor = fs_open(path, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) return false;
    clonk_fs_dirent entry;
    int64_t rc = fs_readdir((uint64_t)descriptor, &entry);
    (void)fs_close((uint64_t)descriptor);
    return rc >= 0;
}

static int64_t copy_file(const char *source, const char *destination) {
    if (source == NULL || destination == NULL || texts_equal(source, destination)) {
        return CLONK_FS_ERR_INVALID;
    }
    int64_t input = fs_open(source, CLONK_FS_OPEN_READ);
    if (input <= 0) return input;
    int64_t output = fs_open(destination, CLONK_FS_OPEN_WRITE |
                                          CLONK_FS_OPEN_CREATE |
                                          CLONK_FS_OPEN_TRUNCATE);
    if (output <= 0) {
        (void)fs_close((uint64_t)input);
        return output;
    }
    int64_t result = 0;
    for (;;) {
        int64_t read_count = fs_read((uint64_t)input, transfer_buffer,
                                     sizeof(transfer_buffer));
        if (read_count == 0) break;
        if (read_count < 0 || (uint64_t)read_count > sizeof(transfer_buffer)) {
            result = read_count < 0 ? read_count : CLONK_FS_ERR_OPERATION;
            break;
        }
        int64_t written = fs_write((uint64_t)output, transfer_buffer,
                                   (size_t)read_count);
        if (written != read_count) {
            result = written < 0 ? written : CLONK_FS_ERR_OPERATION;
            break;
        }
    }
    if (fs_close((uint64_t)input) != 0 || fs_close((uint64_t)output) != 0) {
        result = CLONK_FS_ERR_BAD_HANDLE;
    }
    return result;
}

static bool make_directory_if_missing(const char *path) {
    int64_t rc = fs_mkdir(path);
    if (rc == 0) return true;
    if (rc != CLONK_FS_ERR_EXISTS) return false;
    return path_is_directory(path);
}

static bool make_directories_recursive(const char *path) {
    if (path == NULL || path[0] != '/') return false;
    char prefix[CLONK_FS_MAX_PATH];
    prefix[0] = '/';
    prefix[1] = '\0';
    size_t at = 1U;
    size_t i = 1U;
    while (path[i] != '\0') {
        while (path[i] == '/') ++i;
        if (path[i] == '\0') break;
        size_t start = i;
        while (path[i] != '\0' && path[i] != '/') ++i;
        size_t component = i - start;
        if (at + 1U + component + 1U > sizeof(prefix)) return false;
        if (at > 1U) prefix[at++] = '/';
        for (size_t j = 0U; j < component; ++j) prefix[at++] = path[start + j];
        prefix[at] = '\0';
        if (!make_directory_if_missing(prefix)) return false;
    }
    return true;
}

static int64_t remove_tree(const char *path) {
    if (path == NULL || strings_equal(path, text_length(path), "/")) {
        return CLONK_FS_ERR_INVALID;
    }
    if (!path_is_directory(path)) return fs_unlink(path);

    int64_t descriptor = fs_open(path, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) return descriptor;

    char names[MAX_REMOVE_ENTRIES][CLONK_FS_DIRENT_NAME_MAX + 1U];
    size_t count = 0U;
    int64_t result = 0;
    for (;;) {
        clonk_fs_dirent entry;
        int64_t rc = fs_readdir((uint64_t)descriptor, &entry);
        if (rc == 0) break;
        if (rc < 0 || rc != 1 || entry.name[0] == '\0') {
            result = rc < 0 ? rc : CLONK_FS_ERR_OPERATION;
            break;
        }
        size_t name_length = text_length(entry.name);
        if (name_length >= sizeof(names[0])) name_length = sizeof(names[0]) - 1U;
        if (strings_equal(entry.name, name_length, ".") ||
            strings_equal(entry.name, name_length, "..")) {
            continue;
        }
        if (count == MAX_REMOVE_ENTRIES) {
            result = CLONK_FS_ERR_LIMIT;
            break;
        }
        for (size_t i = 0U; i < name_length; ++i) names[count][i] = entry.name[i];
        names[count][name_length] = '\0';
        ++count;
    }
    if (fs_close((uint64_t)descriptor) != 0) result = CLONK_FS_ERR_BAD_HANDLE;
    if (result != 0) return result;

    for (size_t i = 0U; i < count; ++i) {
        char child[CLONK_FS_MAX_PATH];
        size_t prefix_length = text_length(path);
        size_t name_length = text_length(names[i]);
        if (prefix_length + 1U + name_length + 1U > sizeof(child)) {
            return CLONK_FS_ERR_PATH;
        }
        size_t at = 0U;
        for (size_t j = 0U; j < prefix_length; ++j) child[at++] = path[j];
        if (at > 1U && child[at - 1U] != '/') child[at++] = '/';
        for (size_t j = 0U; j < name_length; ++j) child[at++] = names[i][j];
        child[at] = '\0';
        result = remove_tree(child);
        if (result != 0) return result;
    }
    return fs_rmdir(path);
}

static bool next_line(const uint8_t *data, size_t length, size_t *offset,
                      const uint8_t **line, size_t *line_length) {
    if (offset == NULL || line == NULL || line_length == NULL ||
        *offset >= length) {
        return false;
    }
    size_t start = *offset;
    while (*offset < length && data[*offset] != '\n') ++*offset;
    *line = data + start;
    *line_length = *offset - start;
    if (*offset < length) ++*offset;
    return true;
}

static void write_slice(const uint8_t *data, size_t length) {
    if (length != 0U) (void)write_bytes(data, length);
}

static void write_text_line(const uint8_t *data, size_t length) {
    write_slice(data, length);
    (void)write_text("\n");
}

static bool contains_text(const uint8_t *data, size_t length,
                          const char *needle, bool ignore_case) {
    size_t needle_length = text_length(needle);
    if (needle_length == 0U) return true;
    if (needle_length > length) return false;
    for (size_t i = 0U; i + needle_length <= length; ++i) {
        bool match = true;
        for (size_t j = 0U; j < needle_length; ++j) {
            char a = (char)data[i + j];
            char b = needle[j];
            if (ignore_case) {
                if (a >= 'A' && a <= 'Z') a = (char)(a - 'A' + 'a');
                if (b >= 'A' && b <= 'Z') b = (char)(b - 'A' + 'a');
            }
            if (a != b) {
                match = false;
                break;
            }
        }
        if (match) return true;
    }
    return false;
}

static int compare_slices(const uint8_t *left, size_t left_length,
                          const uint8_t *right, size_t right_length) {
    size_t shared = left_length < right_length ? left_length : right_length;
    for (size_t i = 0U; i < shared; ++i) {
        if (left[i] < right[i]) return -1;
        if (left[i] > right[i]) return 1;
    }
    if (left_length < right_length) return -1;
    if (left_length > right_length) return 1;
    return 0;
}

static uint8_t fold_character(uint8_t value) {
    if (value >= 'A' && value <= 'Z') return (uint8_t)(value - 'A' + 'a');
    return value;
}

static int compare_slices_fold(const uint8_t *left, size_t left_length,
                               const uint8_t *right, size_t right_length) {
    size_t shared = left_length < right_length ? left_length : right_length;
    for (size_t i = 0U; i < shared; ++i) {
        uint8_t a = fold_character(left[i]);
        uint8_t b = fold_character(right[i]);
        if (a < b) return -1;
        if (a > b) return 1;
    }
    if (left_length < right_length) return -1;
    if (left_length > right_length) return 1;
    return 0;
}

static bool slice_is_space(uint8_t value) {
    return value == ' ' || value == '\t' || value == '\r';
}

static int64_t slice_to_number(const uint8_t *data, size_t length) {
    size_t index = 0U;
    while (index < length && slice_is_space(data[index])) ++index;
    bool negative = false;
    if (index < length && (data[index] == '-' || data[index] == '+')) {
        negative = data[index] == '-';
        ++index;
    }
    uint64_t value = 0U;
    bool any = false;
    while (index < length && data[index] >= '0' && data[index] <= '9') {
        uint64_t digit = (uint64_t)(data[index] - '0');
        if (value > (UINT64_MAX - digit) / 10U) {
            value = UINT64_MAX;
        } else {
            value = value * 10U + digit;
        }
        any = true;
        ++index;
    }
    if (!any) return 0;
    if (negative) {
        if (value > ((uint64_t)INT64_MAX + 1U)) return INT64_MIN;
        if (value == ((uint64_t)INT64_MAX + 1U)) return INT64_MIN;
        return -(int64_t)value;
    }
    if (value > (uint64_t)INT64_MAX) return INT64_MAX;
    return (int64_t)value;
}

static size_t count_lines(const uint8_t *data, size_t length) {
    size_t count = 0U;
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(data, length, &offset, &line, &line_length)) ++count;
    return count;
}

static void count_text(const uint8_t *data, size_t length, uint64_t *lines,
                       uint64_t *words, uint64_t *bytes) {
    uint64_t line_count = 0U;
    uint64_t word_count = 0U;
    bool in_word = false;
    for (size_t i = 0U; i < length; ++i) {
        uint8_t value = data[i];
        if (value == '\n') ++line_count;
        bool space = value == ' ' || value == '\t' || value == '\n' ||
                     value == '\r';
        if (!space && !in_word) {
            ++word_count;
            in_word = true;
        } else if (space) {
            in_word = false;
        }
    }
    *lines = line_count;
    *words = word_count;
    *bytes = (uint64_t)length;
}

static bool expand_character_set(const char *text, uint8_t *out,
                                 size_t capacity, size_t *count) {
    size_t at = 0U;
    for (size_t i = 0U; text[i] != '\0'; ++i) {
        if (text[i + 1U] == '-' && text[i + 2U] != '\0') {
            uint8_t first = (uint8_t)text[i];
            uint8_t last = (uint8_t)text[i + 2U];
            if (last < first) return false;
            for (uint8_t value = first;; ++value) {
                if (at >= capacity) return false;
                out[at++] = value;
                if (value == last) break;
            }
            i += 2U;
        } else {
            if (at >= capacity) return false;
            out[at++] = (uint8_t)text[i];
        }
    }
    *count = at;
    return true;
}

static void store_history(const char *line) {
    size_t length = text_length(line);
    if (length == 0U) return;
    if (history_count == HISTORY_LIMIT) {
        for (size_t i = 1U; i < HISTORY_LIMIT; ++i) {
            size_t previous_length = text_length(history_lines[i]);
            for (size_t j = 0U; j <= previous_length; ++j) {
                history_lines[i - 1U][j] = history_lines[i][j];
            }
        }
        history_count = HISTORY_LIMIT - 1U;
    }
    size_t available = INPUT_BUFFER_SIZE - 1U;
    if (length > available) length = available;
    for (size_t i = 0U; i < length; ++i) history_lines[history_count][i] = line[i];
    history_lines[history_count][length] = '\0';
    ++history_count;
}

static const char *process_error_text(int64_t error) {
    switch (error) {
        case CLONK_PROCESS_ERR_INVALID: return "invalid or unsupported ELF executable";
        case CLONK_PROCESS_ERR_PATH: return "invalid or unterminated path";
        case CLONK_PROCESS_ERR_NOT_FOUND: return "executable not found";
        case CLONK_PROCESS_ERR_IS_DIRECTORY: return "path is a directory";
        case CLONK_PROCESS_ERR_NO_MEMORY: return "out of memory";
        case CLONK_PROCESS_ERR_LIMIT: return "process table is full";
        case CLONK_PROCESS_ERR_IO: return "filesystem I/O error";
        case CLONK_PROCESS_ERR_IMAGE_LIMIT: return "executable exceeds the 1 MiB image limit";
        default: return "process creation failed";
    }
}

static void command_exec(const char *path, const uint64_t *argv, uint64_t argc) {
    (void)write_text("Loading ");
    (void)write_text(path);
    (void)write_text("...\n");

    int64_t pid = syscall3(CLONK_SYS_SPAWN, (uint64_t)(uintptr_t)path,
                           (uint64_t)(uintptr_t)argv, argc);
    if (pid < 0) {
        command_status = 1;
        (void)write_text("exec: ");
        (void)write_text(process_error_text(pid));
        (void)write_text("\n");
        return;
    }

    (void)write_text("Created process PID ");
    write_signed_number(pid);
    (void)write_text("\n");

    int64_t status = INT64_MIN;
    int64_t waited = syscall2(CLONK_SYS_WAIT, (uint64_t)pid,
                              (uint64_t)(uintptr_t)&status);
    if (waited != pid) {
        command_status = 1;
        (void)write_text("exec: wait failed; return value ");
        write_signed_number(waited);
        (void)write_text("\n");
        return;
    }
    if (status == 0) {
        command_status = 0;
    } else if (status > 0 && status <= 255) {
        command_status = (int)status;
    } else {
        command_status = 1;
    }
    (void)write_text("Process ");
    write_signed_number(pid);
    (void)write_text(" exited with status ");
    write_signed_number(status);
    (void)write_text(".\n");
}

static void command_spawn(const char *path, const uint64_t *argv, uint64_t argc) {
    int64_t pid = syscall3(CLONK_SYS_SPAWN, (uint64_t)(uintptr_t)path,
                           (uint64_t)(uintptr_t)argv, argc);
    if (pid < 0) {
        (void)write_text("spawn: ");
        (void)write_text(process_error_text(pid));
        (void)write_text("\n");
        return;
    }
    (void)write_text("Spawned process PID ");
    write_signed_number(pid);
    (void)write_text("\n");
}

static void command_ls(const char *path) {
    int64_t descriptor = fs_open(path, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) {
        print_filesystem_error("ls", descriptor);
        return;
    }

    size_t count = 0;
    bool failed = false;
    clonk_fs_dirent entry;
    for (;;) {
        int64_t rc = fs_readdir((uint64_t)descriptor, &entry);
        if (rc == 0) break;
        if (rc < 0) {
            print_filesystem_error("ls", rc);
            failed = true;
            break;
        }
        if (rc != 1 || entry.name[0] == '\0' ||
            (entry.type != CLONK_FS_TYPE_FILE && entry.type != CLONK_FS_TYPE_DIR)) {
            print_filesystem_error("ls", CLONK_FS_ERR_OPERATION);
            failed = true;
            break;
        }
        size_t name_length = text_length(entry.name);
        if (strings_equal(entry.name, name_length, ".") ||
            strings_equal(entry.name, name_length, "..")) {
            continue;
        }
        (void)write_text(entry.name);
        (void)write_text(entry.type == CLONK_FS_TYPE_DIR ? "/\n" : "\n");
        ++count;
    }
    if (count == 0U && !failed) (void)write_text("(empty)\n");
    if (fs_close((uint64_t)descriptor) != 0) {
        print_filesystem_error("ls", CLONK_FS_ERR_BAD_HANDLE);
    }
}

static void command_touch(const char *path) {
    int64_t descriptor = fs_open(path, CLONK_FS_OPEN_WRITE | CLONK_FS_OPEN_CREATE);
    if (descriptor <= 0) {
        print_filesystem_error("touch", descriptor);
        return;
    }
    if (fs_close((uint64_t)descriptor) != 0) {
        print_filesystem_error("touch", CLONK_FS_ERR_BAD_HANDLE);
        return;
    }
    (void)write_text("created ");
    (void)write_text(path);
    (void)write_text("\n");
}

static void command_write(const char *path, const char *text) {
    int64_t descriptor = fs_open(path, CLONK_FS_OPEN_WRITE | CLONK_FS_OPEN_CREATE |
                                      CLONK_FS_OPEN_TRUNCATE);
    if (descriptor <= 0) {
        print_filesystem_error("write", descriptor);
        return;
    }

    size_t length = text_length(text);
    size_t offset = 0;
    bool succeeded = true;
    while (offset < length) {
        size_t amount = length - offset;
        if (amount > CLONK_FS_MAX_TRANSFER) amount = CLONK_FS_MAX_TRANSFER;
        int64_t written = fs_write((uint64_t)descriptor, text + offset, amount);
        if (written <= 0 || (uint64_t)written > amount) {
            print_filesystem_error("write",
                                   written < 0 ? written : CLONK_FS_ERR_OPERATION);
            succeeded = false;
            break;
        }
        offset += (size_t)written;
    }
    if (fs_close((uint64_t)descriptor) != 0) {
        print_filesystem_error("write", CLONK_FS_ERR_BAD_HANDLE);
        succeeded = false;
    }
    if (succeeded) {
        (void)write_text("wrote ");
        (void)write_text(path);
        (void)write_text("\n");
    }
}

static void command_mkdir(const char *path) {
    int64_t rc = fs_mkdir(path);
    if (rc != 0) {
        print_filesystem_error("mkdir", rc);
        return;
    }
    (void)write_text("created directory ");
    (void)write_text(path);
    (void)write_text("\n");
}

static void command_rmdir(const char *path) {
    int64_t rc = fs_rmdir(path);
    if (rc != 0) {
        print_filesystem_error("rmdir", rc);
        return;
    }
    (void)write_text("removed directory ");
    (void)write_text(path);
    (void)write_text("\n");
}

static void command_pwd(void) {
    char cwd[CLONK_FS_MAX_PATH];
    int64_t rc = sys_getcwd(cwd, sizeof(cwd));
    if (rc != 0) {
        print_filesystem_error("pwd", rc);
        return;
    }
    (void)write_text(cwd);
    (void)write_text("\n");
}

static void command_cd(const char *path) {
    char current[CLONK_FS_MAX_PATH];
    int64_t rc = sys_getcwd(current, sizeof(current));
    if (rc != 0) {
        print_filesystem_error("cd", rc);
        return;
    }

    if (texts_equal(path, "-")) {
        if (!previous_cwd_valid) {
            (void)write_text("cd: no previous directory\n");
            return;
        }
        rc = sys_chdir(previous_cwd);
        if (rc != 0) {
            print_filesystem_error("cd", rc);
            return;
        }
        for (size_t i = 0U; i <= text_length(current); ++i) {
            previous_cwd[i] = current[i];
        }
        return;
    }

    rc = sys_chdir(path);
    if (rc != 0) {
        print_filesystem_error("cd", rc);
        return;
    }
    for (size_t i = 0U; i <= text_length(current); ++i) {
        previous_cwd[i] = current[i];
    }
    previous_cwd_valid = true;
}

static void command_rm(const char *path) {
    int64_t rc = fs_unlink(path);
    if (rc != 0) {
        print_filesystem_error("rm", rc);
        return;
    }
    (void)write_text("removed ");
    (void)write_text(path);
    (void)write_text("\n");
}

static void command_cat_files(char **paths, size_t count) {
    if (count == 0U) {
        size_t length = 0U;
        int64_t rc = load_stream(NULL, text_buffer, sizeof(text_buffer), &length);
        if (rc != 0) {
            print_filesystem_error("cat", rc);
            return;
        }
        write_slice(text_buffer, length);
        if (length != 0U && text_buffer[length - 1U] != '\n') {
            (void)write_text("\n");
        }
        return;
    }
    if (!resolve_command_paths(paths, count)) {
        (void)write_text("cat: invalid path\n");
        return;
    }
    for (size_t i = 0U; i < count; ++i) {
        size_t length = 0U;
        int64_t rc = load_file(paths[i], text_buffer, sizeof(text_buffer), &length);
        if (rc != 0) {
            print_filesystem_error("cat", rc);
            continue;
        }
        write_slice(text_buffer, length);
        if (length != 0U && text_buffer[length - 1U] != '\n') {
            (void)write_text("\n");
        }
    }
}

static void command_uname(const char *option) {
    if (option == NULL || strings_equal(option, text_length(option), "-s")) {
        (void)write_text("Clonk\n");
    } else if (strings_equal(option, text_length(option), "-r")) {
        (void)write_text("0.1.1\n");
    } else if (strings_equal(option, text_length(option), "-n")) {
        (void)write_text("clonk\n");
    } else if (strings_equal(option, text_length(option), "-m")) {
        (void)write_text("x86_64\n");
    } else if (strings_equal(option, text_length(option), "-a")) {
        (void)write_text("Clonk clonk 0.1.1 x86_64 GNU/Clonk\n");
    } else {
        (void)write_text("Usage: uname [-s|-n|-r|-m|-a]\n");
    }
}

static void command_printf(char **tokens, size_t count) {
    if (count == 0U) {
        (void)write_text("Usage: printf FORMAT [ARGUMENT...]\n");
        return;
    }
    const char *format = tokens[0];
    size_t argument = 1U;
    for (size_t i = 0U; format[i] != '\0'; ++i) {
        char character = format[i];
        if (character == '\\' && format[i + 1U] != '\0') {
            ++i;
            if (format[i] == 'n') (void)write_character('\n');
            else if (format[i] == 't') (void)write_character('\t');
            else if (format[i] == 'r') (void)write_character('\r');
            else (void)write_character(format[i]);
            continue;
        }
        if (character != '%') {
            (void)write_character(character);
            continue;
        }
        if (format[i + 1U] == '\0') {
            (void)write_character('%');
            break;
        }
        ++i;
        char conversion = format[i];
        if (conversion == '%') {
            (void)write_character('%');
        } else if (argument >= count) {
            (void)write_text("(null)");
        } else if (conversion == 's') {
            (void)write_text(tokens[argument++]);
        } else if (conversion == 'd' || conversion == 'i') {
            int64_t value = 0;
            if (!parse_signed_number(tokens[argument], &value)) value = 0;
            write_signed_number(value);
            ++argument;
        } else if (conversion == 'u') {
            uint64_t value = 0U;
            if (!parse_unsigned_number(tokens[argument], &value)) value = 0U;
            write_unsigned_number(value);
            ++argument;
        } else if (conversion == 'c') {
            char value = tokens[argument][0];
            (void)write_character(value == '\0' ? ' ' : value);
            ++argument;
        } else {
            (void)write_character('%');
            (void)write_character(conversion);
        }
    }
}

static void command_seq(char **tokens, size_t count) {
    int64_t start = 1;
    int64_t step = 1;
    int64_t end = 0;
    if (count == 1U) {
        if (!parse_signed_number(tokens[0], &end)) {
            (void)write_text("seq: invalid number\n");
            return;
        }
        if (end < start) step = -1;
    } else if (count == 2U) {
        if (!parse_signed_number(tokens[0], &start) ||
            !parse_signed_number(tokens[1], &end)) {
            (void)write_text("seq: invalid number\n");
            return;
        }
        step = end >= start ? 1 : -1;
    } else if (count == 3U) {
        if (!parse_signed_number(tokens[0], &start) ||
            !parse_signed_number(tokens[1], &step) ||
            !parse_signed_number(tokens[2], &end)) {
            (void)write_text("seq: invalid number\n");
            return;
        }
        if (step == 0) {
            (void)write_text("seq: zero increment\n");
            return;
        }
    } else {
        (void)write_text("Usage: seq [START [INCREMENT]] END\n");
        return;
    }

    size_t emitted = 0U;
    int64_t value = start;
    for (;;) {
        if (step > 0 ? value > end : value < end) break;
        write_signed_number(value);
        (void)write_text("\n");
        if (++emitted >= 10000U) break;
        __int128 next = (__int128)value + (__int128)step;
        if (next < INT64_MIN || next > INT64_MAX) break;
        value = (int64_t)next;
    }
}

#define FACTOR_MAX 1000000000000ULL

static void print_prime_factors(uint64_t number) {
    write_unsigned_number(number);
    (void)write_text(":");
    if (number <= 1U) {
        (void)write_text("\n");
        return;
    }
    uint64_t remaining = number;
    for (uint64_t factor = 2U; factor <= remaining / factor; ++factor) {
        while (remaining % factor == 0U) {
            (void)write_text(" ");
            write_unsigned_number(factor);
            remaining /= factor;
        }
    }
    if (remaining > 1U) {
        (void)write_text(" ");
        write_unsigned_number(remaining);
    }
    (void)write_text("\n");
}

static void command_factor(char **tokens, size_t count) {
    if (count == 0U) {
        (void)write_text("Usage: factor NUMBER...\n");
        return;
    }
    for (size_t i = 0U; i < count; ++i) {
        uint64_t number = 0U;
        if (!parse_unsigned_number(tokens[i], &number)) {
            (void)write_text("factor: invalid number: ");
            (void)write_text(tokens[i]);
            (void)write_text("\n");
            continue;
        }
        if (number > FACTOR_MAX) {
            (void)write_text("factor: number too large for trial division\n");
            continue;
        }
        print_prime_factors(number);
    }
}

static bool write_arithmetic_result(__int128 value) {
    if (value < (__int128)INT64_MIN || value > (__int128)INT64_MAX) {
        (void)write_text("expr: integer overflow\n");
        return false;
    }
    write_signed_number((int64_t)value);
    (void)write_text("\n");
    return true;
}

static void command_expr(char **tokens, size_t count) {
    if (count == 1U) {
        (void)write_text(tokens[0]);
        (void)write_text("\n");
        return;
    }
    if (count == 2U && strings_equal(tokens[0], 6U, "length")) {
        write_unsigned_number((uint64_t)text_length(tokens[1]));
        (void)write_text("\n");
        return;
    }
    if (count != 3U) {
        (void)write_text("Usage: expr LENGTH STRING | expr A OP B\n");
        return;
    }
    int64_t left = 0;
    int64_t right = 0;
    if (!parse_signed_number(tokens[0], &left) ||
        !parse_signed_number(tokens[2], &right)) {
        (void)write_text("expr: invalid number\n");
        return;
    }
    const char *operation = tokens[1];
    if (texts_equal(operation, "=") || texts_equal(operation, "==")) {
        (void)write_text(left == right ? "1\n" : "0\n");
        return;
    }
    if (texts_equal(operation, "!=")) {
        (void)write_text(left != right ? "1\n" : "0\n");
        return;
    }
    if (texts_equal(operation, "<")) {
        (void)write_text(left < right ? "1\n" : "0\n");
        return;
    }
    if (texts_equal(operation, "<=")) {
        (void)write_text(left <= right ? "1\n" : "0\n");
        return;
    }
    if (texts_equal(operation, ">")) {
        (void)write_text(left > right ? "1\n" : "0\n");
        return;
    }
    if (texts_equal(operation, ">=")) {
        (void)write_text(left >= right ? "1\n" : "0\n");
        return;
    }
    if (texts_equal(operation, "+")) {
        (void)write_arithmetic_result((__int128)left + (__int128)right);
        return;
    }
    if (texts_equal(operation, "-")) {
        (void)write_arithmetic_result((__int128)left - (__int128)right);
        return;
    }
    if (texts_equal(operation, "*")) {
        (void)write_arithmetic_result((__int128)left * (__int128)right);
        return;
    }
    if (texts_equal(operation, "/") || texts_equal(operation, "%")) {
        if (right == 0) {
            (void)write_text("expr: division by zero\n");
            return;
        }
        if (left == INT64_MIN && right == -1) {
            (void)write_text("expr: integer overflow\n");
            return;
        }
        int64_t result = texts_equal(operation, "/") ? left / right
                                                     : left % right;
        write_signed_number(result);
        (void)write_text("\n");
        return;
    }
    (void)write_text("expr: unknown operator: ");
    (void)write_text(operation);
    (void)write_text("\n");
}

static void command_wc(char **tokens, size_t count) {
    bool want_lines = false;
    bool want_words = false;
    bool want_bytes = false;
    size_t index = 0U;
    while (index < count && tokens[index][0] == '-' && tokens[index][1] != '\0') {
        for (size_t i = 1U; tokens[index][i] != '\0'; ++i) {
            if (tokens[index][i] == 'l') want_lines = true;
            else if (tokens[index][i] == 'w') want_words = true;
            else if (tokens[index][i] == 'c') want_bytes = true;
            else {
                (void)write_text("Usage: wc [-lwc] FILE...\n");
                return;
            }
        }
        ++index;
    }
    if (!want_lines && !want_words && !want_bytes) {
        want_lines = true;
        want_words = true;
        want_bytes = true;
    }
    if (index < count && !resolve_command_paths(tokens + index, count - index)) {
        (void)write_text("wc: invalid path\n");
        return;
    }

    uint64_t total_lines = 0U;
    uint64_t total_words = 0U;
    uint64_t total_bytes = 0U;
    size_t files = index == count ? 1U : count - index;
    for (size_t file = 0U; file < files; ++file) {
        const char *path = index == count ? NULL : tokens[index + file];
        size_t length = 0U;
        int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
        if (rc != 0) {
            print_filesystem_error("wc", rc);
            continue;
        }
        uint64_t lines = 0U;
        uint64_t words = 0U;
        uint64_t bytes = 0U;
        count_text(text_buffer, length, &lines, &words, &bytes);
        if (want_lines) {
            write_unsigned_number(lines);
            (void)write_text(" ");
        }
        if (want_words) {
            write_unsigned_number(words);
            (void)write_text(" ");
        }
        if (want_bytes) {
            write_unsigned_number(bytes);
            (void)write_text(" ");
        }
        (void)write_text(path == NULL ? "-" : path);
        (void)write_text("\n");
        total_lines += lines;
        total_words += words;
        total_bytes += bytes;
    }
    if (files > 1U) {
        if (want_lines) {
            write_unsigned_number(total_lines);
            (void)write_text(" ");
        }
        if (want_words) {
            write_unsigned_number(total_words);
            (void)write_text(" ");
        }
        if (want_bytes) {
            write_unsigned_number(total_bytes);
            (void)write_text(" ");
        }
        (void)write_text("total\n");
    }
}

static void command_head_tail(char **tokens, size_t count, bool tail) {
    const char *name = tail ? "tail" : "head";
    uint64_t wanted = 10U;
    size_t index = 0U;
    if (index + 1U < count && strings_equal(tokens[index], 2U, "-n") &&
        parse_unsigned_number(tokens[index + 1U], &wanted)) {
        index += 2U;
    } else if (index < count && tokens[index][0] == '-' &&
               parse_unsigned_number(tokens[index] + 1U, &wanted)) {
        ++index;
    }
    char *path = index < count ? tokens[index] : NULL;
    if (path != NULL && !resolve_command_paths(&path, 1U)) {
        (void)write_text(name);
        (void)write_text(": invalid path\n");
        return;
    }

    size_t length = 0U;
    int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error(name, rc);
        return;
    }
    size_t total = count_lines(text_buffer, length);
    size_t start = 0U;
    size_t stop = total < wanted ? total : (size_t)wanted;
    if (tail && total > wanted) {
        start = total - (size_t)wanted;
        stop = total;
    }

    size_t current = 0U;
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        if (current >= start && current < stop) write_text_line(line, line_length);
        ++current;
    }
}

static void command_grep(char **tokens, size_t count) {
    bool ignore_case = false;
    bool invert = false;
    bool show_numbers = false;
    bool count_only = false;
    bool files_only = false;
    size_t index = 0U;
    while (index < count && tokens[index][0] == '-' && tokens[index][1] != '\0') {
        for (size_t i = 1U; tokens[index][i] != '\0'; ++i) {
            char option = tokens[index][i];
            if (option == 'i') ignore_case = true;
            else if (option == 'v') invert = true;
            else if (option == 'n') show_numbers = true;
            else if (option == 'c') count_only = true;
            else if (option == 'l') files_only = true;
            else {
                (void)write_text("Usage: grep [-ivncl] PATTERN FILE...\n");
                return;
            }
        }
        ++index;
    }
    if (index >= count) {
        (void)write_text("Usage: grep [-ivncl] PATTERN FILE...\n");
        return;
    }
    const char *pattern = tokens[index++];
    if (index < count && !resolve_command_paths(tokens + index, count - index)) {
        (void)write_text("grep: invalid path\n");
        return;
    }
    size_t files = index == count ? 1U : count - index;
    bool prefix_path = files > 1U;
    for (size_t file = 0U; file < files; ++file) {
        const char *path = index == count ? NULL : tokens[index + file];
        size_t length = 0U;
        int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
        if (rc != 0) {
            print_filesystem_error("grep", rc);
            continue;
        }
        size_t matched = 0U;
        size_t offset = 0U;
        const uint8_t *line;
        size_t line_length;
        size_t number = 0U;
        while (next_line(text_buffer, length, &offset, &line, &line_length)) {
            ++number;
            bool hit = contains_text(line, line_length, pattern, ignore_case);
            if (invert) hit = !hit;
            if (!hit) continue;
            ++matched;
            if (!count_only && !files_only) {
                if (prefix_path) {
                    (void)write_text(path == NULL ? "-" : path);
                    (void)write_text(":");
                }
                if (show_numbers) {
                    write_unsigned_number(number);
                    (void)write_text(":");
                }
                write_text_line(line, line_length);
            }
        }
        if (files_only && matched != 0U) {
            (void)write_text(path == NULL ? "-" : path);
            (void)write_text("\n");
        } else if (count_only) {
            if (prefix_path) {
                (void)write_text(path == NULL ? "-" : path);
                (void)write_text(":");
            }
            write_unsigned_number(matched);
            (void)write_text("\n");
        }
    }
}

static int sort_compare_lines(size_t left_index, size_t right_index,
                              bool numeric, bool fold_case) {
    const uint8_t *left = text_buffer + line_offsets[left_index];
    const uint8_t *right = text_buffer + line_offsets[right_index];
    size_t left_length = line_lengths[left_index];
    size_t right_length = line_lengths[right_index];
    if (numeric) {
        int64_t a = slice_to_number(left, left_length);
        int64_t b = slice_to_number(right, right_length);
        if (a < b) return -1;
        if (a > b) return 1;
        return 0;
    }
    return fold_case ? compare_slices_fold(left, left_length, right, right_length)
                     : compare_slices(left, left_length, right, right_length);
}

static bool collect_lines(size_t length, const char *command,
                          size_t *line_count_out) {
    size_t line_count = 0U;
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        if (line_count >= MAX_LINE_RECORDS) {
            (void)write_text(command);
            (void)write_text(": too many lines\n");
            return false;
        }
        line_offsets[line_count] = (size_t)(line - text_buffer);
        line_lengths[line_count] = line_length;
        ++line_count;
    }
    *line_count_out = line_count;
    return true;
}

static void command_sort(char **tokens, size_t count) {
    bool numeric = false;
    bool reverse = false;
    bool unique = false;
    bool fold_case = false;
    size_t index = 0U;
    while (index < count && tokens[index][0] == '-' && tokens[index][1] != '\0') {
        for (size_t i = 1U; tokens[index][i] != '\0'; ++i) {
            char option = tokens[index][i];
            if (option == 'n') numeric = true;
            else if (option == 'r') reverse = true;
            else if (option == 'u') unique = true;
            else if (option == 'f') fold_case = true;
            else {
                (void)write_text("Usage: sort [-nruf] [FILE]\n");
                return;
            }
        }
        ++index;
    }
    if (index + 1U < count) {
        (void)write_text("Usage: sort [-nruf] [FILE]\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(index < count ? tokens[index] : NULL, text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("sort", rc);
        return;
    }
    size_t line_count = 0U;
    if (!collect_lines(length, "sort", &line_count)) return;
    for (size_t i = 1U; i < line_count; ++i) {
        for (size_t j = i; j > 0U; --j) {
            int comparison = sort_compare_lines(j, j - 1U, numeric, fold_case);
            if (reverse) comparison = -comparison;
            if (comparison >= 0) break;
            size_t saved_offset = line_offsets[j];
            size_t saved_length = line_lengths[j];
            line_offsets[j] = line_offsets[j - 1U];
            line_lengths[j] = line_lengths[j - 1U];
            line_offsets[j - 1U] = saved_offset;
            line_lengths[j - 1U] = saved_length;
        }
    }
    for (size_t i = 0U; i < line_count; ++i) {
        if (unique && i > 0U &&
            sort_compare_lines(i, i - 1U, numeric, fold_case) == 0) {
            continue;
        }
        write_text_line(text_buffer + line_offsets[i], line_lengths[i]);
    }
}

static void command_uniq(char **tokens, size_t count) {
    bool show_counts = false;
    bool only_duplicates = false;
    bool only_unique = false;
    bool fold_case = false;
    size_t index = 0U;
    while (index < count && tokens[index][0] == '-' && tokens[index][1] != '\0') {
        for (size_t i = 1U; tokens[index][i] != '\0'; ++i) {
            char option = tokens[index][i];
            if (option == 'c') show_counts = true;
            else if (option == 'd') only_duplicates = true;
            else if (option == 'u') only_unique = true;
            else if (option == 'i') fold_case = true;
            else {
                (void)write_text("Usage: uniq [-cdui] [FILE]\n");
                return;
            }
        }
        ++index;
    }
    if (index + 1U < count) {
        (void)write_text("Usage: uniq [-cdui] [FILE]\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(index < count ? tokens[index] : NULL, text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("uniq", rc);
        return;
    }
    size_t line_count = 0U;
    if (!collect_lines(length, "uniq", &line_count)) return;
    size_t start = 0U;
    while (start < line_count) {
        size_t end = start + 1U;
        while (end < line_count) {
            const uint8_t *left = text_buffer + line_offsets[start];
            const uint8_t *right = text_buffer + line_offsets[end];
            int comparison = fold_case
                ? compare_slices_fold(left, line_lengths[start], right,
                                      line_lengths[end])
                : compare_slices(left, line_lengths[start], right,
                                 line_lengths[end]);
            if (comparison != 0) break;
            ++end;
        }
        size_t repetitions = end - start;
        bool duplicate = repetitions > 1U;
        if ((only_duplicates && !duplicate) || (only_unique && duplicate)) {
            start = end;
            continue;
        }
        if (show_counts) {
            write_padded_number((uint64_t)repetitions, 7U);
            (void)write_text(" ");
        }
        write_text_line(text_buffer + line_offsets[start], line_lengths[start]);
        start = end;
    }
}

static void command_rev(char **tokens, size_t count) {
    if (count > 1U) {
        (void)write_text("Usage: rev [FILE]\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(count == 0U ? NULL : tokens[0], text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("rev", rc);
        return;
    }
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        for (size_t i = 0U; i < line_length; ++i) {
            text_buffer2[i] = line[line_length - 1U - i];
        }
        write_text_line(text_buffer2, line_length);
    }
}

static void write_padded_number(uint64_t value, size_t width) {
    char digits[20];
    size_t count = 0U;
    do {
        digits[count++] = (char)('0' + value % 10U);
        value /= 10U;
    } while (value != 0U);
    for (size_t i = count; i < width; ++i) (void)write_character(' ');
    while (count != 0U) (void)write_character(digits[--count]);
}

static void write_zero_padded_number(uint64_t value, size_t width) {
    char digits[20];
    size_t count = 0U;
    do {
        digits[count++] = (char)('0' + value % 10U);
        value /= 10U;
    } while (value != 0U);
    for (size_t i = count; i < width; ++i) (void)write_character('0');
    while (count != 0U) (void)write_character(digits[--count]);
}

static void write_hex_number(uint64_t value, size_t width) {
    static const char hex_digits[] = "0123456789abcdef";
    char digits[16];
    size_t count = 0U;
    do {
        digits[count++] = hex_digits[value & 0xFU];
        value >>= 4U;
    } while (value != 0U);
    for (size_t i = count; i < width; ++i) (void)write_character('0');
    while (count != 0U) (void)write_character(digits[--count]);
}

static void write_octal_number(uint64_t value, size_t width) {
    char digits[24];
    size_t count = 0U;
    do {
        digits[count++] = (char)('0' + (value & 7U));
        value >>= 3U;
    } while (value != 0U);
    for (size_t i = count; i < width; ++i) (void)write_character('0');
    while (count != 0U) (void)write_character(digits[--count]);
}

static void command_nl(char **tokens, size_t count) {
    if (count > 1U) {
        (void)write_text("Usage: nl [FILE]\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(count == 0U ? NULL : tokens[0], text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("nl", rc);
        return;
    }
    uint64_t number = 1U;
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        write_padded_number(number++, 6U);
        (void)write_text("\t");
        write_text_line(line, line_length);
    }
}

static void command_strings(char **tokens, size_t count) {
    if (count > 1U) {
        (void)write_text("Usage: strings [FILE]\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(count == 0U ? NULL : tokens[0], text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("strings", rc);
        return;
    }
    size_t start = 0U;
    for (size_t i = 0U; i <= length; ++i) {
        uint8_t value = i < length ? text_buffer[i] : 0U;
        bool printable = value >= 0x20U && value <= 0x7EU;
        if (printable) continue;
        if (i >= start + 4U) write_text_line(text_buffer + start, i - start);
        start = i + 1U;
    }
}

static void command_tr(char **tokens, size_t count) {
    if (count != 2U && count != 3U) {
        (void)write_text("Usage: tr SET1 SET2 [FILE]\n");
        return;
    }
    uint8_t set1[256];
    uint8_t set2[256];
    size_t set1_count = 0U;
    size_t set2_count = 0U;
    if (!expand_character_set(tokens[0], set1, sizeof(set1), &set1_count) ||
        !expand_character_set(tokens[1], set2, sizeof(set2), &set2_count)) {
        (void)write_text("tr: invalid character set\n");
        return;
    }
    uint8_t map[256];
    for (size_t i = 0U; i < sizeof(map); ++i) map[i] = (uint8_t)i;
    size_t pairs = set1_count < set2_count ? set1_count : set2_count;
    for (size_t i = 0U; i < pairs; ++i) map[set1[i]] = set2[i];

    size_t length = 0U;
    int64_t rc = load_stream(count == 3U ? tokens[2] : NULL, text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("tr", rc);
        return;
    }
    for (size_t i = 0U; i < length; ++i) text_buffer[i] = map[text_buffer[i]];
    write_slice(text_buffer, length);
    (void)write_text("\n");
}

static bool parse_cut_fields(const char *text, uint8_t *selected) {
    for (size_t i = 0U; i < MAX_CUT_FIELDS; ++i) selected[i] = 0U;
    const char *cursor = text;
    if (cursor == NULL || *cursor == '\0') return false;
    while (*cursor != '\0') {
        if (*cursor < '0' || *cursor > '9') return false;
        uint64_t start = 0U;
        while (*cursor >= '0' && *cursor <= '9') {
            if (start <= MAX_CUT_FIELDS) {
                start = start * 10U + (uint64_t)(*cursor - '0');
            }
            ++cursor;
        }
        uint64_t end = start;
        if (*cursor == '-') {
            ++cursor;
            if (*cursor >= '0' && *cursor <= '9') {
                end = 0U;
                while (*cursor >= '0' && *cursor <= '9') {
                    if (end <= MAX_CUT_FIELDS) {
                        end = end * 10U + (uint64_t)(*cursor - '0');
                    }
                    ++cursor;
                }
            } else {
                end = UINT64_MAX;
            }
        }
        if (start == 0U || end < start) return false;
        uint64_t limit = end < (uint64_t)MAX_CUT_FIELDS ? end
                                                        : (uint64_t)MAX_CUT_FIELDS;
        for (uint64_t field = start; field <= limit; ++field) {
            selected[field - 1U] = 1U;
        }
        if (*cursor == ',') {
            ++cursor;
            if (*cursor == '\0') return false;
        } else if (*cursor != '\0') {
            return false;
        }
    }
    return true;
}

static void command_cut(char **tokens, size_t count) {
    char delimiter = '\t';
    uint8_t selected[MAX_CUT_FIELDS];
    bool have_fields = false;
    bool only_delimited = false;
    size_t index = 0U;
    while (index < count && tokens[index][0] == '-' && tokens[index][1] != '\0') {
        if (strings_equal(tokens[index], 2U, "-d") && index + 1U < count) {
            delimiter = tokens[index + 1U][0];
            index += 2U;
        } else if (strings_equal(tokens[index], 2U, "-f") &&
                   index + 1U < count) {
            if (!parse_cut_fields(tokens[index + 1U], selected)) {
                (void)write_text("cut: invalid field list\n");
                return;
            }
            have_fields = true;
            index += 2U;
        } else if (strings_equal(tokens[index], 2U, "-s")) {
            only_delimited = true;
            ++index;
        } else if (tokens[index][1] == 'd' && tokens[index][2] != '\0') {
            delimiter = tokens[index][2];
            ++index;
        } else if (tokens[index][1] == 'f' && tokens[index][2] != '\0') {
            if (!parse_cut_fields(tokens[index] + 2U, selected)) {
                (void)write_text("cut: invalid field list\n");
                return;
            }
            have_fields = true;
            ++index;
        } else {
            (void)write_text("Usage: cut [-s] [-d DELIM] -f LIST [FILE]\n");
            return;
        }
    }
    if (!have_fields || index + 1U < count) {
        (void)write_text("Usage: cut [-s] [-d DELIM] -f LIST [FILE]\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(index < count ? tokens[index] : NULL, text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("cut", rc);
        return;
    }
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        bool has_delimiter = false;
        for (size_t i = 0U; i < line_length; ++i) {
            if (line[i] == (uint8_t)delimiter) {
                has_delimiter = true;
                break;
            }
        }
        if (!has_delimiter) {
            if (!only_delimited) write_text_line(line, line_length);
            continue;
        }
        uint64_t current = 1U;
        size_t start = 0U;
        bool wrote = false;
        for (size_t i = 0U; i <= line_length; ++i) {
            if (i != line_length && line[i] != (uint8_t)delimiter) continue;
            if (current <= (uint64_t)MAX_CUT_FIELDS && selected[current - 1U]) {
                if (wrote) (void)write_character(delimiter);
                write_slice(line + start, i - start);
                wrote = true;
            }
            ++current;
            start = i + 1U;
        }
        (void)write_text("\n");
    }
}

static void command_diff(char **tokens, size_t count) {
    if (count != 2U) {
        (void)write_text("Usage: diff FILE1 FILE2\n");
        return;
    }
    size_t left_length = 0U;
    size_t right_length = 0U;
    int64_t rc = load_file(tokens[0], text_buffer, sizeof(text_buffer), &left_length);
    if (rc != 0) {
        print_filesystem_error("diff", rc);
        return;
    }
    rc = load_file(tokens[1], text_buffer2, sizeof(text_buffer2), &right_length);
    if (rc != 0) {
        print_filesystem_error("diff", rc);
        return;
    }

    size_t left_offset = 0U;
    size_t right_offset = 0U;
    const uint8_t *left_line;
    const uint8_t *right_line;
    size_t left_line_length;
    size_t right_line_length;
    bool left_valid = next_line(text_buffer, left_length, &left_offset,
                                &left_line, &left_line_length);
    bool right_valid = next_line(text_buffer2, right_length, &right_offset,
                                 &right_line, &right_line_length);
    while (left_valid || right_valid) {
        if (left_valid && right_valid &&
            compare_slices(left_line, left_line_length,
                           right_line, right_line_length) == 0) {
            // fall through
        } else {
            if (left_valid) {
                (void)write_text("< ");
                write_text_line(left_line, left_line_length);
            } else {
                (void)write_text("> ");
                write_text_line(right_line, right_line_length);
            }
            if (right_valid && left_valid) {
                (void)write_text("> ");
                write_text_line(right_line, right_line_length);
            }
        }
        left_valid = next_line(text_buffer, left_length, &left_offset,
                               &left_line, &left_line_length);
        right_valid = next_line(text_buffer2, right_length, &right_offset,
                                &right_line, &right_line_length);
    }
}

static bool load_two_inputs(const char *command, char **tokens,
                            size_t *left_length, size_t *right_length) {
    if (!resolve_command_paths(tokens, 2U)) {
        (void)write_text(command);
        (void)write_text(": invalid path\n");
        return false;
    }
    int64_t rc = load_file(tokens[0], text_buffer, sizeof(text_buffer),
                           left_length);
    if (rc != 0) {
        print_filesystem_error(command, rc);
        return false;
    }
    rc = load_file(tokens[1], text_buffer2, sizeof(text_buffer2), right_length);
    if (rc != 0) {
        print_filesystem_error(command, rc);
        return false;
    }
    return true;
}

static void command_comm(char **tokens, size_t count) {
    if (count != 2U) {
        (void)write_text("Usage: comm FILE1 FILE2\n");
        return;
    }
    size_t left_length = 0U;
    size_t right_length = 0U;
    if (!load_two_inputs("comm", tokens, &left_length, &right_length)) return;

    size_t left_offset = 0U;
    size_t right_offset = 0U;
    const uint8_t *left_line = NULL;
    const uint8_t *right_line = NULL;
    size_t left_line_length = 0U;
    size_t right_line_length = 0U;
    bool left_valid = next_line(text_buffer, left_length, &left_offset,
                                &left_line, &left_line_length);
    bool right_valid = next_line(text_buffer2, right_length, &right_offset,
                                 &right_line, &right_line_length);
    while (left_valid || right_valid) {
        int comparison = 1;
        if (!left_valid) {
            comparison = 1;
        } else if (!right_valid) {
            comparison = -1;
        } else {
            comparison = compare_slices(left_line, left_line_length,
                                        right_line, right_line_length);
        }
        if (comparison < 0) {
            write_text_line(left_line, left_line_length);
            left_valid = next_line(text_buffer, left_length, &left_offset,
                                   &left_line, &left_line_length);
        } else if (comparison > 0) {
            (void)write_text("\t");
            write_text_line(right_line, right_line_length);
            right_valid = next_line(text_buffer2, right_length, &right_offset,
                                    &right_line, &right_line_length);
        } else {
            (void)write_text("\t\t");
            write_text_line(left_line, left_line_length);
            left_valid = next_line(text_buffer, left_length, &left_offset,
                                   &left_line, &left_line_length);
            right_valid = next_line(text_buffer2, right_length, &right_offset,
                                    &right_line, &right_line_length);
        }
    }
}

static bool line_key(const uint8_t *line, size_t length,
                     const uint8_t **key, size_t *key_length,
                     size_t *rest_offset) {
    size_t start = 0U;
    while (start < length && (line[start] == ' ' || line[start] == '\t')) {
        ++start;
    }
    if (start == length) return false;
    size_t end = start;
    while (end < length && line[end] != ' ' && line[end] != '\t') ++end;
    size_t rest = end;
    while (rest < length && (line[rest] == ' ' || line[rest] == '\t')) ++rest;
    *key = line + start;
    *key_length = end - start;
    *rest_offset = rest;
    return true;
}

static void command_join(char **tokens, size_t count) {
    if (count != 2U) {
        (void)write_text("Usage: join FILE1 FILE2\n");
        return;
    }
    size_t left_length = 0U;
    size_t right_length = 0U;
    if (!load_two_inputs("join", tokens, &left_length, &right_length)) return;

    size_t left_offset = 0U;
    size_t right_offset = 0U;
    const uint8_t *left_line = NULL;
    const uint8_t *right_line = NULL;
    size_t left_line_length = 0U;
    size_t right_line_length = 0U;
    bool left_valid = next_line(text_buffer, left_length, &left_offset,
                                &left_line, &left_line_length);
    bool right_valid = next_line(text_buffer2, right_length, &right_offset,
                                 &right_line, &right_line_length);
    while (left_valid && right_valid) {
        const uint8_t *left_key = NULL;
        const uint8_t *right_key = NULL;
        size_t left_key_length = 0U;
        size_t right_key_length = 0U;
        size_t left_rest = 0U;
        size_t right_rest = 0U;
        bool left_has_key = line_key(left_line, left_line_length, &left_key,
                                     &left_key_length, &left_rest);
        bool right_has_key = line_key(right_line, right_line_length, &right_key,
                                      &right_key_length, &right_rest);
        if (!left_has_key) {
            left_valid = next_line(text_buffer, left_length, &left_offset,
                                   &left_line, &left_line_length);
            continue;
        }
        if (!right_has_key) {
            right_valid = next_line(text_buffer2, right_length, &right_offset,
                                    &right_line, &right_line_length);
            continue;
        }

        int comparison = compare_slices(left_key, left_key_length,
                                        right_key, right_key_length);
        if (comparison < 0) {
            left_valid = next_line(text_buffer, left_length, &left_offset,
                                   &left_line, &left_line_length);
        } else if (comparison > 0) {
            right_valid = next_line(text_buffer2, right_length, &right_offset,
                                    &right_line, &right_line_length);
        } else {
            write_slice(left_key, left_key_length);
            if (left_rest < left_line_length) {
                (void)write_text(" ");
                write_slice(left_line + left_rest, left_line_length - left_rest);
            }
            if (right_rest < right_line_length) {
                (void)write_text(" ");
                write_slice(right_line + right_rest,
                            right_line_length - right_rest);
            }
            (void)write_text("\n");
            left_valid = next_line(text_buffer, left_length, &left_offset,
                                   &left_line, &left_line_length);
            right_valid = next_line(text_buffer2, right_length, &right_offset,
                                    &right_line, &right_line_length);
        }
    }
}

static void command_fold(char **tokens, size_t count) {
    uint64_t width = 80U;
    size_t index = 0U;
    if (count != 0U && tokens[0][0] == '-') {
        if (!strings_equal(tokens[0], 2U, "-w") || count < 2U ||
            !parse_unsigned_number(tokens[1], &width) || width == 0U ||
            width > 4096U) {
            (void)write_text("Usage: fold [-w WIDTH] [FILE]\n");
            return;
        }
        index = 2U;
    }
    if (count - index > 1U) {
        (void)write_text("Usage: fold [-w WIDTH] [FILE]\n");
        return;
    }

    size_t length = 0U;
    int64_t rc = load_stream(index < count ? tokens[index] : NULL, text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("fold", rc);
        return;
    }

    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        size_t position = 0U;
        do {
            size_t amount = line_length - position;
            if (amount > width) amount = (size_t)width;
            write_text_line(line + position, amount);
            position += amount;
        } while (position < line_length);
    }
}

static void command_expand(char **tokens, size_t count) {
    uint64_t tab_stop = 8U;
    size_t index = 0U;
    if (count != 0U && tokens[0][0] == '-') {
        if (!strings_equal(tokens[0], 2U, "-t") || count < 2U ||
            !parse_unsigned_number(tokens[1], &tab_stop) || tab_stop == 0U ||
            tab_stop > 64U) {
            (void)write_text("Usage: expand [-t TABSTOP] [FILE]\n");
            return;
        }
        index = 2U;
    }
    if (count - index > 1U) {
        (void)write_text("Usage: expand [-t TABSTOP] [FILE]\n");
        return;
    }

    size_t length = 0U;
    int64_t rc = load_stream(index < count ? tokens[index] : NULL, text_buffer,
                             sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("expand", rc);
        return;
    }

    uint64_t column = 0U;
    for (size_t i = 0U; i < length; ++i) {
        uint8_t value = text_buffer[i];
        if (value == '\t') {
            uint64_t spaces = tab_stop - (column % tab_stop);
            for (uint64_t j = 0U; j < spaces; ++j) {
                (void)write_character(' ');
            }
            column += spaces;
        } else {
            (void)write_character((char)value);
            column = value == '\n' ? 0U : column + 1U;
        }
    }
}

static void command_tac(char **tokens, size_t count) {
    if (count > 1U) {
        (void)write_text("Usage: tac [FILE]\n");
        return;
    }
    char *path = count == 0U ? NULL : tokens[0];
    if (path != NULL && !resolve_command_paths(&path, 1U)) {
        (void)write_text("tac: invalid path\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("tac", rc);
        return;
    }

    size_t line_count = 0U;
    size_t offset = 0U;
    const uint8_t *line;
    size_t line_length;
    while (next_line(text_buffer, length, &offset, &line, &line_length)) {
        if (line_count >= MAX_LINE_RECORDS) {
            (void)write_text("tac: too many lines\n");
            return;
        }
        line_offsets[line_count] = (size_t)(line - text_buffer);
        line_lengths[line_count] = line_length;
        ++line_count;
    }
    while (line_count != 0U) {
        --line_count;
        write_text_line(text_buffer + line_offsets[line_count],
                        line_lengths[line_count]);
    }
}

static void command_paste(char **tokens, size_t count) {
    if (count != 2U) {
        (void)write_text("Usage: paste FILE1 FILE2\n");
        return;
    }
    size_t left_length = 0U;
    size_t right_length = 0U;
    if (!load_two_inputs("paste", tokens, &left_length, &right_length)) return;

    size_t left_offset = 0U;
    size_t right_offset = 0U;
    const uint8_t *left_line = NULL;
    const uint8_t *right_line = NULL;
    size_t left_line_length = 0U;
    size_t right_line_length = 0U;
    bool left_valid = next_line(text_buffer, left_length, &left_offset,
                                &left_line, &left_line_length);
    bool right_valid = next_line(text_buffer2, right_length, &right_offset,
                                 &right_line, &right_line_length);
    while (left_valid || right_valid) {
        if (left_valid) {
            write_slice(left_line, left_line_length);
            left_valid = next_line(text_buffer, left_length, &left_offset,
                                   &left_line, &left_line_length);
        }
        if (left_valid || right_valid) {
            (void)write_character('\t');
        }
        if (right_valid) {
            write_slice(right_line, right_line_length);
            right_valid = next_line(text_buffer2, right_length, &right_offset,
                                    &right_line, &right_line_length);
        }
        (void)write_text("\n");
    }
}

static void command_unexpand(char **tokens, size_t count) {
    uint64_t tab_stop = 8U;
    size_t index = 0U;
    if (count != 0U && tokens[0][0] == '-') {
        if (!strings_equal(tokens[0], 2U, "-t") || count < 2U ||
            !parse_unsigned_number(tokens[1], &tab_stop) || tab_stop == 0U ||
            tab_stop > 64U) {
            (void)write_text("Usage: unexpand [-t TABSTOP] [FILE]\n");
            return;
        }
        index = 2U;
    }
    if (count - index > 1U) {
        (void)write_text("Usage: unexpand [-t TABSTOP] [FILE]\n");
        return;
    }

    char *path = index < count ? tokens[index] : NULL;
    if (path != NULL && !resolve_command_paths(&path, 1U)) {
        (void)write_text("unexpand: invalid path\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("unexpand", rc);
        return;
    }

    uint64_t column = 0U;
    uint64_t spaces = 0U;
    for (size_t i = 0U; i < length; ++i) {
        uint8_t value = text_buffer[i];
        if (value == ' ') {
            ++spaces;
            ++column;
            if ((column % tab_stop) == 0U) {
                (void)write_character('\t');
                spaces = 0U;
            }
            continue;
        }

        for (uint64_t j = 0U; j < spaces; ++j) (void)write_character(' ');
        spaces = 0U;

        if (value == '\t') {
            (void)write_character('\t');
            column += tab_stop - (column % tab_stop);
        } else {
            (void)write_character((char)value);
            if (value == '\n') {
                column = 0U;
            } else {
                ++column;
            }
        }
    }
    for (uint64_t j = 0U; j < spaces; ++j) (void)write_character(' ');
}

static void command_basename(const char *path) {
    size_t length = text_length(path);
    while (length > 0U && path[length - 1U] == '/') --length;
    if (length == 0U) {
        (void)write_text("/\n");
        return;
    }
    size_t start = 0U;
    for (size_t i = 0U; i < length; ++i) {
        if (path[i] == '/') start = i + 1U;
    }
    write_bytes(path + start, length - start);
    (void)write_text("\n");
}

static void command_dirname(const char *path) {
    size_t length = text_length(path);
    while (length > 1U && path[length - 1U] == '/') --length;
    size_t last = 0U;
    for (size_t i = 0U; i < length; ++i) {
        if (path[i] == '/') last = i;
    }
    if (last == 0U) {
        (void)write_text(path[0] == '/' ? "/\n" : ".\n");
        return;
    }
    write_bytes(path, last);
    (void)write_text("\n");
}

static void command_copy(const char *source, const char *destination) {
    int64_t rc = copy_file(source, destination);
    if (rc != 0) {
        print_filesystem_error("cp", rc);
        return;
    }
    (void)write_text("copied ");
    (void)write_text(source);
    (void)write_text(" -> ");
    (void)write_text(destination);
    (void)write_text("\n");
}

static void command_move(const char *source, const char *destination) {
    int64_t rc = copy_file(source, destination);
    if (rc != 0) {
        print_filesystem_error("mv", rc);
        return;
    }
    rc = fs_unlink(source);
    if (rc != 0) {
        print_filesystem_error("mv", rc);
        return;
    }
    (void)write_text("moved ");
    (void)write_text(source);
    (void)write_text(" -> ");
    (void)write_text(destination);
    (void)write_text("\n");
}

static void command_mkdir_p(const char *path) {
    if (!make_directories_recursive(path)) {
        (void)write_text("mkdir: cannot create path\n");
        return;
    }
    (void)write_text("created directories ");
    (void)write_text(path);
    (void)write_text("\n");
}

static void command_remove_tree(const char *path) {
    int64_t rc = remove_tree(path);
    if (rc != 0) {
        print_filesystem_error("rm", rc);
        return;
    }
    (void)write_text("removed ");
    (void)write_text(path);
    (void)write_text("\n");
}

static void command_history(void) {
    for (size_t i = 0U; i < history_count; ++i) {
        write_unsigned_number((uint64_t)(i + 1U));
        (void)write_text("  ");
        (void)write_text(history_lines[i]);
        (void)write_text("\n");
    }
}

static void command_run(void) {
    static const char *paths[] = {
        "/SCHED-A.ELF",
        "/SCHED-B.ELF",
        "/FAULT.ELF",
        "/SCHED-A.ELF",
        "/SCHED-B.ELF",
        "/SCHED-A.ELF",
        "/SCHED-B.ELF"
    };
    int64_t pids[sizeof(paths) / sizeof(paths[0])];
    size_t count = 0U;
    size_t successful = 0U;
    static char unterminated_path[CLONK_FS_MAX_PATH];
    for (size_t i = 0; i < sizeof(unterminated_path); ++i) {
        unterminated_path[i] = 'A';
    }

    if (syscall2(CLONK_SYS_SPAWN, (uint64_t)(uintptr_t)"/MISSING.ELF",
                 0U) != -3 ||
        syscall2(CLONK_SYS_SPAWN,
                 (uint64_t)(uintptr_t)"/BAD.ELF", 0U) != -1 ||
        syscall2(CLONK_SYS_SPAWN,
                 (uint64_t)(uintptr_t)"/EMPTY.ELF", 0U) != -1 ||
        syscall2(CLONK_SYS_SPAWN,
                 (uint64_t)(uintptr_t)"/TOOBIG.ELF", 0U) != -14 ||
        syscall2(CLONK_SYS_SPAWN, (uint64_t)(uintptr_t)"/", 0U) != -4 ||
        syscall2(CLONK_SYS_SPAWN,
                 (uint64_t)(uintptr_t)"/BAD..ELF", 0U) != -2 ||
        syscall2(CLONK_SYS_SPAWN,
                 (uint64_t)(uintptr_t)unterminated_path, 0U) != -2 ||
        syscall2(CLONK_SYS_SPAWN, 0xFFFFFFFF80000000ULL, 0U) != -2 ||
        syscall2(CLONK_SYS_WAIT, UINT64_MAX, 0U) != -1 ||
        syscall2(CLONK_SYS_GETPID, 1U, 0U) != -1 ||
        syscall2(CLONK_SYS_YIELD, 1U, 0U) != -1) {
        (void)write_text("Process syscall validation failed.\n");
        return;
    }

    for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); ++i) {
        int64_t pid = syscall2(CLONK_SYS_SPAWN,
                               (uint64_t)(uintptr_t)paths[i], 0U);
        if (pid <= 0) {
            (void)write_text("Process creation failed: ");
            (void)write_text(paths[i]);
            (void)write_text("\n");
            continue;
        }
        pids[count++] = pid;
        ++successful;
        if (i == 0U &&
            syscall2(CLONK_SYS_WAIT, (uint64_t)pid,
                     0xFFFFFFFF80000000ULL) != -1) {
            (void)write_text("Invalid wait buffer check failed.\n");
        }
    }

    if (successful != 7U ||
        syscall2(CLONK_SYS_SPAWN, (uint64_t)(uintptr_t)paths[0], 0U) != -11) {
        (void)write_text("Process table exhaustion check failed.\n");
    } else {
        (void)write_text("Process table limit check passed.\n");
    }

    for (size_t i = 0; i < count; ++i) {
        int64_t status = INT64_MIN;
        int64_t waited = syscall2(CLONK_SYS_WAIT, (uint64_t)pids[i],
                                  (uint64_t)(uintptr_t)&status);
        (void)write_text("wait pid=");
        write_signed_number(pids[i]);
        (void)write_text(" result=");
        write_signed_number(waited);
        (void)write_text(" status=");
        write_signed_number(status);
        (void)write_text("\n");
        if (waited != pids[i] ||
            (i == 2U ? status != -134 : status != 0)) {
            (void)write_text("Process exit check failed for pid ");
            char digits[20];
            size_t digit_count = 0U;
            uint64_t value = (uint64_t)pids[i];
            do {
                digits[digit_count++] = (char)('0' + value % 10U);
                value /= 10U;
            } while (value != 0U);
            while (digit_count != 0U) {
                char character = digits[--digit_count];
                (void)write_bytes(&character, 1U);
            }
            (void)write_text(".\n");
        }
    }
    (void)write_text("Process tests complete.\n");
}

static void civil_from_days(int64_t days, int64_t *year, uint32_t *month,
                            uint32_t *day) {
    int64_t shifted = days + 719468;
    int64_t era = (shifted >= 0 ? shifted : shifted - 146096) / 146097;
    uint64_t day_of_era = (uint64_t)(shifted - era * 146097);
    uint64_t year_of_era = (day_of_era - day_of_era / 1460U +
                            day_of_era / 36524U - day_of_era / 146096U) / 365U;
    int64_t calculated_year = (int64_t)year_of_era + era * 400;
    uint64_t day_of_year = day_of_era -
                           (365U * year_of_era + year_of_era / 4U -
                            year_of_era / 100U);
    uint64_t month_prime = (5U * day_of_year + 2U) / 153U;
    uint64_t calculated_day = day_of_year - (153U * month_prime + 2U) / 5U + 1U;
    uint64_t calculated_month = month_prime < 10U ? month_prime + 3U
                                                  : month_prime - 9U;
    *year = calculated_year + (calculated_month <= 2U ? 1 : 0);
    *month = (uint32_t)calculated_month;
    *day = (uint32_t)calculated_day;
}

static void command_date(void) {
    clonk_time_info info;
    if (sys_gettime(&info) != 0) {
        (void)write_text("date: time syscall failed\n");
        return;
    }
    if (info.unix_seconds < 0) {
        (void)write_text("date: boot timestamp unavailable (");
        write_signed_number(info.unix_seconds);
        (void)write_text(")\n");
        return;
    }

    int64_t days = info.unix_seconds / 86400;
    int64_t seconds = info.unix_seconds % 86400;
    int64_t year;
    uint32_t month;
    uint32_t day;
    civil_from_days(days, &year, &month, &day);

    write_zero_padded_number((uint64_t)year, 4U);
    (void)write_character('-');
    write_zero_padded_number(month, 2U);
    (void)write_character('-');
    write_zero_padded_number(day, 2U);
    (void)write_character(' ');
    write_zero_padded_number((uint64_t)(seconds / 3600), 2U);
    (void)write_character(':');
    write_zero_padded_number((uint64_t)((seconds % 3600) / 60), 2U);
    (void)write_character(':');
    write_zero_padded_number((uint64_t)(seconds % 60), 2U);
    (void)write_text(" UTC\n");
}

static void command_uptime(void) {
    clonk_time_info info;
    if (sys_gettime(&info) != 0) {
        (void)write_text("uptime: time syscall failed\n");
        return;
    }
    uint64_t rate = info.tick_rate_hz != 0U ? info.tick_rate_hz : 100U;
    uint64_t seconds = info.uptime_ticks / rate;
    uint64_t days = seconds / 86400U;
    uint64_t hours = (seconds % 86400U) / 3600U;
    uint64_t minutes = (seconds % 3600U) / 60U;
    uint64_t remaining = seconds % 60U;

    (void)write_text("up ");
    write_unsigned_number(days);
    (void)write_text(days == 1U ? " day, " : " days, ");
    write_zero_padded_number(hours, 2U);
    (void)write_character(':');
    write_zero_padded_number(minutes, 2U);
    (void)write_character(':');
    write_zero_padded_number(remaining, 2U);
    (void)write_text("\n");
}

static void command_pid(void) {
    (void)write_text("Current PID: ");
    write_signed_number(sys_getpid());
    (void)write_text("\n");
}

static void command_sleep(char **tokens, size_t count) {
    if (count != 1U) {
        (void)write_text("Usage: sleep SECONDS\n");
        return;
    }
    uint64_t seconds = 0U;
    if (!parse_unsigned_number(tokens[0], &seconds)) {
        (void)write_text("sleep: invalid duration\n");
        return;
    }

    clonk_time_info info;
    if (sys_gettime(&info) != 0) {
        (void)write_text("sleep: time syscall failed\n");
        return;
    }
    uint64_t rate = info.tick_rate_hz != 0U ? info.tick_rate_hz : 100U;
    if (seconds > (UINT64_MAX - info.uptime_ticks) / rate) {
        (void)write_text("sleep: duration too long\n");
        return;
    }
    uint64_t target = info.uptime_ticks + seconds * rate;
    while (sys_gettime(&info) == 0 && info.uptime_ticks < target) {
        (void)syscall0(CLONK_SYS_YIELD);
    }
    if (info.uptime_ticks < target) {
        (void)write_text("sleep: time syscall failed\n");
    }
}

static bool write_file_all(uint64_t descriptor, const uint8_t *data,
                           size_t length) {
    size_t written = 0U;
    while (written < length) {
        size_t amount = length - written;
        if (amount > CLONK_FS_MAX_TRANSFER) amount = CLONK_FS_MAX_TRANSFER;
        int64_t rc = fs_write(descriptor, data + written, amount);
        if (rc <= 0 || (uint64_t)rc > amount) return false;
        written += (size_t)rc;
    }
    return true;
}

static void command_tee(char **tokens, size_t count) {
    bool append = false;
    size_t index = 0U;
    if (count != 0U && tokens[0][0] == '-') {
        if (tokens[0][1] != 'a' || tokens[0][2] != '\0') {
            (void)write_text("Usage: tee [-a] FILE...\n");
            return;
        }
        append = true;
        index = 1U;
    }
    size_t files = count - index;
    if (files > MAX_COMMAND_PATHS) {
        (void)write_text("tee: too many files\n");
        return;
    }
    if (files != 0U && !resolve_command_paths(tokens + index, files)) {
        (void)write_text("tee: invalid path\n");
        return;
    }

    uint64_t descriptors[MAX_COMMAND_PATHS];
    uint32_t flags = CLONK_FS_OPEN_WRITE | CLONK_FS_OPEN_CREATE |
                     (append ? CLONK_FS_OPEN_APPEND : CLONK_FS_OPEN_TRUNCATE);
    for (size_t i = 0U; i < files; ++i) {
        descriptors[i] = 0U;
        int64_t descriptor = fs_open(tokens[index + i], flags);
        if (descriptor <= 0) {
            for (size_t j = 0U; j < i; ++j) {
                (void)fs_close(descriptors[j]);
            }
            print_filesystem_error("tee", descriptor);
            return;
        }
        descriptors[i] = (uint64_t)descriptor;
    }

    size_t length = 0U;
    int64_t rc = load_stream(NULL, text_buffer, sizeof(text_buffer), &length);
    if (rc != 0) {
        for (size_t i = 0U; i < files; ++i) (void)fs_close(descriptors[i]);
        print_filesystem_error("tee", rc);
        return;
    }

    write_slice(text_buffer, length);
    for (size_t i = 0U; i < files; ++i) {
        if (!write_file_all(descriptors[i], text_buffer, length)) {
            print_filesystem_error("tee", CLONK_FS_ERR_IO);
        }
        (void)fs_close(descriptors[i]);
    }
}

static void command_hexdump(char **tokens, size_t count) {
    if (count > 1U) {
        (void)write_text("Usage: hexdump [FILE]\n");
        return;
    }
    char *path = count == 1U ? tokens[0] : NULL;
    if (path != NULL && !resolve_command_paths(&path, 1U)) {
        (void)write_text("hexdump: invalid path\n");
        return;
    }

    size_t length = 0U;
    int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("hexdump", rc);
        return;
    }

    for (size_t offset = 0U; offset < length; offset += 16U) {
        write_hex_number((uint64_t)offset, 8U);
        (void)write_text("  ");
        for (size_t i = 0U; i < 16U; ++i) {
            if (i == 8U) (void)write_character(' ');
            if (offset + i < length) {
                write_hex_number(text_buffer[offset + i], 2U);
            } else {
                (void)write_text("  ");
            }
            (void)write_character(' ');
        }
        (void)write_character('|');
        for (size_t i = 0U; i < 16U && offset + i < length; ++i) {
            uint8_t value = text_buffer[offset + i];
            (void)write_character(value >= 0x20U && value <= 0x7EU
                                      ? (char)value : '.');
        }
        (void)write_text("|\n");
    }
    write_hex_number((uint64_t)length, 8U);
    (void)write_text("\n");
}

static void write_od_character(uint8_t value) {
    if (value == '\n') {
        (void)write_text(" \\n");
    } else if (value == '\t') {
        (void)write_text(" \\t");
    } else if (value == '\r') {
        (void)write_text(" \\r");
    } else if (value == '\0') {
        (void)write_text(" \\0");
    } else if (value >= 0x20U && value <= 0x7EU) {
        (void)write_character(' ');
        (void)write_character(' ');
        (void)write_character((char)value);
    } else {
        (void)write_character(' ');
        write_octal_number(value, 3U);
    }
}

static void command_od(char **tokens, size_t count) {
    bool characters = false;
    size_t index = 0U;
    while (index < count && tokens[index][0] == '-' && tokens[index][1] != '\0') {
        for (size_t i = 1U; tokens[index][i] != '\0'; ++i) {
            if (tokens[index][i] == 'c') characters = true;
            else {
                (void)write_text("Usage: od [-c] [FILE]\n");
                return;
            }
        }
        ++index;
    }
    if (index + 1U < count) {
        (void)write_text("Usage: od [-c] [FILE]\n");
        return;
    }
    char *path = index < count ? tokens[index] : NULL;
    if (path != NULL && !resolve_command_paths(&path, 1U)) {
        (void)write_text("od: invalid path\n");
        return;
    }
    size_t length = 0U;
    int64_t rc = load_stream(path, text_buffer, sizeof(text_buffer), &length);
    if (rc != 0) {
        print_filesystem_error("od", rc);
        return;
    }
    for (size_t offset = 0U; offset < length; offset += 16U) {
        write_octal_number((uint64_t)offset, 7U);
        for (size_t i = 0U; i < 16U && offset + i < length; ++i) {
            uint8_t value = text_buffer[offset + i];
            if (characters) {
                write_od_character(value);
            } else {
                (void)write_character(' ');
                write_octal_number(value, 3U);
            }
        }
        (void)write_text("\n");
    }
    write_octal_number((uint64_t)length, 7U);
    (void)write_text("\n");
}

static void command_realpath(char **tokens, size_t count) {
    if (count == 0U) {
        (void)write_text("Usage: realpath PATH...\n");
        return;
    }
    for (size_t i = 0U; i < count; ++i) {
        char resolved[CLONK_FS_MAX_PATH];
        if (!resolve_shell_path(tokens[i], resolved, sizeof(resolved))) {
            (void)write_text("realpath: invalid path: ");
            (void)write_text(tokens[i]);
            (void)write_text("\n");
            continue;
        }
        int64_t descriptor = fs_open(resolved, CLONK_FS_OPEN_READ);
        if (descriptor <= 0) {
            print_filesystem_error("realpath", descriptor);
            continue;
        }
        (void)fs_close((uint64_t)descriptor);
        (void)write_text(resolved);
        (void)write_text("\n");
    }
}

static void command_unlink(char **tokens, size_t count) {
    if (count != 1U) {
        (void)write_text("Usage: unlink FILE\n");
        return;
    }
    char *path = tokens[0];
    if (!resolve_command_paths(&path, 1U)) {
        (void)write_text("unlink: invalid path\n");
        return;
    }
    int64_t rc = fs_unlink(path);
    if (rc != 0) print_filesystem_error("unlink", rc);
}

static const char *process_state_text(uint32_t state) {
    switch (state) {
        case CLONK_PROC_STATE_READY: return "ready";
        case CLONK_PROC_STATE_RUNNING: return "running";
        case CLONK_PROC_STATE_BLOCKED: return "blocked";
        case CLONK_PROC_STATE_ZOMBIE: return "zombie";
        default: return "unknown";
    }
}

static void command_ps(void) {
    clonk_process_info entries[CLONK_PROCESS_INFO_LIMIT];
    int64_t count = sys_getprocs(entries, CLONK_PROCESS_INFO_LIMIT);
    if (count < 0) {
        (void)write_text("ps: could not read the process table\n");
        return;
    }
    (void)write_text("PID  PPID STATE   TTY STATUS\n");
    for (int64_t i = 0; i < count; ++i) {
        write_padded_number(entries[i].pid, 4U);
        (void)write_text(" ");
        write_padded_number(entries[i].parent_pid, 4U);
        (void)write_text(" ");
        (void)write_text(process_state_text(entries[i].state));
        (void)write_text(" ");
        write_unsigned_number(entries[i].tty);
        (void)write_text(" ");
        if (entries[i].state == CLONK_PROC_STATE_ZOMBIE) {
            write_signed_number(entries[i].exit_status);
        } else {
            (void)write_text("-");
        }
        (void)write_text("\n");
    }
}

static void command_kill(char **tokens, size_t count) {
    if (count == 0U || count > 2U) {
        (void)write_text("Usage: kill PID [SIGNAL]\n");
        return;
    }
    uint64_t pid = 0U;
    uint64_t signal = CLONK_SIG_TERM;
    if (!parse_unsigned_number(tokens[0], &pid) || pid == 0U) {
        (void)write_text("kill: invalid pid\n");
        return;
    }
    if (count == 2U && (!parse_unsigned_number(tokens[1], &signal) ||
                        signal == 0U || signal > 31U)) {
        (void)write_text("kill: invalid signal\n");
        return;
    }
    int64_t rc = sys_kill(pid, signal);
    if (rc != 0) {
        (void)write_text("kill: ");
        if (rc == CLONK_PROCESS_ERR_NOT_FOUND) {
            (void)write_text("no such process\n");
        } else {
            (void)write_text("invalid process or unsupported operation\n");
        }
    }
}

static void command_wait(char **tokens, size_t count) {
    if (count != 1U) {
        (void)write_text("Usage: wait PID\n");
        return;
    }
    uint64_t pid = 0U;
    if (!parse_unsigned_number(tokens[0], &pid)) {
        (void)write_text("wait: invalid PID\n");
        return;
    }
    int64_t status = 0;
    int64_t waited = syscall2(CLONK_SYS_WAIT, pid, (uint64_t)(uintptr_t)&status);
    if (waited != (int64_t)pid) {
        (void)write_text("wait: no such process\n");
        return;
    }
    (void)write_text("Process ");
    write_signed_number((int64_t)pid);
    (void)write_text(" exited with status ");
    write_signed_number(status);
    (void)write_text(".\n");
}

static bool test_strings_equal(const char *left, const char *right) {
    return strings_equal(left, text_length(left), right);
}

/* Returns 0 for a regular file, 1 for a directory, or a negative error. */
static int test_path_kind(const char *path) {
    char resolved[CLONK_FS_MAX_PATH];
    if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
        return CLONK_FS_ERR_PATH;
    }
    int64_t descriptor = fs_open(resolved, CLONK_FS_OPEN_READ);
    if (descriptor <= 0) return (int)descriptor;
    clonk_fs_dirent entry;
    int64_t rc = fs_readdir((uint64_t)descriptor, &entry);
    (void)fs_close((uint64_t)descriptor);
    if (rc < 0) {
        return (rc == CLONK_FS_ERR_NOT_DIRECTORY) ? 0 : (int)rc;
    }
    return 1;
}

static bool evaluate_test_expression(const char *const *args, size_t count) {
    if (count == 0U) return false;
    if (test_strings_equal(args[0], "!")) {
        return !evaluate_test_expression(args + 1, count - 1U);
    }
    if (count == 1U) {
        return args[0][0] != '\0';
    }
    if (count == 2U) {
        const char *op = args[0];
        if (test_strings_equal(op, "-e")) return test_path_kind(args[1]) >= 0;
        if (test_strings_equal(op, "-f")) return test_path_kind(args[1]) == 0;
        if (test_strings_equal(op, "-d")) return test_path_kind(args[1]) == 1;
        if (test_strings_equal(op, "-z")) return args[1][0] == '\0';
        if (test_strings_equal(op, "-n")) return args[1][0] != '\0';
        return false;
    }
    if (count == 3U) {
        const char *left = args[0];
        const char *op = args[1];
        const char *right = args[2];
        if (test_strings_equal(op, "=") || test_strings_equal(op, "==")) {
            return test_strings_equal(left, right);
        }
        if (test_strings_equal(op, "!=")) {
            return !test_strings_equal(left, right);
        }
        int64_t left_value;
        int64_t right_value;
        if (!parse_signed_number(left, &left_value) ||
            !parse_signed_number(right, &right_value)) {
            return false;
        }
        if (test_strings_equal(op, "-eq")) return left_value == right_value;
        if (test_strings_equal(op, "-ne")) return left_value != right_value;
        if (test_strings_equal(op, "-lt")) return left_value < right_value;
        if (test_strings_equal(op, "-le")) return left_value <= right_value;
        if (test_strings_equal(op, "-gt")) return left_value > right_value;
        if (test_strings_equal(op, "-ge")) return left_value >= right_value;
        return false;
    }
    return false;
}

static void command_test(bool bracket, const char *const *args, size_t count) {
    if (bracket) {
        if (count == 0U || !test_strings_equal(args[count - 1U], "]")) {
            (void)write_text("[: missing closing ]\n");
            command_status = 1;
            return;
        }
        --count;
    }
    command_status = evaluate_test_expression(args, count) ? 0 : 1;
}

static void run_stage(char *line) {
    command_status = 0;
    const char *input_path = NULL;
    const char *output_path = NULL;
    bool append = false;
    if (!parse_stage_redirections(line, &input_path, &output_path, &append)) {
        command_status = 1;
        (void)write_text("redirection: invalid syntax\n");
        return;
    }
    if (input_path != NULL && !apply_input_redirection(input_path)) return;
    if (output_path != NULL && !apply_output_redirection(output_path, append)) {
        return;
    }

    while (*line == ' ' || *line == '\t') {
        ++line;
    }
    if (*line == '\0') {
        return;
    }

    char *command = line;
    size_t command_length = 0;
    while (line[command_length] != '\0' &&
           line[command_length] != ' ' && line[command_length] != '\t') {
        ++command_length;
    }
    char *arguments = line + command_length;
    while (*arguments == ' ' || *arguments == '\t') {
        ++arguments;
    }

    if (strings_equal(command, command_length, "help")) {
        print_help();
    } else if (strings_equal(command, command_length, "panic")) {
        /* Trigger a kernel panic for testing purposes via syscall. */
        (void)syscall2(CLONK_SYS_PANIC, (uint64_t)(uintptr_t)"Testing kernel panic from shell", 0U);
    } else if (strings_equal(command, command_length, "echo")) {
        bool no_newline = arguments[0] == '-' && arguments[1] == 'n' &&
                          (arguments[2] == '\0' || arguments[2] == ' ' ||
                           arguments[2] == '\t');
        if (no_newline) {
            arguments += 2U;
            while (*arguments == ' ' || *arguments == '\t') ++arguments;
        }
        /* Variable substitution: replace $NAME with the variable value. */
        char substituted[CLONK_FS_MAX_PATH];
        (void)shvar_substitute(arguments, substituted, sizeof(substituted));
        (void)write_text(substituted);
        if (!no_newline) (void)write_text("\n");
    } else if (strings_equal(command, command_length, "ls")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        /* Variable substitution: replace $NAME with the variable value. */
        char substituted[CLONK_FS_MAX_PATH];
        (void)shvar_substitute(path, substituted, sizeof(substituted));
        /* Use the substituted path for resolution. */
        char resolved[CLONK_FS_MAX_PATH];
        if (substituted[0] != '\0' && *cursor != '\0') {
            (void)write_text("Usage: ls [PATH]\n");
        } else if (substituted[0] == '\0') {
            char cwd[CLONK_FS_MAX_PATH];
            if (sys_getcwd(cwd, sizeof(cwd)) == 0)
                path = cwd;
            else
                path = "/";
            command_ls(path == NULL ? "/" : path);
        } else if (!resolve_shell_path(substituted, resolved, sizeof(resolved))) {
            (void)write_text("ls: invalid path\n");
        } else {
            command_ls(resolved);
        }
    } else if (strings_equal(command, command_length, "pwd") &&
               *arguments == '\0') {
        command_pwd();
    } else if (strings_equal(command, command_length, "cd")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        if (*cursor != '\0') {
            (void)write_text("Usage: cd [PATH]\n");
        } else {
            char expanded[MAX_VAR_VALUE];
            (void)shvar_substitute(path, expanded, sizeof(expanded));
            command_cd(expanded[0] == '\0' ? "/" : expanded);
        }
    } else if (strings_equal(command, command_length, "set") ||
               strings_equal(command, command_length, "export")) {
        size_t argc = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &argc)) {
            (void)write_text("set: too many arguments\n");
            command_status = 1;
        } else if (argc == 0U) {
            for (size_t i = 0U; i < shell_var_count; ++i) {
                (void)write_text(shell_var_names[i]);
                (void)write_text("=");
                (void)write_text(shell_var_values[i]);
                (void)write_text("\n");
            }
        } else if (argc == 1U) {
            const char *value = NULL;
            for (size_t i = 0U; i < shell_var_count; ++i) {
                if (shell_strings_equal(shell_var_names[i],
                                        command_tokens[0])) {
                    value = shell_var_values[i];
                    break;
                }
            }
            if (value == NULL) {
                (void)write_text("set: not set: ");
                (void)write_text(command_tokens[0]);
                (void)write_text("\n");
                command_status = 1;
            } else {
                (void)write_text(command_tokens[0]);
                (void)write_text("=");
                (void)write_text(value);
                (void)write_text("\n");
            }
        } else {
            char joined[MAX_VAR_VALUE];
            size_t used = 0U;
            bool overflow = false;
            for (size_t i = 1U; i < argc; ++i) {
                if (i != 1U) {
                    if (used + 1U >= sizeof(joined)) {
                        overflow = true;
                        break;
                    }
                    joined[used++] = ' ';
                }
                size_t len = text_length(command_tokens[i]);
                if (used + len + 1U > sizeof(joined)) {
                    overflow = true;
                    break;
                }
                for (size_t k = 0U; k < len; ++k) {
                    joined[used++] = command_tokens[i][k];
                }
            }
            if (overflow) {
                (void)write_text("set: value is too long\n");
                command_status = 1;
            } else {
                joined[used] = '\0';
                char expanded[MAX_VAR_VALUE];
                (void)shvar_substitute(joined, expanded, sizeof(expanded));
                if (!shell_var_set(command_tokens[0], expanded)) {
                    (void)write_text(
                        "set: invalid name or too many variables\n");
                    command_status = 1;
                }
            }
        }
    } else if (strings_equal(command, command_length, "unset")) {
        size_t argc = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &argc) ||
            argc != 1U) {
            (void)write_text("Usage: unset NAME\n");
            command_status = 1;
        } else {
            (void)shell_var_unset(command_tokens[0]);
        }
    } else if (strings_equal(command, command_length, "pwd") &&
               *arguments == '\0') {
        command_pwd();
    } else if (strings_equal(command, command_length, "cd")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        if (*cursor != '\0') {
            (void)write_text("Usage: cd [PATH]\n");
        } else {
            command_cd(path == NULL ? "/" : path);
        }
    } else if (strings_equal(command, command_length, "printf")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count) ||
            count == 0U) {
            (void)write_text("Usage: printf FORMAT [ARGUMENT...]\n");
        } else {
            command_printf(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "uname")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count) ||
            count > 1U) {
            (void)write_text("Usage: uname [-s|-n|-r|-m|-a]\n");
        } else {
            command_uname(count == 0U ? NULL : command_tokens[0]);
        }
    } else if (strings_equal(command, command_length, "seq")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Usage: seq [START [INCREMENT]] END\n");
        } else {
            command_seq(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "factor") ||
               strings_equal(command, command_length, "expr")) {
        size_t count = 0U;
        bool factor = strings_equal(command, command_length, "factor");
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text(factor ? "Usage: factor NUMBER...\n"
                                    : "Usage: expr LENGTH STRING | expr A OP B\n");
        } else if (factor) {
            command_factor(command_tokens, count);
        } else {
            command_expr(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "history") &&
               *arguments == '\0') {
        command_history();
    } else if (strings_equal(command, command_length, "ps") &&
               *arguments == '\0') {
        command_ps();
    } else if (strings_equal(command, command_length, "pid") &&
               *arguments == '\0') {
        command_pid();
    } else if (strings_equal(command, command_length, "date") &&
               *arguments == '\0') {
        command_date();
    } else if (strings_equal(command, command_length, "uptime") &&
               *arguments == '\0') {
        command_uptime();
    } else if (strings_equal(command, command_length, "sleep")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: sleep SECONDS\n");
        } else {
            command_sleep(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "tee")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: tee [-a] FILE...\n");
        } else {
            command_tee(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "hexdump")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: hexdump [FILE]\n");
        } else {
            command_hexdump(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "od")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: od [-c] [FILE]\n");
        } else {
            command_od(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "comm")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: comm FILE1 FILE2\n");
        } else {
            command_comm(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "join")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: join FILE1 FILE2\n");
        } else {
            command_join(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "fold")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: fold [-w WIDTH] [FILE]\n");
        } else {
            command_fold(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "expand")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: expand [-t TABSTOP] [FILE]\n");
        } else {
            command_expand(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "tac")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: tac [FILE]\n");
        } else {
            command_tac(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "paste")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: paste FILE1 FILE2\n");
        } else {
            command_paste(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "unexpand")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: unexpand [-t TABSTOP] [FILE]\n");
        } else {
            command_unexpand(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "kill")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count) ||
            count == 0U || count > 2U) {
            (void)write_text("Usage: kill PID [SIGNAL]\n");
        } else {
            command_kill(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "wait")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count) || count != 1U) {
            (void)write_text("Usage: wait PID\n");
        } else {
            command_wait(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "basename") ||
               strings_equal(command, command_length, "dirname")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count) ||
            count != 1U) {
            (void)write_text("Usage: ");
            (void)write_text(strings_equal(command, command_length, "basename")
                                 ? "basename PATH\n" : "dirname PATH\n");
        } else if (strings_equal(command, command_length, "basename")) {
            command_basename(command_tokens[0]);
        } else {
            command_dirname(command_tokens[0]);
        }
    } else if (strings_equal(command, command_length, "realpath")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: realpath PATH...\n");
        } else {
            command_realpath(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "cat")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("cat: too many files\n");
        } else {
            command_cat_files(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "wc")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Usage: wc [-lwc] FILE...\n");
        } else {
            command_wc(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "head") ||
               strings_equal(command, command_length, "tail")) {
        size_t count = 0U;
        bool tail = strings_equal(command, command_length, "tail");
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text(tail ? "Usage: tail [-n COUNT] FILE\n"
                                  : "Usage: head [-n COUNT] FILE\n");
        } else {
            command_head_tail(command_tokens, count, tail);
        }
    } else if (strings_equal(command, command_length, "grep")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Usage: grep [-i] PATTERN FILE...\n");
        } else {
            command_grep(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "sort") ||
               strings_equal(command, command_length, "uniq") ||
               strings_equal(command, command_length, "rev") ||
               strings_equal(command, command_length, "nl") ||
               strings_equal(command, command_length, "strings")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Too many arguments.\n");
        } else if (strings_equal(command, command_length, "sort")) {
            command_sort(command_tokens, count);
        } else if (strings_equal(command, command_length, "uniq")) {
            command_uniq(command_tokens, count);
        } else if (strings_equal(command, command_length, "rev")) {
            command_rev(command_tokens, count);
        } else if (strings_equal(command, command_length, "nl")) {
            command_nl(command_tokens, count);
        } else {
            command_strings(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "tr")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Usage: tr SET1 SET2 FILE\n");
        } else {
            command_tr(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "cut")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Usage: cut -d DELIM -f FIELD FILE\n");
        } else {
            command_cut(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "diff")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count)) {
            (void)write_text("Usage: diff FILE1 FILE2\n");
        } else {
            command_diff(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "cp") ||
               strings_equal(command, command_length, "mv")) {
        size_t count = 0U;
        const char *name = strings_equal(command, command_length, "cp") ? "cp" : "mv";
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS, &count) ||
            count != 2U) {
            (void)write_text("Usage: ");
            (void)write_text(name);
            (void)write_text(" SOURCE DEST\n");
        } else if (!resolve_command_paths(command_tokens, 2U)) {
            print_filesystem_error(name, CLONK_FS_ERR_PATH);
        } else if (strings_equal(name, 2U, "cp")) {
            command_copy(command_tokens[0], command_tokens[1]);
        } else {
            command_move(command_tokens[0], command_tokens[1]);
        }
    } else if (strings_equal(command, command_length, "mkdir")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        char resolved[CLONK_FS_MAX_PATH];
        if (path == NULL) {
            (void)write_text("Usage: mkdir [-p] PATH\n");
        } else if (strings_equal(path, 2U, "-p")) {
            char *target = next_token(&cursor);
            if (target == NULL || *cursor != '\0') {
                (void)write_text("Usage: mkdir -p PATH\n");
            } else if (!resolve_shell_path(target, resolved, sizeof(resolved))) {
                (void)write_text("mkdir: invalid path\n");
            } else {
                command_mkdir_p(resolved);
            }
        } else if (*cursor != '\0') {
            (void)write_text("Usage: mkdir [-p] PATH\n");
        } else if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
            (void)write_text("mkdir: invalid path\n");
        } else {
            command_mkdir(resolved);
        }
    } else if (strings_equal(command, command_length, "rm")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        char resolved[CLONK_FS_MAX_PATH];
        bool recursive = path != NULL &&
                         (strings_equal(path, 2U, "-r") ||
                          strings_equal(path, 3U, "-rf") ||
                          strings_equal(path, 3U, "-fr"));
        if (path == NULL) {
            (void)write_text("Usage: rm [-r] PATH\n");
        } else if (recursive) {
            char *target = next_token(&cursor);
            if (target == NULL || *cursor != '\0') {
                (void)write_text("Usage: rm -r PATH\n");
            } else if (!resolve_shell_path(target, resolved, sizeof(resolved))) {
                (void)write_text("rm: invalid path\n");
            } else {
                command_remove_tree(resolved);
            }
        } else if (*cursor != '\0') {
            (void)write_text("Usage: rm [-r] PATH\n");
        } else if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
            (void)write_text("rm: invalid path\n");
        } else {
            command_rm(resolved);
        }
    } else if (strings_equal(command, command_length, "unlink")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("Usage: unlink FILE\n");
        } else {
            command_unlink(command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "touch") ||
               strings_equal(command, command_length, "rmdir")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        char resolved[CLONK_FS_MAX_PATH];
        if (path == NULL || *cursor != '\0') {
            (void)write_text("Usage: command PATH\n");
        } else if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
            (void)write_text("invalid path\n");
        } else if (strings_equal(command, command_length, "touch")) {
            command_touch(resolved);
        } else {
            command_rmdir(resolved);
        }
    } else if (strings_equal(command, command_length, "write")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        char resolved[CLONK_FS_MAX_PATH];
        if (path == NULL || *cursor == '\0') {
            (void)write_text("Usage: write PATH TEXT\n");
        } else if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
            (void)write_text("write: invalid path\n");
        } else {
            command_write(resolved, cursor);
        }
    } else if (strings_equal(command, command_length, "exec")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        char resolved[CLONK_FS_MAX_PATH];
        if (path == NULL) {
            command_status = 1;
            (void)write_text("Usage: exec PATH [ARG...]\n");
        } else if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
            command_status = 1;
            (void)write_text("exec: invalid path\n");
        } else {
            uint64_t argv[CLONK_SPAWN_MAX_ARGC + 1U];
            uint64_t argc = 0U;
            bool too_many = false;
            char *arg;
            argv[argc++] = (uint64_t)(uintptr_t)resolved;
            while ((arg = next_token(&cursor)) != NULL) {
                if (argc == CLONK_SPAWN_MAX_ARGC) {
                    too_many = true;
                    break;
                }
                argv[argc++] = (uint64_t)(uintptr_t)arg;
            }
            if (too_many) {
                command_status = 1;
                (void)write_text("exec: too many arguments\n");
            } else {
                command_exec(resolved, argv, argc);
            }
        }
    } else if (strings_equal(command, command_length, "spawn")) {
        char *cursor = arguments;
        char *path = next_token(&cursor);
        char resolved[CLONK_FS_MAX_PATH];
        if (path == NULL) {
            (void)write_text("Usage: spawn PATH [ARG...]\n");
        } else if (!resolve_shell_path(path, resolved, sizeof(resolved))) {
            (void)write_text("spawn: invalid path\n");
        } else {
            uint64_t argv[CLONK_SPAWN_MAX_ARGC + 1U];
            uint64_t argc = 0U;
            bool too_many = false;
            char *arg;
            argv[argc++] = (uint64_t)(uintptr_t)resolved;
            while ((arg = next_token(&cursor)) != NULL) {
                if (argc == CLONK_SPAWN_MAX_ARGC) {
                    too_many = true;
                    break;
                }
                argv[argc++] = (uint64_t)(uintptr_t)arg;
            }
            if (too_many) {
                (void)write_text("spawn: too many arguments\n");
            } else {
                command_spawn(resolved, argv, argc);
            }
        }
    } else if (strings_equal(command, command_length, "run") &&
               *arguments == '\0') {
        command_run();
    } else if (strings_equal(command, command_length, "clear") &&
               *arguments == '\0') {
        (void)syscall0(CLONK_SYS_CLEAR);
    } else if (strings_equal(command, command_length, "version") &&
               *arguments == '\0') {
        (void)write_text("Clonk v0.1.1 (x86_64 Long Mode Bare-Metal)\n");
    } else if (strings_equal(command, command_length, "exit") &&
               *arguments == '\0') {
        (void)syscall0(CLONK_SYS_EXIT);
    } else if (strings_equal(command, command_length, "true") &&
               *arguments == '\0') {
        command_status = 0;
    } else if (strings_equal(command, command_length, "false") &&
               *arguments == '\0') {
        command_status = 1;
    } else if (strings_equal(command, command_length, "test") ||
               strings_equal(command, command_length, "[")) {
        size_t count = 0U;
        if (!collect_tokens(arguments, command_tokens, MAX_COMMAND_TOKENS,
                            &count)) {
            (void)write_text("test: too many arguments\n");
            command_status = 1;
        } else {
            command_test(strings_equal(command, command_length, "["),
                         (const char *const *)command_tokens, count);
        }
    } else if (strings_equal(command, command_length, "clear") ||
               strings_equal(command, command_length, "version") ||
               strings_equal(command, command_length, "run") ||
               strings_equal(command, command_length, "exit") ||
               strings_equal(command, command_length, "pwd") ||
               strings_equal(command, command_length, "ps") ||
               strings_equal(command, command_length, "date") ||
               strings_equal(command, command_length, "uptime") ||
               strings_equal(command, command_length, "true") ||
               strings_equal(command, command_length, "false")) {
        command_status = 1;
        (void)write_text("Usage: command takes no arguments.\n");
    } else {
        command_status = 1;
        (void)write_text("Command not found: ");
        (void)write_text(line);
        (void)write_text("\n");
    }
}

static bool split_pipeline(char *line, char **stages, size_t capacity,
                           size_t *count) {
    size_t total = 0U;
    char *cursor = line;
    for (;;) {
        if (total == capacity) return false;
        stages[total++] = cursor;
        while (*cursor != '\0' && *cursor != '|') ++cursor;
        if (*cursor == '|') {
            *cursor++ = '\0';
            continue;
        }
        break;
    }
    *count = total;
    return true;
}

static void execute_pipeline(char *line) {
    char *stages[MAX_PIPELINE_STAGES];
    size_t count = 0U;
    uint64_t saved_input = 0U;
    uint64_t saved_output = 0U;
    uint64_t pending_input = 0U;
    bool saved = false;

    if (!split_pipeline(line, stages, MAX_PIPELINE_STAGES, &count)) {
        command_status = 1;
        (void)write_text("Too many pipeline stages.\n");
        return;
    }
    for (size_t i = 0U; i < count; ++i) {
        char *stage = stages[i];
        while (*stage == ' ' || *stage == '\t') ++stage;
        if (*stage == '\0') {
            command_status = 1;
            (void)write_text("Empty pipeline stage.\n");
            return;
        }
    }

    if (!save_standard_descriptors(&saved_input, &saved_output)) {
        command_status = 1;
        (void)write_text("Could not save standard descriptors.\n");
        return;
    }
    saved = true;

    for (size_t i = 0U; i < count; ++i) {
        (void)fd_dup2(saved_input, CLONK_FD_STDIN);
        (void)fd_dup2(saved_output, CLONK_FD_STDOUT);

        if (pending_input != 0U) {
            if (fd_dup2(pending_input, CLONK_FD_STDIN) !=
                (int64_t)CLONK_FD_STDIN) {
                command_status = 1;
                (void)write_text("pipeline: could not attach input\n");
                goto cleanup;
            }
            (void)fs_close(pending_input);
            pending_input = 0U;
        }

        if (i + 1U < count) {
            uint64_t pipe_fds[2] = {0U, 0U};
            if (fd_pipe(pipe_fds) != 0) {
                command_status = 1;
                (void)write_text("pipeline: could not create pipe\n");
                goto cleanup;
            }
            if (fd_dup2(pipe_fds[1], CLONK_FD_STDOUT) !=
                (int64_t)CLONK_FD_STDOUT) {
                (void)fs_close(pipe_fds[0]);
                (void)fs_close(pipe_fds[1]);
                command_status = 1;
                (void)write_text("pipeline: could not attach output\n");
                goto cleanup;
            }
            (void)fs_close(pipe_fds[1]);
            pending_input = pipe_fds[0];
        }

        run_stage(stages[i]);
    }

cleanup:
    if (pending_input != 0U) (void)fs_close(pending_input);
    if (saved) restore_standard_descriptors(saved_input, saved_output);
}

static void execute_line(char *line);

static size_t split_control_statements(char *text, char **statements,
                                       size_t capacity) {
    for (char *cursor = text; *cursor != '\0'; ++cursor) {
        if (*cursor == '\n') *cursor = ';';
    }
    size_t count = 0U;
    char *cursor = text;
    for (;;) {
        while (*cursor == ';' || *cursor == ' ' || *cursor == '\t') ++cursor;
        if (*cursor == '\0') break;
        if (count == capacity) return capacity + 1U;
        statements[count++] = cursor;
        while (*cursor != '\0' && *cursor != ';') ++cursor;
        if (*cursor == ';') {
            *cursor++ = '\0';
        }
    }
    return count;
}

/* Return the length of a control keyword at the start of text, or zero. */
static size_t control_keyword_length(const char *text) {
    static const char *const words[] = {
        "if", "then", "else", "elif", "fi", "while", "do", "done", "for"
    };
    for (size_t i = 0U; i < sizeof(words) / sizeof(words[0]); ++i) {
        size_t length = text_length(words[i]);
        size_t j = 0U;
        while (j < length && text[j] == words[i][j]) ++j;
        if (j == length &&
            (text[length] == '\0' || text[length] == ' ' ||
             text[length] == '\t' || text[length] == ';' ||
             text[length] == '\n')) {
            return length;
        }
    }
    return 0U;
}

static bool control_word_is(const char *text, const char *word) {
    return word_at_start(text, word, NULL);
}

/*
 * Split control keywords away from any inline remainder so that every
 * statement array entry is either a bare keyword or a plain command. For
 * example "then echo hi" becomes "then", "echo hi". Normalizing first keeps
 * the recursive parser below simple and makes inline commands behave the same
 * as commands on their own line.
 */
static size_t normalize_control_statements(char **input, size_t count,
                                           char **output, size_t capacity) {
    size_t out_count = 0U;
    for (size_t i = 0U; i < count; ++i) {
        char *statement = input[i];
        for (;;) {
            size_t keyword = control_keyword_length(statement);
            if (keyword == 0U || statement[keyword] == '\0') {
                if (out_count >= capacity) return capacity + 1U;
                output[out_count++] = statement;
                break;
            }
            statement[keyword] = '\0';
            if (out_count >= capacity) return capacity + 1U;
            output[out_count++] = statement;
            statement += keyword + 1U;
            while (*statement == ' ' || *statement == '\t') ++statement;
            if (*statement == '\0') break;
        }
    }
    return out_count;
}

static void if_error(const char *message) {
    (void)write_text(message);
    command_status = 1;
}

static size_t execute_if_construct(char **statements, size_t count,
                                   size_t index, bool execute);
static size_t execute_while_construct(char **statements, size_t count,
                                      size_t index, bool execute);
static size_t execute_for_construct(char **statements, size_t count,
                                    size_t index, bool execute);

/*
 * Execute statements from index until one of the block terminators. The
 * returned index points at the terminator and *stop is set to 1 (else),
 * 2 (elif), 3 (fi), 4 (done), or 0 (end of input). When execute is false the
 * commands are skipped, but nested constructs are still parsed so their
 * closing tokens are consumed correctly.
 */
static size_t execute_statement_list(char **statements, size_t count,
                                     size_t index, bool execute, int *stop) {
    while (index < count) {
        if (control_word_is(statements[index], "fi")) {
            *stop = 3;
            return index;
        }
        if (control_word_is(statements[index], "else")) {
            *stop = 1;
            return index;
        }
        if (control_word_is(statements[index], "elif")) {
            *stop = 2;
            return index;
        }
        if (control_word_is(statements[index], "done")) {
            *stop = 4;
            return index;
        }
        if (control_word_is(statements[index], "if")) {
            index = execute_if_construct(statements, count, index, execute);
            continue;
        }
        if (control_word_is(statements[index], "while")) {
            index = execute_while_construct(statements, count, index, execute);
            continue;
        }
        if (control_word_is(statements[index], "for")) {
            index = execute_for_construct(statements, count, index, execute);
            continue;
        }
        if (control_word_is(statements[index], "then")) {
            if_error("if: unexpected then\n");
            *stop = 0;
            return count;
        }
        if (execute) execute_line(statements[index]);
        ++index;
    }
    *stop = 0;
    return count;
}

/*
 * Execute an if/elif/else/fi construct. statements[index] is the opening
 * "if" token. Clauses are evaluated in order; only the first true condition's
 * body runs, and a final else runs when no condition matched. The condition
 * and body commands use the normal command line path, so pipelines,
 * redirection, test, and &&/|| all work inside them.
 */
static size_t execute_if_construct(char **statements, size_t count,
                                   size_t index, bool execute) {
    bool taken = false;
    for (;;) {
        ++index; /* move past "if" or "elif" */
        if (index >= count) {
            if_error("if: missing condition\n");
            return count;
        }
        char *condition = statements[index++];
        bool eligible = execute && !taken;
        bool matched = false;
        if (eligible) {
            execute_line(condition);
            matched = (command_status == 0);
        }
        if (matched) taken = true;

        if (index >= count || !control_word_is(statements[index], "then")) {
            if_error("if: expected then\n");
            return count;
        }
        ++index;

        int stop = 0;
        index = execute_statement_list(statements, count, index,
                                       execute && matched, &stop);
        if (stop == 1) {
            ++index; /* move past "else" */
            index = execute_statement_list(statements, count, index,
                                           execute && !taken, &stop);
            if (stop != 3) {
                if_error("if: missing fi\n");
                return count;
            }
            return index + 1U;
        }
        if (stop == 2) continue; /* "elif": evaluate the next clause */
        if (stop == 3) return index + 1U;
        if_error("if: missing fi\n");
        return count;
    }
}

/*
 * Execute a while COND; do BODY; done construct. The body is parsed once to
 * locate the matching "done" (so nested constructs are consumed), then run
 * once per successful evaluation of the condition. A hard iteration cap keeps
 * a runaway loop from locking up the shell.
 */
static size_t execute_while_construct(char **statements, size_t count,
                                      size_t index, bool execute) {
    ++index; /* move past "while" */
    if (index >= count) {
        if_error("while: missing condition\n");
        return count;
    }
    char *condition = statements[index++];
    if (index >= count || !control_word_is(statements[index], "do")) {
        if_error("while: expected do\n");
        return count;
    }
    ++index;
    size_t body_start = index;

    int stop = 0;
    size_t body_end = execute_statement_list(statements, count, body_start,
                                             false, &stop);
    if (stop != 4) {
        if_error("while: missing done\n");
        return count;
    }
    size_t after = body_end + 1U;
    if (!execute) {
        return after;
    }

    size_t iterations = 0U;
    for (;;) {
        execute_line(condition);
        if (command_status != 0) {
            break;
        }
        if (iterations >= MAX_LOOP_ITERATIONS) {
            if_error("while: iteration limit reached\n");
            break;
        }
        int body_stop = 0;
        (void)execute_statement_list(statements, count, body_start, true,
                                     &body_stop);
        ++iterations;
    }
    return after;
}

/* Parse "VAR in LIST" from a for statement and expand $NAME in LIST. */
static bool parse_for_spec(char *spec, char *var, size_t var_capacity,
                           char *list, size_t list_capacity) {
    char *cursor = spec;
    while (*cursor == ' ' || *cursor == '\t') ++cursor;
    char *name = cursor;
    while (*cursor != '\0' && *cursor != ' ' && *cursor != '\t') ++cursor;
    size_t name_length = (size_t)(cursor - name);
    if (name_length == 0U || name_length >= var_capacity) {
        return false;
    }
    for (size_t i = 0U; i < name_length; ++i) {
        var[i] = name[i];
    }
    var[name_length] = '\0';
    if (!shell_var_name_valid(var)) {
        return false;
    }
    while (*cursor == ' ' || *cursor == '\t') ++cursor;
    if (cursor[0] != 'i' || cursor[1] != 'n' ||
        (cursor[2] != '\0' && cursor[2] != ' ' && cursor[2] != '\t')) {
        return false;
    }
    cursor += 2;
    while (*cursor == ' ' || *cursor == '\t') ++cursor;
    (void)shvar_substitute(cursor, list, list_capacity);
    return true;
}

/*
 * Execute a for VAR in LIST; do BODY; done construct. The body is parsed once
 * to find "done", then run once per whitespace-separated word in LIST with VAR
 * assigned to that word.
 */
static size_t execute_for_construct(char **statements, size_t count,
                                    size_t index, bool execute) {
    ++index; /* move past "for" */
    if (index >= count) {
        if_error("for: missing variable\n");
        return count;
    }
    char *spec = statements[index++];
    char var[MAX_VAR_NAME];
    char list[MAX_VAR_VALUE];
    if (!parse_for_spec(spec, var, sizeof(var), list, sizeof(list))) {
        if_error("for: expected 'for VAR in LIST'\n");
        return count;
    }
    if (index >= count || !control_word_is(statements[index], "do")) {
        if_error("for: expected do\n");
        return count;
    }
    ++index;
    size_t body_start = index;

    int stop = 0;
    size_t body_end = execute_statement_list(statements, count, body_start,
                                             false, &stop);
    if (stop != 4) {
        if_error("for: missing done\n");
        return count;
    }
    size_t after = body_end + 1U;
    if (!execute) {
        return after;
    }

    char *cursor = list;
    size_t iterations = 0U;
    while (*cursor != '\0') {
        while (*cursor == ' ' || *cursor == '\t') ++cursor;
        if (*cursor == '\0') {
            break;
        }
        char *word = cursor;
        while (*cursor != '\0' && *cursor != ' ' && *cursor != '\t') ++cursor;
        if (*cursor != '\0') {
            *cursor++ = '\0';
        }
        if (iterations >= MAX_LOOP_ITERATIONS) {
            if_error("for: iteration limit reached\n");
            break;
        }
        if (!shell_var_set(var, word)) {
            if_error("for: cannot assign variable\n");
            break;
        }
        int body_stop = 0;
        (void)execute_statement_list(statements, count, body_start, true,
                                     &body_stop);
        ++iterations;
    }
    return after;
}

/* Return true when every "if" token in the block has a matching "fi". */
static bool control_block_complete(const char *text) {
    size_t length = text_length(text);
    if (length >= sizeof(control_scratch)) return true;
    for (size_t i = 0U; i <= length; ++i) control_scratch[i] = text[i];

    char *raw[MAX_CONTROL_STATEMENTS];
    size_t raw_count = split_control_statements(control_scratch, raw,
                                                MAX_CONTROL_STATEMENTS);
    if (raw_count > MAX_CONTROL_STATEMENTS) return true;
    size_t count = normalize_control_statements(
        raw, raw_count, control_statements,
        sizeof(control_statements) / sizeof(control_statements[0]));
    if (count > sizeof(control_statements) / sizeof(control_statements[0])) {
        return true;
    }

    int if_depth = 0;
    int loop_depth = 0;
    for (size_t i = 0U; i < count; ++i) {
        if (control_word_is(control_statements[i], "if")) {
            ++if_depth;
        } else if (control_word_is(control_statements[i], "fi")) {
            if (if_depth > 0) --if_depth;
        } else if (control_word_is(control_statements[i], "while") ||
                   control_word_is(control_statements[i], "for")) {
            ++loop_depth;
        } else if (control_word_is(control_statements[i], "done")) {
            if (loop_depth > 0) --loop_depth;
        }
    }
    return if_depth == 0 && loop_depth == 0;
}

/*
 * Execute an if/elif/else/fi or while/for block. Statements are split at ';'
 * and newlines, normalized so keywords stand alone, then parsed recursively.
 * This supports nested constructs while keeping the existing pipeline,
 * redirection, and &&/|| behavior for each command.
 */
static void execute_control_block(char *text) {
    char *raw[MAX_CONTROL_STATEMENTS];
    size_t raw_count = split_control_statements(text, raw,
                                                MAX_CONTROL_STATEMENTS);
    if (raw_count > MAX_CONTROL_STATEMENTS) {
        if_error("if: too many statements\n");
        return;
    }
    if (raw_count == 0U) {
        if_error("if: missing condition and fi\n");
        return;
    }

    size_t capacity = sizeof(control_statements) / sizeof(control_statements[0]);
    size_t count = normalize_control_statements(raw, raw_count,
                                                control_statements, capacity);
    if (count > capacity) {
        if_error("if: too many statements\n");
        return;
    }
    size_t index = 0U;
    while (index < count) {
        if (control_word_is(control_statements[index], "if")) {
            index = execute_if_construct(control_statements, count, index,
                                         true);
        } else if (control_word_is(control_statements[index], "while")) {
            index = execute_while_construct(control_statements, count, index,
                                            true);
        } else if (control_word_is(control_statements[index], "for")) {
            index = execute_for_construct(control_statements, count, index,
                                          true);
        } else if (control_word_is(control_statements[index], "done") ||
                   control_word_is(control_statements[index], "fi") ||
                   control_word_is(control_statements[index], "else") ||
                   control_word_is(control_statements[index], "elif")) {
            if_error("control: unexpected keyword\n");
            return;
        } else {
            execute_line(control_statements[index]);
            ++index;
        }
    }
}

/*
 * Execute a command line containing shell control operators.
 *
 * The operators are handled left to right:
 *   ;   always run the next command
 *   &&  run the next command only when the previous status was zero
 *   ||  run the next command only when the previous status was nonzero
 *
 * Each segment may itself be a pipeline, which is handled by
 * execute_pipeline(). The global command_status carries the status of the
 * most recent segment, so skipped segments leave the previous status intact.
 */
static void execute_line(char *line) {
    if (execute_line_depth >= MAX_EXECUTE_NESTING) {
        if_error("control: nesting too deep\n");
        return;
    }
    char *work = execute_line_buffers[execute_line_depth++];
    size_t length = text_length(line);
    if (length >= CONTROL_BUFFER_SIZE) {
        --execute_line_depth;
        if_error("control: line too long\n");
        return;
    }
    for (size_t i = 0U; i <= length; ++i) {
        work[i] = line[i];
    }
    line = work;

    if (word_at_start(line, "if", NULL) ||
        word_at_start(line, "while", NULL) ||
        word_at_start(line, "for", NULL)) {
        execute_control_block(line);
        --execute_line_depth;
        return;
    }

    char *segment = line;
    bool run_segment = true;

    for (;;) {
        char *separator = NULL;
        char *next = NULL;
        int operator_kind = 0; /* 1 = ';', 2 = '&&', 3 = '||' */

        for (char *cursor = segment; *cursor != '\0'; ++cursor) {
            if (*cursor == ';') {
                separator = cursor;
                next = cursor + 1;
                operator_kind = 1;
                break;
            }
            if (*cursor == '&' && cursor[1] == '&') {
                separator = cursor;
                next = cursor + 2;
                operator_kind = 2;
                break;
            }
            if (*cursor == '|' && cursor[1] == '|') {
                separator = cursor;
                next = cursor + 2;
                operator_kind = 3;
                break;
            }
            if (*cursor == '|') {
                separator = cursor;
                next = cursor + 1;
                operator_kind = 4;
                break;
            }
        }
        if (separator != NULL) *separator = '\0';

        while (*segment == ' ' || *segment == '\t') ++segment;
        if (run_segment && *segment != '\0') {
            execute_pipeline(segment);
        }

        if (separator == NULL) break;

        if (operator_kind == 1) {
            run_segment = true;
        } else if (operator_kind == 2) {
            run_segment = (command_status == 0);
        } else {
            run_segment = (command_status != 0);
        }
        segment = next;
    }
    --execute_line_depth;
}

static bool read_shell_line(const char *prompt, char *buffer, size_t capacity,
                            size_t *length_out) {
    size_t length = 0U;
    bool too_long = false;
    bool esc_state = false; /* true while consuming an escape sequence */
    char esc_buf[4];
    size_t esc_len = 0U;
    buffer[0] = '\0';
    (void)write_text(prompt);

    for (;;) {
        char character;
        if (syscall2(CLONK_SYS_READ, (uint64_t)(uintptr_t)&character, 1U) != 1) {
            return false;
        }
        if (character == '\n') {
            (void)write_text("\n");
            if (too_long) {
                (void)write_text("Command too long; input discarded.\n");
                buffer[0] = '\0';
                *length_out = 0U;
            } else {
                buffer[length] = '\0';
                *length_out = length;
            }
            return true;
        }
        if (character == '\b') {
            if (too_long) {
                too_long = false;
                length = 0U;
                buffer[0] = '\0';
                (void)write_text("\n");
                (void)write_text(prompt);
            } else if (length > 0U) {
                buffer[--length] = '\0';
                (void)write_character('\b');
            }
            continue;
        }
        if (character == '\x1b') {
            esc_state = true;
            esc_len = 0U;
            continue;
        }
        if (esc_state) {
            if (esc_len == 0U && character == '[') {
                esc_buf[esc_len++] = character;
                continue;
            }
            if (esc_len == 1U) {
                if (character == 'A') {
                    /* Arrow Up: navigate history back. */
                    if (history_nav_index == 0U) {
                        if (history_count > 0U) {
                            history_nav_index = 1U;
                            for (size_t i = 0U; i < INPUT_BUFFER_SIZE; ++i) {
                                history_draft_buffer[i] = buffer[i];
                            }
                            history_nav_active = true;
                            size_t src = history_count - history_nav_index;
                            size_t copy_len = 0U;
                            while (history_lines[src][copy_len] != '\0' &&
                                   copy_len < INPUT_BUFFER_SIZE - 1U) {
                                history_nav_buffer[copy_len] = history_lines[src][copy_len];
                                ++copy_len;
                            }
                            history_nav_buffer[copy_len] = '\0';
                            while (length > 0U) {
                                (void)write_character('\b');
                                --length;
                            }
                            for (size_t i = 0U; i < copy_len; ++i) {
                                buffer[i] = history_nav_buffer[i];
                            }
                            length = copy_len;
                            buffer[length] = '\0';
                            for (size_t i = 0U; i < length; ++i) {
                                (void)write_character(buffer[i]);
                            }
                        }
                    } else if (history_nav_index > 0U && history_nav_index < history_count) {
                        ++history_nav_index;
                        size_t src = history_count - history_nav_index;
                        size_t copy_len = 0U;
                        while (history_lines[src][copy_len] != '\0' &&
                               copy_len < INPUT_BUFFER_SIZE - 1U) {
                            history_nav_buffer[copy_len] = history_lines[src][copy_len];
                            ++copy_len;
                        }
                        history_nav_buffer[copy_len] = '\0';
                        while (length > 0U) {
                            (void)write_character('\b');
                            --length;
                        }
                        for (size_t i = 0U; i < copy_len; ++i) {
                            buffer[i] = history_nav_buffer[i];
                        }
                        length = copy_len;
                        buffer[length] = '\0';
                        for (size_t i = 0U; i < length; ++i) {
                            (void)write_character(buffer[i]);
                        }
                    }
                    esc_len = 0U;
                    esc_state = false;
                    continue;
                }
                if (character == 'B') {
                    /* Arrow Down: navigate history forward. */
                    if (history_nav_index > 0U) {
                        --history_nav_index;
                        if (history_nav_index == 0U) {
                            /* Back to current line. */
                            history_nav_active = false;
                            size_t copy_len = 0U;
                            while (history_draft_buffer[copy_len] != '\0' &&
                                   copy_len < INPUT_BUFFER_SIZE - 1U) {
                                history_nav_buffer[copy_len] = history_draft_buffer[copy_len];
                                ++copy_len;
                            }
                            history_nav_buffer[copy_len] = '\0';
                            while (length > 0U) {
                                (void)write_character('\b');
                                --length;
                            }
                            for (size_t i = 0U; i < copy_len; ++i) {
                                buffer[i] = history_nav_buffer[i];
                            }
                            length = copy_len;
                            buffer[length] = '\0';
                            for (size_t i = 0U; i < length; ++i) {
                                (void)write_character(buffer[i]);
                            }
                        } else {
                            size_t src = history_count - history_nav_index;
                            size_t copy_len = 0U;
                            while (history_lines[src][copy_len] != '\0' &&
                                   copy_len < INPUT_BUFFER_SIZE - 1U) {
                                history_nav_buffer[copy_len] = history_lines[src][copy_len];
                                ++copy_len;
                            }
                            history_nav_buffer[copy_len] = '\0';
                            while (length > 0U) {
                                (void)write_character('\b');
                                --length;
                            }
                            for (size_t i = 0U; i < copy_len; ++i) {
                                buffer[i] = history_nav_buffer[i];
                            }
                            length = copy_len;
                            buffer[length] = '\0';
                            for (size_t i = 0U; i < length; ++i) {
                                (void)write_character(buffer[i]);
                            }
                        }
                    }
                    esc_len = 0U;
                    esc_state = false;
                    continue;
                }
                esc_len = 0U;
                esc_state = false;
                continue;
            }
            /* Other characters reset escape state. */
            esc_state = false;
            esc_len = 0U;
        }
        if (character >= ' ' && character <= '~' && !too_long) {
            if (length + 1U < capacity) {
                buffer[length++] = character;
                buffer[length] = '\0';
                (void)write_character(character);
            } else {
                too_long = true;
            }
        }
    }
}

static void run_shell(void) {
    for (;;) {
        size_t length = 0U;
        history_nav_index = 0U;
        history_nav_active = false;
        if (!read_shell_line("Clonk$ ", input_buffer, sizeof(input_buffer),
                             &length)) {
            (void)write_text("\nInput unavailable; returning to the kernel shell.\n");
            (void)syscall0(CLONK_SYS_EXIT);
            for (;;) __asm__ volatile ("pause");
        }
        if (length == 0U) continue;
        store_history(input_buffer);

        if ((word_at_start(input_buffer, "if", NULL) ||
             word_at_start(input_buffer, "while", NULL) ||
             word_at_start(input_buffer, "for", NULL)) &&
            !control_block_complete(input_buffer)) {
            size_t used = length;
            bool complete = false;
            for (size_t i = 0U; i <= length; ++i) {
                control_buffer[i] = input_buffer[i];
            }
            while (!complete) {
                if (used + 2U >= sizeof(control_buffer)) {
                    (void)write_text("control: block too long; input discarded.\n");
                    command_status = 1;
                    break;
                }
                control_buffer[used++] = '\n';
                control_buffer[used] = '\0';

                size_t added = 0U;
                if (!read_shell_line("> ", control_buffer + used,
                                     sizeof(control_buffer) - used, &added)) {
                    (void)write_text("\nInput unavailable; returning to the kernel shell.\n");
                    (void)syscall0(CLONK_SYS_EXIT);
                    for (;;) __asm__ volatile ("pause");
                }
                used += added;
                complete = control_block_complete(control_buffer);
            }
            if (complete) execute_line(control_buffer);
            continue;
        }

        execute_line(input_buffer);
    }
}

void _start(void) {
    static const char validation_failed[] = "USER: syscall validation FAILED\n";
    static const char validation_passed[] = "USER: syscall validation passed.\n";
    static const char filesystem_validation_failed[] =
        "USER: filesystem syscall validation FAILED\n";
    static const char filesystem_validation_passed[] =
        "USER: filesystem syscall validation passed.\n";
    static const char banner[] =
        "CLONK userspace shell\n"
        "Type help for available commands.\n";

    if (syscall_validation_self_test() != 0) {
        (void)write_text(validation_failed);
    } else {
        (void)write_text(validation_passed);
    }
    if (filesystem_syscall_self_test() != 0) {
        (void)write_text(filesystem_validation_failed);
    } else {
        (void)write_text(filesystem_validation_passed);
    }
#ifdef CLONK_TEST_SUPERVISOR_FAULT
    (void)*(volatile uint64_t *)(uintptr_t)0xFFFFFFFF80000000ULL;
#endif
    (void)write_text(banner);
    run_shell();
}
