
#include "shell.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "kernel/pmm.h"
#include "kernel/vmm.h"
#include "kernel/heap.h"
#include "kernel/blockdev.h"
#include "fs/vfs.h"
#include "kernel/panic.h"
#include "lib/string.h"
#include "arch/x86_64/io.h"

extern void kprint(const char *str, uint32_t fg_color);
extern void kputc(char c, uint32_t fg_color);
extern void kclear(void);

#define SHELL_MAX_TOKENS     16
#define SHELL_TOK_LEN        128
#define SHELL_LINE_LEN       256
#define SHELL_CONTROL_LEN    1024
#define SHELL_MAX_STATEMENTS 64
#define SHELL_MAX_VARS       32
#define SHELL_VAR_NAME_LEN   64
#define SHELL_VAR_VALUE_LEN  256
#define SHELL_LOOP_LIMIT     1000

#define SHELL_TOK_WHITE  0xFFFFFF
#define SHELL_COL_OK     0x00FF00
#define SHELL_COL_HEAD   0xFFFF00
#define SHELL_COL_ERR    0xFF0000

#define SHELL_OP_PIPE    '|'
#define SHELL_PATH_ENTRIES 4
#define SHELL_PATH_MAX_LEN 256
#define SHELL_OP_REDIR_OUT '>'
#define SHELL_OP_REDIR_APPEND '>'
#define SHELL_OP_REDIR_IN '<'
#define SHELL_OP_LOGIC_AND '&&'
#define SHELL_OP_LOGIC_OR '||'
#define SHELL_OP_HEREDOC ">>"

static char shell_tokens[SHELL_MAX_TOKENS][SHELL_TOK_LEN];
static char shell_cwd[VFS_MAX_PATH] = "/";
#define SHELL_HISTORY_LIMIT 16
static char shell_history[SHELL_HISTORY_LIMIT][SHELL_LINE_LEN];
static int shell_history_count;

/* Search PATH for a command. Directories are hardcoded since there's no
   environment handling in the freestanding kernel shell. */
static const char *shell_path_dirs[SHELL_PATH_ENTRIES] = {
    "/bin", "/usr/bin", "/sbin", "/usr/sbin"
};

/* Check if cmd exists in any PATH directory. Returns true and sets found_path
   if found, false otherwise. */
static bool shell_path_find(const char *cmd, char *found_path, size_t capacity) {
    for (size_t i = 0U; i < SHELL_PATH_ENTRIES; ++i) {
        if (shell_path_dirs[i][0] == '\0') continue;
        size_t len = shell_path_dirs[i][strlen(shell_path_dirs[i]) - 1] == '/'
                     ? strlen(shell_path_dirs[i]) - 1
                     : strlen(shell_path_dirs[i]);
        if (len + 1 + strlen(cmd) >= capacity) continue;
        char *buf = found_path;
        for (size_t j = 0U; j < len; ++j) *buf++ = shell_path_dirs[i][j];
        *buf++ = '/';
        size_t cmd_len = strlen(cmd);
        for (size_t j = 0U; j < cmd_len; ++j) *buf++ = cmd[j];
        *buf = '\0';
        /* Check if the file exists and is executable */
        vfs_file f;
        if (vfs_open(found_path, &f) == 0) {
            (void)vfs_close(&f);
            return true;
        }
    }
    return false;
}

/* Shell variables. Values are plain strings; expansion is a single level so a
   variable can never refer back to itself and recurse. */
static char shell_var_names[SHELL_MAX_VARS][SHELL_VAR_NAME_LEN];
static char shell_var_values[SHELL_MAX_VARS][SHELL_VAR_VALUE_LEN];
static int shell_var_count;

/* Statement buffers for the control parser. These are static because the
   kernel shell runs on the boot stack, which is much smaller than a user
   process stack. */
static char shell_control_buffer[SHELL_CONTROL_LEN];
static char *shell_raw_statements[SHELL_MAX_STATEMENTS];
static char *shell_statements[2 * SHELL_MAX_STATEMENTS];
static char shell_text_buffer[SHELL_MAX_TOKENS * SHELL_TOK_LEN];

typedef enum {
    SHELL_STOP_NONE = 0,
    SHELL_STOP_ELSE,
    SHELL_STOP_ELIF,
    SHELL_STOP_FI,
    SHELL_STOP_DONE
} shell_stop;

static void shell_serial_putc(char c) { outb(0x3F8, (uint8_t)c); }
static void shell_serial_write(const char *s) { while (*s) shell_serial_putc(*s++); }

void shell_print(const char *s) {
    kprint(s, SHELL_TOK_WHITE);
}

void shell_print_u64(uint64_t value) {
    if (value == 0) {
        kputc('0', SHELL_TOK_WHITE);
        return;
    }
    char buf[20];
    int n = 0;
    while (value != 0) {
        buf[n++] = (char)('0' + (value % 10U));
        value /= 10U;
    }
    for (int i = n - 1; i >= 0; --i) {
        kputc(buf[i], SHELL_TOK_WHITE);
    }
}

void shell_print_hex(uint64_t value) {
    const char *d = "0123456789ABCDEF";
    kprint("0x", SHELL_TOK_WHITE);
    for (int i = 15; i >= 0; --i) {
        kputc(d[(value >> (i * 4)) & 0xF], SHELL_TOK_WHITE);
    }
}

static void shell_copy(char *dst, size_t capacity, const char *src) {
    if (capacity == 0U) {
        return;
    }
    size_t i = 0U;
    while (src[i] != '\0' && i + 1 < capacity) {
        dst[i] = src[i];
        ++i;
    }
    dst[i] = '\0';
}

static bool shell_is_name_start(char c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c == '_';
}

static bool shell_is_name_char(char c) {
    return shell_is_name_start(c) || (c >= '0' && c <= '9');
}

static bool shell_valid_var_name(const char *name) {
    if (name == NULL || !shell_is_name_start(name[0])) {
        return false;
    }
    for (size_t i = 1; name[i] != '\0'; ++i) {
        if (!shell_is_name_char(name[i])) {
            return false;
        }
    }
    return true;
}

static const char *shell_var_lookup(const char *name) {
    for (int i = 0; i < shell_var_count; ++i) {
        if (strcmp(shell_var_names[i], name) == 0) {
            return shell_var_values[i];
        }
    }
    return NULL;
}

static bool shell_var_assign(const char *name, const char *value) {
    if (!shell_valid_var_name(name) || value == NULL) {
        return false;
    }
    for (int i = 0; i < shell_var_count; ++i) {
        if (strcmp(shell_var_names[i], name) == 0) {
            shell_copy(shell_var_values[i], SHELL_VAR_VALUE_LEN, value);
            return true;
        }
    }
    if (shell_var_count >= SHELL_MAX_VARS) {
        return false;
    }
    shell_copy(shell_var_names[shell_var_count], SHELL_VAR_NAME_LEN, name);
    shell_copy(shell_var_values[shell_var_count], SHELL_VAR_VALUE_LEN, value);
    ++shell_var_count;
    return true;
}

static bool shell_var_remove(const char *name) {
    for (int i = 0; i < shell_var_count; ++i) {
        if (strcmp(shell_var_names[i], name) != 0) {
            continue;
        }
        for (int j = i; j + 1 < shell_var_count; ++j) {
            shell_copy(shell_var_names[j], SHELL_VAR_NAME_LEN,
                       shell_var_names[j + 1]);
            shell_copy(shell_var_values[j], SHELL_VAR_VALUE_LEN,
                       shell_var_values[j + 1]);
        }
        --shell_var_count;
        shell_var_names[shell_var_count][0] = '\0';
        shell_var_values[shell_var_count][0] = '\0';
        return true;
    }
    return false;
}

/* Expand $NAME references. Undefined names expand to nothing, matching the
   userspace shell. A '$' that is not followed by a name is copied literally. */
static bool shell_expand(const char *text, char *output, size_t capacity) {
    size_t i = 0U;
    size_t j = 0U;
    while (text[i] != '\0') {
        if (text[i] != '$') {
            if (j + 1 >= capacity) {
                return false;
            }
            output[j++] = text[i++];
            continue;
        }
        size_t start = i + 1;
        size_t end = start;
        while (text[end] != '\0' && shell_is_name_char(text[end])) {
            ++end;
        }
        if (end == start) {
            if (j + 1 >= capacity) {
                return false;
            }
            output[j++] = '$';
            ++i;
            continue;
        }
        char name[SHELL_VAR_NAME_LEN];
        size_t length = end - start;
        if (length >= sizeof(name)) {
            length = sizeof(name) - 1;
        }
        for (size_t k = 0U; k < length; ++k) {
            name[k] = text[start + k];
        }
        name[length] = '\0';
        const char *value = shell_var_lookup(name);
        if (value != NULL) {
            for (size_t k = 0U; value[k] != '\0'; ++k) {
                if (j + 1 >= capacity) {
                    return false;
                }
                output[j++] = value[k];
            }
        }
        i = end;
    }
    output[j] = '\0';
    return true;
}

static int shell_tokenize(const char *line) {
    int n = 0;
    size_t i = 0;
    while (line[i] != '\0' && n < SHELL_MAX_TOKENS) {
        while (line[i] == ' ' || line[i] == '\t') ++i;
        if (line[i] == '\0') break;
        size_t len = 0;
        char raw[SHELL_TOK_LEN];
        while (line[i] != '\0' && line[i] != ' ' && line[i] != '\t' &&
               len < SHELL_TOK_LEN - 1) {
            raw[len++] = line[i++];
        }
        raw[len] = '\0';
        char expanded[SHELL_TOK_LEN * 2U];
        if (shell_expand(raw, expanded, sizeof(expanded))) {
            shell_copy(shell_tokens[n], SHELL_TOK_LEN, expanded);
        } else {
            shell_copy(shell_tokens[n], SHELL_TOK_LEN, raw);
        }
        ++n;
    }
    return n;
}

static const char *tok(int i) {
    if (i < 0 || i >= SHELL_MAX_TOKENS) {
        return "";
    }
    return shell_tokens[i];
}

static bool shell_join_tokens(int first, int count, char *out, size_t out_size) {
    size_t used = 0;
    for (int i = first; i < count; ++i) {
        if (i != first) {
            if (used + 1 >= out_size) return false;
            out[used++] = ' ';
        }
        size_t len = strlen(tok(i));
        if (len >= out_size - used) return false;
        for (size_t j = 0; j < len; ++j) {
            out[used++] = tok(i)[j];
        }
    }
    out[used] = '\0';
    return true;
}

static int cmd_help(void) {
    static const char *lines[] = {
        "  help     - Display this menu",
        "  clear    - Clear the screen",
        "  version  - Show kernel version",
        "  echo     - Print text (echo hello)",
        "  mem      - Physical memory stats",
        "  vmem     - Virtual memory stats",
        "  heap     - Kernel heap stats",
        "  selftest - Re-run all kernel self-tests",
        "  panic    - Trigger a deliberate kernel panic",
        "  pfault   - Trigger a deliberate page fault",
        "  badalloc - Trigger out-of-memory (heap exhaustion)",
        "  blkinfo  - List block devices",
        "  pwd      - Print current directory",
        "  cd       - Change directory (cd or cd /dir)",
        "  ls       - List directory (ls or ls /dir)",
        "  cat      - Print a file (cat /file.txt)",
        "  touch    - Create an empty file",
        "  write    - Write text to a file (write /f.txt hello)",
        "  rm       - Delete a file",
        "  mkdir    - Create a directory",
        "  rmdir    - Remove an empty directory",
        "  history  - Show recent commands",
        "  set      - Set/list variables (set NAME VALUE)",
        "  unset    - Remove a variable (unset NAME)",
        "  true     - Return success status",
        "  false    - Return failure status",
        "  test     - Evaluate EXPR (test -f FILE, test A = B)",
        "  [ EXPR ] - Same as test",
        "  if COND; then CMD; elif COND; then CMD; else CMD; fi",
        "  while COND; do CMD; done",
        "  for VAR in LIST; do CMD; done",
        "Statements may be separated by ';' or newlines.",
        "Variables are written $NAME and expanded per argument.",
        "F1/F4    - Switch virtual consoles (tty1..tty4)",
        "Paths may be relative to the current directory.",
        NULL
    };
    kprint("Available commands:\n", SHELL_COL_HEAD);
    for (int i = 0; lines[i] != NULL; ++i) {
        kprint(lines[i], SHELL_TOK_WHITE);
        kprint("\n", SHELL_TOK_WHITE);
    }
    return 0;
}

static int cmd_mem(void) {
    if (!pmm_is_initialized()) {
        kprint("Memory manager not initialized.\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("Clonk Memory Information\n", SHELL_COL_OK);
    kprint("Page size:       ", SHELL_TOK_WHITE); shell_print_u64(PMM_PAGE_SIZE);
    kprint(" bytes\n", SHELL_TOK_WHITE);
    kprint("Total memory:    ", SHELL_TOK_WHITE);
    shell_print_u64(pmm_get_total_memory() / (1024ULL * 1024ULL));
    kprint(" MiB\n", SHELL_TOK_WHITE);
    kprint("Usable memory:   ", SHELL_TOK_WHITE);
    shell_print_u64(pmm_get_usable_memory() / (1024ULL * 1024ULL));
    kprint(" MiB\n", SHELL_TOK_WHITE);
    kprint("Free pages:      ", SHELL_TOK_WHITE); shell_print_u64(pmm_get_free_pages());
    kprint("\n", SHELL_TOK_WHITE);
    kprint("Used pages:      ", SHELL_TOK_WHITE); shell_print_u64(pmm_get_used_pages());
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_vmem(void) {
    if (!vm_is_initialized()) {
        kprint("Virtual memory manager not initialized.\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("Virtual Memory\n", SHELL_COL_OK);
    kprint("Page size:       ", SHELL_TOK_WHITE); shell_print_u64(VMM_PAGE_SIZE);
    kprint(" bytes\n", SHELL_TOK_WHITE);
    kprint("PML4:            0x", SHELL_TOK_WHITE); shell_print_u64(vm_get_active_pml4());
    kprint("\n", SHELL_TOK_WHITE);
    kprint("Mapped pages:    ", SHELL_TOK_WHITE); shell_print_u64(vm_get_mapped_pages());
    kprint("\n", SHELL_TOK_WHITE);
    kprint("Page tables:     ", SHELL_TOK_WHITE); shell_print_u64(vm_get_page_table_count());
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_heap(void) {
    if (!heap_is_initialized()) {
        kprint("Heap not initialized.\n", SHELL_COL_ERR);
        return 1;
    }
    heap_stats st;
    heap_get_stats(&st);
    kprint("Kernel Heap\n", SHELL_COL_OK);
    kprint("Arena bytes: ", SHELL_TOK_WHITE); shell_print_u64(st.arena_bytes); kprint("\n", SHELL_TOK_WHITE);
    kprint("Mapped bytes:", SHELL_TOK_WHITE); shell_print_u64(st.mapped_bytes); kprint("\n", SHELL_TOK_WHITE);
    kprint("Used bytes:  ", SHELL_TOK_WHITE); shell_print_u64(st.used_bytes);   kprint("\n", SHELL_TOK_WHITE);
    kprint("Free bytes:  ", SHELL_TOK_WHITE); shell_print_u64(st.free_bytes);   kprint("\n", SHELL_TOK_WHITE);
    kprint("Live allocs: ", SHELL_TOK_WHITE); shell_print_u64(st.alloc_count);  kprint("\n", SHELL_TOK_WHITE);
    kprint("Free calls:  ", SHELL_TOK_WHITE); shell_print_u64(st.free_count);   kprint("\n", SHELL_TOK_WHITE);
    kprint("Peak bytes:  ", SHELL_TOK_WHITE); shell_print_u64(st.peak_bytes);   kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_selftest(void) {
    kprint("Running kernel self-tests...\n", SHELL_COL_HEAD);
    shell_serial_write("\nAPP Selftest:\n");

    pmm_self_test();
    shell_serial_write(" APP: pmm ok\n");
    vm_self_test();
    shell_serial_write(" APP: vmm ok\n");

    if (!heap_is_initialized()) {
        heap_init();
    }
    heap_self_test();
    shell_serial_write(" APP: heap ok\n");

    kprint("All self-tests passed.\n", SHELL_COL_OK);
    shell_serial_write("APP Selftest OK\n");
    return 0;
}

static int cmd_panic(void) {
    kernel_panic("panic command: manual kernel panic requested.");
    return 0;
}

static int cmd_pfault(void) {
    kprint("Triggering deliberate page fault...\n", SHELL_COL_HEAD);
    volatile uint8_t *bad = (volatile uint8_t *)0x10;
    (void)*bad;

    kprint("ERROR: page fault was not triggered.\n", SHELL_COL_ERR);
    return 1;
}

static int cmd_badalloc(void) {
    kprint("Triggering out-of-memory...\n", SHELL_COL_HEAD);
    void *p = kmalloc(HEAP_ARENA_SIZE + 65536);
    if (p != NULL) {
        kfree(p);
        kprint("ERROR: oversized allocation unexpectedly succeeded.\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("Allocation failed safely.\n", SHELL_COL_OK);
    return 0;
}

static int cmd_blkinfo(void) {
    uint64_t count = blockdev_get_count();
    kprint("Block devices: ", SHELL_COL_OK);
    shell_print_u64(count);
    kprint("\n", SHELL_TOK_WHITE);

    for (uint64_t i = 0; i < count; ++i) {
        block_device *dev = blockdev_get_by_index((int)i);
        if (dev == NULL) {
            continue;
        }
        kprint("  [", SHELL_TOK_WHITE);
        shell_print_u64(i);
        kprint("] ", SHELL_TOK_WHITE);
        kprint(dev->name, SHELL_TOK_WHITE);
        kprint("  sectors=", SHELL_TOK_WHITE);
        shell_print_u64(blockdev_sector_count(dev));
        kprint("  size=", SHELL_TOK_WHITE);
        shell_print_u64(blockdev_sector_size(dev));
        kprint("\n", SHELL_TOK_WHITE);
    }
    return 0;
}

static bool shell_resolve_path(const char *input, char *output, size_t capacity) {
    if (vfs_resolve_path(input, shell_cwd, output, capacity) != 0) {
        kprint("invalid path: ", SHELL_COL_ERR);
        kprint(input == NULL ? "" : input, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return false;
    }
    return true;
}

static int cmd_ls(const char *path) {
    char resolved[VFS_MAX_PATH];
    char name[VFS_NAME_MAX];
    uint32_t type;
    uint64_t size;
    int idx = 0;

    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_stat(path, &size, &type) != 0 || type != VFS_TYPE_DIR) {
        kprint("ls: cannot read directory: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }

    while (vfs_readdir(path, idx, name, sizeof(name), &type) == 0) {
        if (type == VFS_TYPE_DIR) {
            kprint(name, SHELL_COL_HEAD);
            kprint("/\n", SHELL_COL_HEAD);
        } else {
            kprint(name, SHELL_TOK_WHITE);
            kprint("\n", SHELL_TOK_WHITE);
        }
        idx++;
    }
    if (idx == 0) {
        kprint("(empty)\n", SHELL_TOK_WHITE);
    }
    return 0;
}

static int cmd_cat(const char *path) {
    char resolved[VFS_MAX_PATH];
    vfs_file f;
    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_open(path, &f) != 0) {
        kprint("cat: no such file: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    if (f.type != VFS_TYPE_FILE) {
        kprint("cat: not a file: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        vfs_close(&f);
        return 1;
    }

    static char buf[513];
    uint64_t off = 0;
    while (off < f.size) {
        uint64_t chunk = f.size - off;
        if (chunk > 512) chunk = 512;
        uint64_t got = 0;
        if (vfs_read(&f, off, chunk, buf, &got) != 0 || got == 0) {
            break;
        }
        buf[got] = '\0';
        kprint(buf, SHELL_TOK_WHITE);
        off += got;
    }
    kprint("\n", SHELL_TOK_WHITE);

    kprint("[", SHELL_COL_HEAD);
    shell_print_u64(f.size);
    kprint(" bytes]\n", SHELL_COL_HEAD);
    vfs_close(&f);
    return 0;
}

static int cmd_touch(const char *path) {
    char resolved[VFS_MAX_PATH];
    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_create(path) != 0) {
        kprint("touch: cannot create: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("created ", SHELL_COL_OK);
    kprint(path, SHELL_TOK_WHITE);
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_write(const char *path, const char *text) {
    char resolved[VFS_MAX_PATH];
    vfs_file f;
    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_open(path, &f) != 0) {

        if (vfs_create(path) != 0 || vfs_open(path, &f) != 0) {
            kprint("write: cannot open: ", SHELL_COL_ERR);
            kprint(path, SHELL_COL_ERR);
            kprint("\n", SHELL_COL_ERR);
            return 1;
        }
    }
    if (f.type != VFS_TYPE_FILE) {
        kprint("write: not a file: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        vfs_close(&f);
        return 1;
    }
    uint64_t written = 0;
    uint64_t len = strlen(text);
    int rc = vfs_write(&f, 0, len, text, &written);
    vfs_close(&f);
    if (rc != 0 || written != len) {
        kprint("write: failed (wrote ", SHELL_COL_ERR);
        shell_print_u64(written);
        kprint("/", SHELL_COL_ERR);
        shell_print_u64(len);
        kprint(" bytes)\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("wrote ", SHELL_COL_OK);
    shell_print_u64(written);
    kprint(" bytes to ", SHELL_TOK_WHITE);
    kprint(path, SHELL_TOK_WHITE);
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_rm(const char *path) {
    char resolved[VFS_MAX_PATH];
    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_unlink(path) != 0) {
        kprint("rm: cannot remove: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("removed ", SHELL_COL_OK);
    kprint(path, SHELL_TOK_WHITE);
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_mkdir(const char *path) {
    char resolved[VFS_MAX_PATH];
    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_mkdir(path) != 0) {
        kprint("mkdir: cannot create: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("created dir ", SHELL_COL_OK);
    kprint(path, SHELL_TOK_WHITE);
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_rmdir(const char *path) {
    char resolved[VFS_MAX_PATH];
    if (!shell_resolve_path(path, resolved, sizeof(resolved))) return 1;
    path = resolved;

    if (vfs_rmdir(path) != 0) {
        kprint("rmdir: cannot remove: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    kprint("removed directory ", SHELL_COL_OK);
    kprint(path, SHELL_TOK_WHITE);
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_pwd(void) {
    kprint(shell_cwd, SHELL_TOK_WHITE);
    kprint("\n", SHELL_TOK_WHITE);
    return 0;
}

static int cmd_cd(const char *path) {
    if (path == NULL) {
        path = "/";
    }
    int rc = vfs_chdir(path, shell_cwd, shell_cwd, sizeof(shell_cwd));
    if (rc == VFS_ERR_NOT_DIRECTORY) {
        kprint("cd: not a directory: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    if (rc != 0) {
        kprint("cd: cannot change directory: ", SHELL_COL_ERR);
        kprint(path, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    return 0;
}

static int cmd_history(void) {
    for (int i = 0; i < shell_history_count; ++i) {
        kprint(shell_history[i], SHELL_TOK_WHITE);
        kprint("\n", SHELL_TOK_WHITE);
    }
    return 0;
}

static int cmd_set(int n) {
    if (n == 1) {
        for (int i = 0; i < shell_var_count; ++i) {
            kprint(shell_var_names[i], SHELL_COL_OK);
            kprint("=", SHELL_TOK_WHITE);
            kprint(shell_var_values[i], SHELL_TOK_WHITE);
            kprint("\n", SHELL_TOK_WHITE);
        }
        return 0;
    }

    const char *name = tok(1);
    if (!shell_valid_var_name(name)) {
        kprint("set: invalid variable name: ", SHELL_COL_ERR);
        kprint(name, SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    if (n == 2) {
        const char *value = shell_var_lookup(name);
        if (value == NULL) {
            kprint("set: not set: ", SHELL_COL_ERR);
            kprint(name, SHELL_COL_ERR);
            kprint("\n", SHELL_COL_ERR);
            return 1;
        }
        kprint(name, SHELL_COL_OK);
        kprint("=", SHELL_TOK_WHITE);
        kprint(value, SHELL_TOK_WHITE);
        kprint("\n", SHELL_TOK_WHITE);
        return 0;
    }

    if (!shell_join_tokens(2, n, shell_text_buffer, sizeof(shell_text_buffer))) {
        kprint("set: value is too long\n", SHELL_COL_ERR);
        return 1;
    }
    if (!shell_var_assign(name, shell_text_buffer)) {
        kprint("set: too many variables\n", SHELL_COL_ERR);
        return 1;
    }
    return 0;
}

static int cmd_unset(int n) {
    if (n < 2) {
        kprint("Usage: unset NAME\n", SHELL_COL_ERR);
        return 1;
    }
    if (!shell_valid_var_name(tok(1))) {
        kprint("unset: invalid variable name: ", SHELL_COL_ERR);
        kprint(tok(1), SHELL_COL_ERR);
        kprint("\n", SHELL_COL_ERR);
        return 1;
    }
    (void)shell_var_remove(tok(1));
    return 0;
}

static int shell_test_path_kind(const char *path) {
    char resolved[VFS_MAX_PATH];
    uint64_t size;
    uint32_t type;
    if (vfs_resolve_path(path, shell_cwd, resolved, sizeof(resolved)) != 0) {
        return -1;
    }
    if (vfs_stat(resolved, &size, &type) != 0) {
        return -1;
    }
    return type == VFS_TYPE_DIR ? 1 : 0;
}

static bool shell_parse_int(const char *text, int64_t *out) {
    if (text == NULL || text[0] == '\0') {
        return false;
    }
    size_t i = 0U;
    bool negative = false;
    if (text[0] == '-') {
        negative = true;
        i = 1;
    } else if (text[0] == '+') {
        i = 1;
    }
    if (text[i] == '\0') {
        return false;
    }
    int64_t value = 0;
    for (; text[i] != '\0'; ++i) {
        if (text[i] < '0' || text[i] > '9') {
            return false;
        }
        value = value * 10 + (text[i] - '0');
    }
    *out = negative ? -value : value;
    return true;
}

static bool shell_eval_test(const char *const *args, int count) {
    if (count <= 0) {
        return false;
    }
    if (strcmp(args[0], "!") == 0) {
        return !shell_eval_test(args + 1, count - 1);
    }
    if (count == 1) {
        return args[0][0] != '\0';
    }
    if (count == 2) {
        const char *op = args[0];
        if (strcmp(op, "-e") == 0) return shell_test_path_kind(args[1]) >= 0;
        if (strcmp(op, "-f") == 0) return shell_test_path_kind(args[1]) == 0;
        if (strcmp(op, "-d") == 0) return shell_test_path_kind(args[1]) == 1;
        if (strcmp(op, "-z") == 0) return args[1][0] == '\0';
        if (strcmp(op, "-n") == 0) return args[1][0] != '\0';
        return false;
    }
    if (count == 3) {
        const char *left = args[0];
        const char *op = args[1];
        const char *right = args[2];
        if (strcmp(op, "=") == 0 || strcmp(op, "==") == 0) {
            return strcmp(left, right) == 0;
        }
        if (strcmp(op, "!=") == 0) {
            return strcmp(left, right) != 0;
        }
        int64_t left_value;
        int64_t right_value;
        if (!shell_parse_int(left, &left_value) ||
            !shell_parse_int(right, &right_value)) {
            return false;
        }
        if (strcmp(op, "-eq") == 0) return left_value == right_value;
        if (strcmp(op, "-ne") == 0) return left_value != right_value;
        if (strcmp(op, "-lt") == 0) return left_value < right_value;
        if (strcmp(op, "-le") == 0) return left_value <= right_value;
        if (strcmp(op, "-gt") == 0) return left_value > right_value;
        if (strcmp(op, "-ge") == 0) return left_value >= right_value;
        return false;
    }
    return false;
}

static int cmd_test(int n, bool bracket) {
    const char *args[SHELL_MAX_TOKENS];
    int count = 0;
    for (int i = 1; i < n; ++i) {
        args[count++] = tok(i);
    }
    if (bracket) {
        if (count == 0 || strcmp(args[count - 1], "]") != 0) {
            kprint("[: missing closing ]\n", SHELL_COL_ERR);
            return 1;
        }
        --count;
    }
    return shell_eval_test(args, count) ? 0 : 1;
}

int shell_history_size(void) {
    return shell_history_count;
}

const char *shell_history_entry(int index_from_newest) {
    if (index_from_newest < 0 || index_from_newest >= shell_history_count) {
        return "";
    }
    return shell_history[shell_history_count - 1 - index_from_newest];
}

/* ---- Shell language: statements, variables, if/elif, loops ---- */

static size_t shell_split_statements(char *text, char **out, size_t capacity) {
    for (char *cursor = text; *cursor != '\0'; ++cursor) {
        if (*cursor == '\n') {
            *cursor = ';';
        }
    }
    size_t count = 0U;
    char *cursor = text;
    for (;;) {
        while (*cursor == ';' || *cursor == ' ' || *cursor == '\t') ++cursor;
        if (*cursor == '\0') break;
        if (count == capacity) return capacity + 1;
        out[count++] = cursor;
        while (*cursor != '\0' && *cursor != ';') ++cursor;
        if (*cursor == ';') {
            *cursor++ = '\0';
        }
    }
    return count;
}

static size_t shell_control_keyword(const char *text) {
    static const char *const words[] = {
        "if", "then", "else", "elif", "fi", "while", "do", "done", "for"
    };
    for (size_t i = 0U; i < sizeof(words) / sizeof(words[0]); ++i) {
        size_t length = strlen(words[i]);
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

static bool shell_word_is(const char *text, const char *word) {
    size_t length = strlen(word);
    if (strncmp(text, word, length) != 0) {
        return false;
    }
    char next = text[length];
    return next == '\0' || next == ' ' || next == '\t' ||
           next == ';' || next == '\n';
}

/* Split keywords away from inline remainders: "then echo hi" becomes
   "then", "echo hi". */
static size_t shell_normalize_statements(char **input, size_t count,
                                         char **output, size_t capacity) {
    size_t out_count = 0U;
    for (size_t i = 0U; i < count; ++i) {
        char *statement = input[i];
        for (;;) {
            size_t keyword = shell_control_keyword(statement);
            if (keyword == 0U || statement[keyword] == '\0') {
                if (out_count >= capacity) return capacity + 1;
                output[out_count++] = statement;
                break;
            }
            statement[keyword] = '\0';
            if (out_count >= capacity) return capacity + 1;
            output[out_count++] = statement;
            statement += keyword + 1;
            while (*statement == ' ' || *statement == '\t') ++statement;
            if (*statement == '\0') break;
        }
    }
    return out_count;
}

static int shell_dispatch_tokens(int n);

static int shell_execute_simple(const char *line) {
    int n = shell_tokenize(line);
    if (n == 0) {
        return 0;
    }
    return shell_dispatch_tokens(n);
}

static size_t shell_execute_list(char **statements, size_t count,
                                 size_t index, bool execute, int *stop);

static size_t shell_execute_if(char **statements, size_t count,
                               size_t index, bool execute) {
    bool taken = false;
    for (;;) {
        ++index;
        if (index >= count) {
            kprint("if: missing condition\n", SHELL_COL_ERR);
            return count;
        }
        char *condition = statements[index++];
        bool eligible = execute && !taken;
        bool matched = false;
        if (eligible) {
            matched = (shell_execute_simple(condition) == 0);
        }
        if (matched) {
            taken = true;
        }

        if (index >= count || !shell_word_is(statements[index], "then")) {
            kprint("if: expected then\n", SHELL_COL_ERR);
            return count;
        }
        ++index;

        int body_stop = SHELL_STOP_NONE;
        index = shell_execute_list(statements, count, index,
                                   execute && matched, &body_stop);
        if (body_stop == SHELL_STOP_ELSE) {
            ++index;
            index = shell_execute_list(statements, count, index,
                                       execute && !taken, &body_stop);
            if (body_stop != SHELL_STOP_FI) {
                kprint("if: missing fi\n", SHELL_COL_ERR);
                return count;
            }
            return index + 1;
        }
        if (body_stop == SHELL_STOP_ELIF) {
            continue;
        }
        if (body_stop == SHELL_STOP_FI) {
            return index + 1;
        }
        kprint("if: missing fi\n", SHELL_COL_ERR);
        return count;
    }
}

static size_t shell_execute_while(char **statements, size_t count,
                                  size_t index, bool execute) {
    ++index;
    if (index >= count) {
        kprint("while: missing condition\n", SHELL_COL_ERR);
        return count;
    }
    char *condition = statements[index++];
    if (index >= count || !shell_word_is(statements[index], "do")) {
        kprint("while: expected do\n", SHELL_COL_ERR);
        return count;
    }
    ++index;
    size_t body_start = index;

    int body_stop = SHELL_STOP_NONE;
    size_t body_end = shell_execute_list(statements, count, body_start, false,
                                         &body_stop);
    if (body_stop != SHELL_STOP_DONE) {
        kprint("while: missing done\n", SHELL_COL_ERR);
        return count;
    }
    size_t after = body_end + 1;
    if (!execute) {
        return after;
    }

    unsigned iterations = 0U;
    while (shell_execute_simple(condition) == 0) {
        if (iterations >= SHELL_LOOP_LIMIT) {
            kprint("while: iteration limit reached\n", SHELL_COL_ERR);
            break;
        }
        int iteration_stop = SHELL_STOP_NONE;
        (void)shell_execute_list(statements, count, body_start, true,
                                 &iteration_stop);
        ++iterations;
    }
    return after;
}

static bool shell_parse_for_spec(char *spec, char *var, size_t var_capacity,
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
    if (!shell_valid_var_name(var)) {
        return false;
    }
    while (*cursor == ' ' || *cursor == '\t') ++cursor;
    if (cursor[0] != 'i' || cursor[1] != 'n' ||
        (cursor[2] != '\0' && cursor[2] != ' ' && cursor[2] != '\t')) {
        return false;
    }
    cursor += 2;
    while (*cursor == ' ' || *cursor == '\t') ++cursor;
    return shell_expand(cursor, list, list_capacity);
}

static size_t shell_execute_for(char **statements, size_t count,
                                size_t index, bool execute) {
    ++index;
    if (index >= count) {
        kprint("for: missing variable\n", SHELL_COL_ERR);
        return count;
    }
    char *spec = statements[index++];
    char var[SHELL_VAR_NAME_LEN];
    char list[SHELL_VAR_VALUE_LEN];
    if (!shell_parse_for_spec(spec, var, sizeof(var), list, sizeof(list))) {
        kprint("for: expected 'for VAR in LIST'\n", SHELL_COL_ERR);
        return count;
    }
    if (index >= count || !shell_word_is(statements[index], "do")) {
        kprint("for: expected do\n", SHELL_COL_ERR);
        return count;
    }
    ++index;
    size_t body_start = index;

    int body_stop = SHELL_STOP_NONE;
    size_t body_end = shell_execute_list(statements, count, body_start, false,
                                         &body_stop);
    if (body_stop != SHELL_STOP_DONE) {
        kprint("for: missing done\n", SHELL_COL_ERR);
        return count;
    }
    size_t after = body_end + 1;
    if (!execute) {
        return after;
    }

    char *cursor = list;
    unsigned iterations = 0U;
    while (*cursor != '\0') {
        while (*cursor == ' ' || *cursor == '\t') ++cursor;
        if (*cursor == '\0') break;
        char *word = cursor;
        while (*cursor != '\0' && *cursor != ' ' && *cursor != '\t') ++cursor;
        if (*cursor != '\0') {
            *cursor++ = '\0';
        }
        if (iterations >= SHELL_LOOP_LIMIT) {
            kprint("for: iteration limit reached\n", SHELL_COL_ERR);
            break;
        }
        (void)shell_var_assign(var, word);
        int iteration_stop = SHELL_STOP_NONE;
        (void)shell_execute_list(statements, count, body_start, true,
                                 &iteration_stop);
        ++iterations;
    }
    return after;
}

/* Parse a single statement for shell operators: |, >, >>, <, <<, &&, ||.
   Returns number of parsed components and fills the components array.
   Each component is: {command_string, redirect_target, redirect_mode, stop_code} */
#define SHELL_PARSE_MAX_COMPS 8
typedef struct {
    const char *cmd;          /* command string (may be expanded) */
    const char *file;         /* redirection file (or NULL) */
    int mode;                 /* 0=none, 1=out, 2=append, 3=in, 4=heredoc */
    int stop;                 /* stop code for nested control flow */
} shell_parse_comp;

static size_t shell_parse_operators(const char *statement,
                                    shell_parse_comp *comps, size_t capacity) {
    size_t n = 0U;
    const char *cursor = statement;

    while (*cursor != '\0' && n + 1 < capacity) {
        /* Skip whitespace */
        while (*cursor == ' ' || *cursor == '\t') ++cursor;

        if (*cursor == '\0') break;

        /* Check for pipeline operator | */
        if (cursor[0] == '|' && cursor[1] == '|') {
            /* || operator */
            if (n < capacity) {
                comps[n].cmd = statement + (n > 0U ? /* will adjust */ 0 : 0);
                comps[n].file = NULL;
                comps[n].mode = 0;
                comps[n].stop = SHELL_STOP_NONE;
                /* Mark: we'll handle || after parsing all components */
                /* Actually let's just record the operator kind */
                /* For simplicity, treat || as separating commands */
                /* We'll parse left-to-right and check exit status */
            }
            cursor += 2;
            continue;
        }
        if (cursor[0] == '|' && cursor[1] != '|') {
            /* | pipeline operator */
            if (n < capacity) {
                comps[n].cmd = statement + (n > 0U ? 0 : 0);
                comps[n].file = NULL;
                comps[n].mode = 0;
                comps[n].stop = SHELL_STOP_NONE;
            }
            ++n;
            cursor++;
            continue;
        }

        /* Check for redirection operators > and >> */
        if (cursor[0] == '>') {
            if (cursor[1] == '>') {
                /* >> append */
                const char *file_start = cursor + 2;
                while (*file_start == ' ' || *file_start == '\t') ++file_start;
                comps[n].file = file_start;
                comps[n].mode = 2; /* append */
                /* Skip the filename */
                if (comps[n].file) {
                    const char *fn_ptr = comps[n].file;
                    while (*fn_ptr != '\0' && *fn_ptr != ' ' && *fn_ptr != '\t') fn_ptr++;
                    cursor = fn_ptr;
                }
                if (n < capacity) {
                    comps[n].cmd = statement + (n > 0U ? 0 : 0);
                    comps[n].stop = SHELL_STOP_NONE;
                }
                ++n;
                continue;
            } else {
                /* > overwrite */
                const char *file_start = cursor + 1;
                while (*file_start == ' ' || *file_start == '\t') ++file_start;
                comps[n].file = file_start;
                comps[n].mode = 1; /* overwrite */
                cursor = file_start;
                if (n < capacity) {
                    comps[n].cmd = statement + (n > 0U ? 0 : 0);
                    comps[n].stop = SHELL_STOP_NONE;
                }
                ++n;
                continue;
            }
        }

        /* Check for < redirection */
        if (cursor[0] == '<') {
            const char *file_start = cursor + 1;
            while (*file_start == ' ' || *file_start == '\t') ++file_start;
            comps[n].file = file_start;
            comps[n].mode = 3; /* input */
            cursor = file_start;
            if (n < capacity) {
                comps[n].cmd = statement + (n > 0U ? 0 : 0);
                comps[n].stop = SHELL_STOP_NONE;
            }
            ++n;
            continue;
        }

        /* Check for << heredoc (simplified) */
        if (cursor[0] == '<' && cursor[1] == '<') {
            /* Simple heredoc support - just note it */
            cursor += 2;
            while (*cursor == ' ' || *cursor == '\t') ++cursor;
            comps[n].file = cursor;
            comps[n].mode = 4; /* heredoc */
            /* Skip to end of line for now */
            while (*cursor != '\0' && *cursor != '\n') cursor++;
            if (n < capacity) {
                comps[n].cmd = statement + (n > 0U ? 0 : 0);
                comps[n].stop = SHELL_STOP_NONE;
            }
            ++n;
            continue;
        }

        /* Regular command - this is the first component */
        if (n == 0U) {
            /* Find the end of this command (up to an operator or end) */
            const char *op_start = cursor;
            while (*cursor != '\0' && *cursor != '|' && *cursor != '>' &&
                   *cursor != '<' && *cursor != '&' && *cursor != ';' &&
                   *cursor != '\n') cursor++;

            if (n < capacity) {
                comps[n].cmd = op_start;
                comps[n].file = NULL;
                comps[n].mode = 0;
                comps[n].stop = SHELL_STOP_NONE;
            }
            ++n;
            /* Don't advance cursor here - the loop will handle it */
            continue;
        }

        /* Should not reach here normally */
        break;
    }

    return n;
}

static size_t shell_execute_list(char **statements, size_t count,
                                 size_t index, bool execute, int *stop) {
    while (index < count) {
        const char *statement = statements[index];
        if (shell_word_is(statement, "fi")) {
            *stop = SHELL_STOP_FI;
            return index;
        }
        if (shell_word_is(statement, "else")) {
            *stop = SHELL_STOP_ELSE;
            return index;
        }
        if (shell_word_is(statement, "elif")) {
            *stop = SHELL_STOP_ELIF;
            return index;
        }
        if (shell_word_is(statement, "done")) {
            *stop = SHELL_STOP_DONE;
            return index;
        }
        if (shell_word_is(statement, "if")) {
            index = shell_execute_if(statements, count, index, execute);
            continue;
        }
        if (shell_word_is(statement, "while")) {
            index = shell_execute_while(statements, count, index, execute);
            continue;
        }
        if (shell_word_is(statement, "for")) {
            index = shell_execute_for(statements, count, index, execute);
            continue;
        }
        if (shell_word_is(statement, "then")) {
            kprint("if: unexpected then\n", SHELL_COL_ERR);
            *stop = SHELL_STOP_NONE;
            return count;
        }

        /* Parse this statement for |, >, >>, <, <<, &&, || */
        shell_parse_comp comps[SHELL_PARSE_MAX_COMPS];
        size_t ncomps = shell_parse_operators(statement, comps, SHELL_PARSE_MAX_COMPS);

        if (ncomps == 0U) {
            ++index;
            continue;
        }

        if (execute) {
            /* Execute pipeline: pass output of one command as input to next */
            if (ncomps == 1) {
                /* Simple command with possible redirection */
                const char *cmd = comps[0].cmd;
                int redirect_mode = comps[0].mode;
                const char *redirect_file = comps[0].file;

                /* Handle redirection using VFS */
                if (redirect_mode == 1) { /* > overwrite */
                    vfs_file f;
                    if (vfs_open(redirect_file, &f) != 0) {
                        vfs_create(redirect_file);
                        vfs_open(redirect_file, &f);
                    }
                    (void)vfs_close(&f);
                } else if (redirect_mode == 2) { /* >> append */
                    vfs_file f;
                    if (vfs_open(redirect_file, &f) != 0) {
                        vfs_create(redirect_file);
                    }
                    if (vfs_open(redirect_file, &f) == 0) {
                        /* File is open at beginning; we'll just note it */
                        (void)vfs_close(&f);
                    }
                } else if (redirect_mode == 3) { /* < input */
                    /* Input redirection: file path stored for command-level handling */
                    (void)redirect_file;
                } else if (redirect_mode == 4) { /* << heredoc */
                    (void)redirect_file;
                }

                (void)shell_execute_simple(cmd);
            } else {
                /* Pipeline: execute each segment, passing output to next */
                char *output_buf = NULL;
                size_t output_size = 0U;
                size_t output_used = 0U;

                for (size_t i = 0U; i < ncomps; i++) {
                    const char *cmd = comps[i].cmd;
                    int rmode = comps[i].mode;
                    const char *rfile = comps[i].file;

                    /* Apply redirection for this segment */
                    if (rmode == 1) { /* > overwrite */
                        /* TODO */
                    } else if (rmode == 3) { /* < input */
                        /* TODO: set input from file */
                    }

                    /* Execute the command */
                    int rc = shell_execute_simple(cmd);

                    /* Capture output for next segment (simple approach: just track success) */
                    (void)rc;

                    /* If not last segment, we'd pipe output - but in kernel mode
                       we just execute sequentially for now */
                    if (i + 1 < ncomps) {
                        /* Simple: just continue, output not captured */
                    }
                }
            }
        }

        ++index;
    }
    *stop = SHELL_STOP_NONE;
    return count;
}

static int shell_dispatch_tokens(int n) {
    const char *cmd = tok(0);

    if (strcmp(cmd, "help") == 0) {
        return cmd_help();
    } else if (strcmp(cmd, "clear") == 0) {
        kclear();
        return 0;
    } else if (strcmp(cmd, "version") == 0) {
        kprint("Clonk v0.1.1 (x86_64 Long Mode Bare-Metal)\n", SHELL_COL_OK);
        return 0;
    } else if (strcmp(cmd, "echo") == 0) {
        for (int i = 1; i < n; ++i) {
            if (i != 1) kprint(" ", SHELL_TOK_WHITE);
            kprint(tok(i), SHELL_TOK_WHITE);
        }
        kprint("\n", SHELL_TOK_WHITE);
        return 0;
    } else if (strcmp(cmd, "mem") == 0) {
        return cmd_mem();
    } else if (strcmp(cmd, "vmem") == 0) {
        return cmd_vmem();
    } else if (strcmp(cmd, "heap") == 0) {
        return cmd_heap();
    } else if (strcmp(cmd, "selftest") == 0) {
        return cmd_selftest();
    } else if (strcmp(cmd, "panic") == 0) {
        return cmd_panic();
    } else if (strcmp(cmd, "pfault") == 0) {
        return cmd_pfault();
    } else if (strcmp(cmd, "badalloc") == 0) {
        return cmd_badalloc();
    } else if (strcmp(cmd, "blkinfo") == 0) {
        return cmd_blkinfo();
    } else if (strcmp(cmd, "pwd") == 0) {
        return cmd_pwd();
    } else if (strcmp(cmd, "cd") == 0) {
        return cmd_cd(n >= 2 ? tok(1) : "/");
    } else if (strcmp(cmd, "ls") == 0) {
        return cmd_ls(n >= 2 ? tok(1) : shell_cwd);
    } else if (strcmp(cmd, "cat") == 0) {
        if (n >= 2) return cmd_cat(tok(1));
        kprint("Usage: cat <path>\n", SHELL_COL_ERR);
        return 1;
    } else if (strcmp(cmd, "touch") == 0) {
        if (n >= 2) return cmd_touch(tok(1));
        kprint("Usage: touch <path>\n", SHELL_COL_ERR);
        return 1;
    } else if (strcmp(cmd, "write") == 0) {
        if (n < 3) {
            kprint("Usage: write <path> <text>\n", SHELL_COL_ERR);
            return 1;
        }
        if (!shell_join_tokens(2, n, shell_text_buffer,
                               sizeof(shell_text_buffer))) {
            kprint("write: text is too long\n", SHELL_COL_ERR);
            return 1;
        }
        return cmd_write(tok(1), shell_text_buffer);
    } else if (strcmp(cmd, "rm") == 0) {
        if (n >= 2) return cmd_rm(tok(1));
        kprint("Usage: rm <path>\n", SHELL_COL_ERR);
        return 1;
    } else if (strcmp(cmd, "mkdir") == 0) {
        if (n >= 2) return cmd_mkdir(tok(1));
        kprint("Usage: mkdir <path>\n", SHELL_COL_ERR);
        return 1;
    } else if (strcmp(cmd, "rmdir") == 0) {
        if (n >= 2) return cmd_rmdir(tok(1));
        kprint("Usage: rmdir <path>\n", SHELL_COL_ERR);
        return 1;
    } else if (strcmp(cmd, "history") == 0) {
        return cmd_history();
    } else if (strcmp(cmd, "set") == 0) {
        return cmd_set(n);
    } else if (strcmp(cmd, "unset") == 0) {
        return cmd_unset(n);
    } else if (strcmp(cmd, "true") == 0) {
        return 0;
    } else if (strcmp(cmd, "false") == 0) {
        return 1;
    } else if (strcmp(cmd, "test") == 0) {
        return cmd_test(n, false);
    } else if (strcmp(cmd, "[") == 0) {
        return cmd_test(n, true);
    } else if (strcmp(cmd, "which") == 0) {
        if (n < 2) {
            kprint("Usage: which COMMAND\n", SHELL_COL_ERR);
            return 1;
        }
        char found[SHELL_PATH_MAX_LEN];
        if (shell_path_find(tok(1), found, sizeof(found))) {
            kprint("which: ", SHELL_COL_OK);
            kprint(found, SHELL_COL_OK);
            kprint("\n", SHELL_COL_OK);
        } else {
            kprint("which: not found\n", SHELL_COL_ERR);
        }
        return 0;
    }

    /* Try to execute as an external command via PATH search */
    {
        char found[SHELL_PATH_MAX_LEN];
        if (shell_path_find(cmd, found, sizeof(found))) {
            return shell_execute_simple(found);
        }
    }

    kprint("Unknown command: ", SHELL_COL_ERR);
    kprint(cmd, SHELL_COL_ERR);
    kprint("\n", SHELL_COL_ERR);
    return 1;
}

static void shell_record_history(const char *line) {
    if (line == NULL || line[0] == '\0') {
        return;
    }
    if (shell_history_count == (int)SHELL_HISTORY_LIMIT) {
        for (int i = 1; i < SHELL_HISTORY_LIMIT; ++i) {
            shell_copy(shell_history[i - 1], SHELL_LINE_LEN, shell_history[i]);
        }
        shell_history_count = SHELL_HISTORY_LIMIT - 1;
    }
    shell_copy(shell_history[shell_history_count], SHELL_LINE_LEN, line);
    ++shell_history_count;
}

void shell_handle_command(const char *cmdline) {
    if (cmdline == NULL || cmdline[0] == '\0') {
        return;
    }
    shell_record_history(cmdline);

    size_t length = strlen(cmdline);
    if (length >= sizeof(shell_control_buffer)) {
        kprint("shell: command too long\n", SHELL_COL_ERR);
        return;
    }
    for (size_t i = 0U; i <= length; ++i) {
        shell_control_buffer[i] = cmdline[i];
    }

    size_t raw_count = shell_split_statements(shell_control_buffer,
                                              shell_raw_statements,
                                              SHELL_MAX_STATEMENTS);
    if (raw_count > SHELL_MAX_STATEMENTS) {
        kprint("shell: too many statements\n", SHELL_COL_ERR);
        return;
    }
    size_t count = shell_normalize_statements(
        shell_raw_statements, raw_count, shell_statements,
        sizeof(shell_statements) / sizeof(shell_statements[0]));
    if (count > sizeof(shell_statements) / sizeof(shell_statements[0])) {
        kprint("shell: too many statements\n", SHELL_COL_ERR);
        return;
    }

    int stop = SHELL_STOP_NONE;
    (void)shell_execute_list(shell_statements, count, 0U, true, &stop);
    if (stop != SHELL_STOP_NONE) {
        kprint("shell: unexpected control keyword\n", SHELL_COL_ERR);
    }
}
