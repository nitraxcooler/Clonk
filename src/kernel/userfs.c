#include "kernel/userfs.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "abi/syscall.h"
#include "arch/x86_64/io.h"
#include "drivers/keyboard/keyboard.h"
#include "fs/vfs.h"
#include "kernel/heap.h"
#include "kernel/process.h"
#include "kernel/usercopy.h"
#include "kernel/vmm.h"
#include "kernel/vt.h"
#include "lib/mem.h"
#include "lib/string.h"

#define USERFS_CONSOLE_COLOR 0xFFFFFFU

typedef enum {
    USERFS_HANDLE_NONE,
    USERFS_HANDLE_FILE,
    USERFS_HANDLE_PIPE_READ,
    USERFS_HANDLE_PIPE_WRITE,
    USERFS_HANDLE_CONSOLE
} userfs_handle_kind;

typedef struct {
    vfs_file file;
    uint64_t offset;
    uint32_t directory_index;
    uint32_t references;
    char path[CLONK_FS_MAX_PATH];
} userfs_file_description;

typedef struct {
    uint8_t data[CLONK_PIPE_CAPACITY];
    uint64_t head;
    uint64_t tail;
    uint64_t count;
    size_t readers;
    size_t writers;
} userfs_pipe;

typedef struct {
    bool in_use;
    userfs_handle_kind kind;
    uint32_t flags;
    userfs_file_description *file;
    userfs_pipe *pipe;
} userfs_handle;

struct userfs_context {
    userfs_handle handles[CLONK_FS_HANDLE_LIMIT];
};

static bool short_name_valid(const char *name, size_t length) {
    size_t base_length = 0;
    size_t extension_length = 0;
    bool in_extension = false;
    if (length == 0U) return false;

    for (size_t i = 0; i < length; ++i) {
        char c = name[i];
        if (c == '.') {
            if (in_extension || base_length == 0U) return false;
            in_extension = true;
            continue;
        }
        bool allowed = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                       (c >= '0' && c <= '9') || c == '_' || c == '-' || c == '~';
        if (!allowed) return false;
        if (in_extension) {
            if (++extension_length > 3U) return false;
        } else if (++base_length > 8U) {
            return false;
        }
    }
    return base_length != 0U && (!in_extension || extension_length != 0U);
}

static bool normalize_user_path(char path[CLONK_FS_MAX_PATH]) {
    size_t length = 0;
    while (length < CLONK_FS_MAX_PATH && path[length] != '\0') ++length;
    if (length == 0U || length == CLONK_FS_MAX_PATH) {
        return false;
    }
    if (path[0] != '/') {
        if (length + 1U >= CLONK_FS_MAX_PATH) return false;
        for (size_t i = length + 1U; i > 0U; --i) path[i] = path[i - 1U];
        path[0] = '/';
        ++length;
    }

    size_t read = 1U;
    size_t write = 1U;
    while (read < length) {
        while (read < length && path[read] == '/') ++read;
        if (read == length) break;

        size_t start = read;
        while (read < length && path[read] != '/') ++read;
        size_t component_length = read - start;
        if (component_length == 1U && path[start] == '.') return false;
        if (component_length == 2U && path[start] == '.' && path[start + 1U] == '.') {
            return false;
        }
        if (component_length > 12U ||
            !short_name_valid(path + start, component_length)) {
            return false;
        }

        if (write > 1U) path[write++] = '/';
        for (size_t i = 0; i < component_length; ++i) {
            path[write++] = path[start + i];
        }
    }
    path[write] = '\0';
    return true;
}

int userfs_copy_path(uint64_t address_space, uint64_t user_path,
                     char path[CLONK_FS_MAX_PATH]) {
    if (path == NULL) return CLONK_FS_ERR_PATH;
    const uint64_t user_limit = 0x0000800000000000ULL;
    if (user_path >= user_limit) return CLONK_FS_ERR_PATH;

    for (size_t i = 0; i < CLONK_FS_MAX_PATH; ++i) {
        if ((uint64_t)i > user_limit - user_path ||
            !user_copy_from(address_space, &path[i],
                            user_path + (uint64_t)i, 1U)) {
            return CLONK_FS_ERR_PATH;
        }
        char value = path[i];
        if (value == '\0') {
            return normalize_user_path(path) ? 0 : CLONK_FS_ERR_PATH;
        }
    }
    return CLONK_FS_ERR_PATH;
}

int64_t userfs_map_vfs_error(int error) {
    switch (error) {
        case 0: return 0;
        case VFS_ERR_INVALID: return CLONK_FS_ERR_INVALID;
        case VFS_ERR_NOT_FOUND: return CLONK_FS_ERR_NOT_FOUND;
        case VFS_ERR_NOT_DIRECTORY: return CLONK_FS_ERR_NOT_DIRECTORY;
        case VFS_ERR_IS_DIRECTORY: return CLONK_FS_ERR_IS_DIRECTORY;
        case VFS_ERR_EXISTS: return CLONK_FS_ERR_EXISTS;
        case VFS_ERR_READ_ONLY: return CLONK_FS_ERR_READ_ONLY;
        case VFS_ERR_NO_MEMORY: return CLONK_FS_ERR_NO_MEMORY;
        case VFS_ERR_NO_SPACE: return CLONK_FS_ERR_NO_SPACE;
        case VFS_ERR_LIMIT: return CLONK_FS_ERR_LIMIT;
        case VFS_ERR_IO: return CLONK_FS_ERR_IO;
        case VFS_ERR_NOT_EMPTY: return CLONK_FS_ERR_NOT_EMPTY;
        default: return CLONK_FS_ERR_OPERATION;
    }
}

static userfs_handle *get_handle(userfs_context *context, uint64_t descriptor) {
    if (context == NULL || descriptor == 0U || descriptor > CLONK_FD_MAX) {
        return NULL;
    }
    userfs_handle *handle = &context->handles[descriptor - 1U];
    return handle->in_use ? handle : NULL;
}

static size_t find_free_handle(const userfs_context *context) {
    if (context == NULL) return CLONK_FS_HANDLE_LIMIT;
    for (size_t i = CLONK_FD_RESERVED; i < CLONK_FS_HANDLE_LIMIT; ++i) {
        if (!context->handles[i].in_use) return i;
    }
    return CLONK_FS_HANDLE_LIMIT;
}

static void release_file_description(userfs_file_description *description) {
    if (description == NULL) return;
    if (description->references > 0U) --description->references;
    if (description->references != 0U) return;
    vfs_close(&description->file);
    kfree(description);
}

static void release_handle(userfs_handle *handle) {
    if (handle == NULL || !handle->in_use) return;

    if (handle->kind == USERFS_HANDLE_FILE) {
        release_file_description(handle->file);
    } else if (handle->kind == USERFS_HANDLE_PIPE_READ) {
        if (handle->pipe != NULL && handle->pipe->readers > 0U) {
            --handle->pipe->readers;
        }
        if (handle->pipe != NULL &&
            handle->pipe->readers == 0U && handle->pipe->writers == 0U) {
            kfree(handle->pipe);
        }
    } else if (handle->kind == USERFS_HANDLE_PIPE_WRITE) {
        if (handle->pipe != NULL && handle->pipe->writers > 0U) {
            --handle->pipe->writers;
        }
        if (handle->pipe != NULL &&
            handle->pipe->readers == 0U && handle->pipe->writers == 0U) {
            kfree(handle->pipe);
        }
    }
    memset(handle, 0, sizeof(*handle));
}

static bool duplicate_handle(const userfs_handle *source, userfs_handle *target) {
    if (source == NULL || target == NULL || !source->in_use) return false;
    if (source->kind == USERFS_HANDLE_FILE) {
        if (source->file == NULL || source->file->references == UINT32_MAX) {
            return false;
        }
        ++source->file->references;
    } else if (source->kind == USERFS_HANDLE_PIPE_READ) {
        if (source->pipe == NULL) return false;
        ++source->pipe->readers;
    } else if (source->kind == USERFS_HANDLE_PIPE_WRITE) {
        if (source->pipe == NULL) return false;
        ++source->pipe->writers;
    }

    *target = *source;
    target->in_use = true;
    return true;
}

static void initialize_console_handle(userfs_handle *handle, uint32_t flags) {
    memset(handle, 0, sizeof(*handle));
    handle->in_use = true;
    handle->kind = USERFS_HANDLE_CONSOLE;
    handle->flags = flags;
}

userfs_context *userfs_create_context(void) {
    userfs_context *context = kmalloc(sizeof(*context));
    if (context == NULL) return NULL;
    memset(context, 0, sizeof(*context));
    initialize_console_handle(&context->handles[CLONK_FD_STDIN - 1U],
                              CLONK_FS_OPEN_READ);
    initialize_console_handle(&context->handles[CLONK_FD_STDOUT - 1U],
                              CLONK_FS_OPEN_WRITE);
    initialize_console_handle(&context->handles[CLONK_FD_STDERR - 1U],
                              CLONK_FS_OPEN_WRITE);
    return context;
}

userfs_context *userfs_inherit_context(userfs_context *parent) {
    userfs_context *context = userfs_create_context();
    if (context == NULL || parent == NULL) return context;

    for (size_t i = CLONK_FD_RESERVED; i < CLONK_FS_HANDLE_LIMIT; ++i) {
        if (!parent->handles[i].in_use) continue;
        if (!duplicate_handle(&parent->handles[i], &context->handles[i])) {
            userfs_destroy_context(context);
            return NULL;
        }
    }
    return context;
}

void userfs_destroy_context(userfs_context *context) {
    if (context == NULL) return;
    for (size_t i = 0; i < CLONK_FS_HANDLE_LIMIT; ++i) {
        release_handle(&context->handles[i]);
    }
    kfree(context);
}

static int64_t syscall_open(userfs_context *context, uint64_t address_space,
                             uint64_t user_path, uint64_t user_flags) {
    const uint32_t valid_flags = CLONK_FS_OPEN_READ | CLONK_FS_OPEN_WRITE |
                                 CLONK_FS_OPEN_CREATE | CLONK_FS_OPEN_TRUNCATE |
                                 CLONK_FS_OPEN_APPEND;
    if (user_flags > UINT32_MAX) return CLONK_FS_ERR_INVALID;
    uint32_t flags = (uint32_t)user_flags;
    if ((flags & ~valid_flags) != 0U ||
        (flags & (CLONK_FS_OPEN_READ | CLONK_FS_OPEN_WRITE)) == 0U ||
        ((flags & (CLONK_FS_OPEN_CREATE | CLONK_FS_OPEN_TRUNCATE |
                   CLONK_FS_OPEN_APPEND)) != 0U &&
         (flags & CLONK_FS_OPEN_WRITE) == 0U) ||
        ((flags & CLONK_FS_OPEN_TRUNCATE) != 0U &&
         (flags & CLONK_FS_OPEN_APPEND) != 0U)) {
        return CLONK_FS_ERR_INVALID;
    }

    char path[CLONK_FS_MAX_PATH];
    int path_rc = userfs_copy_path(address_space, user_path, path);
    if (path_rc != 0) return path_rc;
    size_t free_slot = find_free_handle(context);
    if (free_slot == CLONK_FS_HANDLE_LIMIT) return CLONK_FS_ERR_LIMIT;

    vfs_file file;
    memset(&file, 0, sizeof(file));
    int rc = vfs_open(path, &file);
    if (rc == VFS_ERR_NOT_FOUND && (flags & CLONK_FS_OPEN_CREATE) != 0U) {
        rc = vfs_create(path);
        if (rc == 0) rc = vfs_open(path, &file);
    }
    if (rc != 0) return userfs_map_vfs_error(rc);

    if (file.type != VFS_TYPE_FILE && file.type != VFS_TYPE_DIR) {
        vfs_close(&file);
        return CLONK_FS_ERR_OPERATION;
    }
    if (file.type == VFS_TYPE_DIR && (flags & CLONK_FS_OPEN_WRITE) != 0U) {
        vfs_close(&file);
        return CLONK_FS_ERR_IS_DIRECTORY;
    }
    if ((flags & CLONK_FS_OPEN_TRUNCATE) != 0U) {
        rc = vfs_truncate(&file, 0U);
        if (rc != 0) {
            vfs_close(&file);
            return userfs_map_vfs_error(rc);
        }
    }

    userfs_file_description *description = kmalloc(sizeof(*description));
    if (description == NULL) {
        vfs_close(&file);
        return CLONK_FS_ERR_NO_MEMORY;
    }
    memset(description, 0, sizeof(*description));
    description->file = file;
    description->offset = (flags & CLONK_FS_OPEN_APPEND) != 0U
                              ? file.size : 0U;
    description->directory_index = 0U;
    description->references = 1U;
    memcpy(description->path, path, strlen(path) + 1U);

    userfs_handle *handle = &context->handles[free_slot];
    memset(handle, 0, sizeof(*handle));
    handle->in_use = true;
    handle->kind = USERFS_HANDLE_FILE;
    handle->flags = flags;
    handle->file = description;
    return (int64_t)(free_slot + 1U);
}

static int64_t syscall_file_read(userfs_context *context, uint64_t address_space,
                                 uint64_t descriptor, uint64_t user_buffer,
                                 uint64_t length) {
    userfs_handle *handle = get_handle(context, descriptor);
    if (handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    if (handle->kind != USERFS_HANDLE_FILE) return CLONK_FS_ERR_OPERATION;
    if ((handle->flags & CLONK_FS_OPEN_READ) == 0U) return CLONK_FS_ERR_OPERATION;
    if (length > CLONK_FS_MAX_TRANSFER) return CLONK_FS_ERR_LIMIT;
    if (length == 0U) return 0;
    if (!vm_user_range_writable(address_space, user_buffer, length)) {
        return CLONK_FS_ERR_INVALID;
    }

    userfs_file_description *description = handle->file;
    if (description == NULL) return CLONK_FS_ERR_OPERATION;
    if (description->offset > UINT64_MAX - length) return CLONK_FS_ERR_LIMIT;

    uint8_t buffer[CLONK_FS_MAX_TRANSFER];
    uint64_t got = 0U;
    int rc = vfs_read(&description->file, description->offset, length,
                      buffer, &got);
    if (got > length) return CLONK_FS_ERR_OPERATION;
    if (got == 0U) return rc == 0 ? 0 : userfs_map_vfs_error(rc);
    if (!user_copy_to(address_space, user_buffer, buffer, (size_t)got)) {
        return CLONK_FS_ERR_INVALID;
    }
    description->offset += got;
    return (int64_t)got;
}

static int64_t syscall_file_write(userfs_context *context, uint64_t address_space,
                                  uint64_t descriptor, uint64_t user_buffer,
                                  uint64_t length) {
    userfs_handle *handle = get_handle(context, descriptor);
    if (handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    if (handle->kind != USERFS_HANDLE_FILE) return CLONK_FS_ERR_OPERATION;
    if ((handle->flags & CLONK_FS_OPEN_WRITE) == 0U) return CLONK_FS_ERR_OPERATION;
    if (length > CLONK_FS_MAX_TRANSFER) return CLONK_FS_ERR_LIMIT;
    if (length == 0U) return 0;

    userfs_file_description *description = handle->file;
    if (description == NULL) return CLONK_FS_ERR_OPERATION;
    if (description->offset > UINT32_MAX ||
        length > UINT32_MAX - description->offset) {
        return CLONK_FS_ERR_LIMIT;
    }

    uint8_t buffer[CLONK_FS_MAX_TRANSFER];
    if (!user_copy_from(address_space, buffer, user_buffer, (size_t)length)) {
        return CLONK_FS_ERR_INVALID;
    }
    uint64_t written = 0;
    int rc = vfs_write(&description->file, description->offset, length,
                       buffer, &written);
    if (written > length) return CLONK_FS_ERR_OPERATION;
    description->offset += written;
    if (rc != 0) return userfs_map_vfs_error(rc);
    return (int64_t)written;
}

static int64_t syscall_readdir(userfs_context *context, uint64_t address_space,
                                uint64_t descriptor, uint64_t user_entry) {
    userfs_handle *handle = get_handle(context, descriptor);
    if (handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    if (handle->kind != USERFS_HANDLE_FILE || handle->file == NULL ||
        handle->file->file.type != VFS_TYPE_DIR) {
        return CLONK_FS_ERR_NOT_DIRECTORY;
    }
    if (handle->file->directory_index > INT32_MAX) return CLONK_FS_ERR_LIMIT;
    if (!vm_user_range_writable(address_space, user_entry,
                                 sizeof(clonk_fs_dirent))) {
        return CLONK_FS_ERR_INVALID;
    }

    clonk_fs_dirent entry;
    memset(&entry, 0, sizeof(entry));
    uint32_t type = 0;
    int rc = vfs_readdir(handle->file->path,
                         (int)handle->file->directory_index,
                         entry.name, sizeof(entry.name), &type);
    if (rc == VFS_READDIR_EOF) return 0;
    if (rc != 0) return userfs_map_vfs_error(rc);
    entry.type = type;
    if (!user_copy_to(address_space, user_entry, &entry, sizeof(entry))) {
        return CLONK_FS_ERR_INVALID;
    }
    ++handle->file->directory_index;
    return 1;
}

static int64_t syscall_close(userfs_context *context, uint64_t descriptor) {
    userfs_handle *handle = get_handle(context, descriptor);
    if (handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    release_handle(handle);
    return 0;
}

static int64_t syscall_path_operation(uint64_t address_space, uint64_t user_path,
                                       unsigned int operation) {
    char path[CLONK_FS_MAX_PATH];
    int rc = userfs_copy_path(address_space, user_path, path);
    if (rc != 0) return rc;
    if (operation == 0U) {
        rc = vfs_unlink(path);
    } else if (operation == 1U) {
        rc = vfs_mkdir(path);
    } else {
        rc = vfs_rmdir(path);
    }
    return rc == 0 ? 0 : userfs_map_vfs_error(rc);
}

static int64_t syscall_pipe(userfs_context *context, uint64_t address_space,
                             uint64_t user_fds) {
    if (!vm_user_range_writable(address_space, user_fds,
                                 sizeof(uint64_t) * 2U)) {
        return CLONK_FS_ERR_INVALID;
    }
    size_t read_slot = find_free_handle(context);
    if (read_slot == CLONK_FS_HANDLE_LIMIT) return CLONK_FS_ERR_LIMIT;
    context->handles[read_slot].in_use = true;
    size_t write_slot = find_free_handle(context);
    if (write_slot == CLONK_FS_HANDLE_LIMIT) {
        context->handles[read_slot].in_use = false;
        return CLONK_FS_ERR_LIMIT;
    }

    userfs_pipe *pipe = kmalloc(sizeof(*pipe));
    if (pipe == NULL) {
        context->handles[read_slot].in_use = false;
        return CLONK_FS_ERR_NO_MEMORY;
    }
    memset(pipe, 0, sizeof(*pipe));
    pipe->readers = 1U;
    pipe->writers = 1U;

    userfs_handle *read_handle = &context->handles[read_slot];
    userfs_handle *write_handle = &context->handles[write_slot];
    memset(read_handle, 0, sizeof(*read_handle));
    memset(write_handle, 0, sizeof(*write_handle));
    read_handle->in_use = true;
    read_handle->kind = USERFS_HANDLE_PIPE_READ;
    read_handle->flags = CLONK_FS_OPEN_READ;
    read_handle->pipe = pipe;
    write_handle->in_use = true;
    write_handle->kind = USERFS_HANDLE_PIPE_WRITE;
    write_handle->flags = CLONK_FS_OPEN_WRITE;
    write_handle->pipe = pipe;

    const uint64_t fds[2] = {(uint64_t)(read_slot + 1U),
                             (uint64_t)(write_slot + 1U)};
    if (!user_copy_to(address_space, user_fds, fds, sizeof(fds))) {
        release_handle(read_handle);
        release_handle(write_handle);
        return CLONK_FS_ERR_INVALID;
    }
    return 0;
}

static int64_t syscall_dup2(userfs_context *context, uint64_t old_descriptor,
                             uint64_t new_descriptor) {
    userfs_handle *old_handle = get_handle(context, old_descriptor);
    if (old_handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    if (new_descriptor == 0U || new_descriptor > CLONK_FD_MAX) {
        return CLONK_FS_ERR_INVALID;
    }
    if (new_descriptor == old_descriptor) return (int64_t)new_descriptor;

    userfs_handle *new_handle = &context->handles[new_descriptor - 1U];
    release_handle(new_handle);
    if (!duplicate_handle(old_handle, new_handle)) {
        return CLONK_FS_ERR_OPERATION;
    }
    return (int64_t)new_descriptor;
}

static int64_t syscall_console_read(uint64_t address_space, uint64_t user_buffer,
                                     uint64_t length) {
    if (length == 0U) return 0;
    if (!vm_user_range_writable(address_space, user_buffer, 1U)) {
        return CLONK_FS_ERR_INVALID;
    }
    char character;
    if (!keyboard_try_read_char(process_current_tty(), &character)) return 0;
    if (!user_copy_to(address_space, user_buffer, &character, 1U)) {
        return CLONK_FS_ERR_INVALID;
    }
    return 1;
}

static int64_t syscall_console_write(uint64_t address_space, uint64_t user_buffer,
                                      uint64_t length) {
    if (length > CLONK_FS_MAX_TRANSFER) return CLONK_FS_ERR_LIMIT;
    if (length == 0U) return 0;
    uint8_t buffer[CLONK_FS_MAX_TRANSFER];
    if (!user_copy_from(address_space, buffer, user_buffer, (size_t)length)) {
        return CLONK_FS_ERR_INVALID;
    }
    uint32_t tty = process_current_tty();
    for (uint64_t i = 0U; i < length; ++i) {
        if (buffer[i] == '\b') {
            outb(0x3F8, '\b');
            vt_backspace(tty);
        } else {
            outb(0x3F8, buffer[i]);
            vt_putc(tty, (char)buffer[i], USERFS_CONSOLE_COLOR);
        }
    }
    return (int64_t)length;
}

static int64_t syscall_pipe_read(userfs_pipe *pipe, uint64_t address_space,
                                  uint64_t user_buffer, uint64_t length) {
    if (length == 0U) return 0;
    if (length > CLONK_FS_MAX_TRANSFER) return CLONK_FS_ERR_LIMIT;
    if (!vm_user_range_writable(address_space, user_buffer, length)) {
        return CLONK_FS_ERR_INVALID;
    }
    if (pipe->count == 0U) return 0;

    uint8_t buffer[CLONK_FS_MAX_TRANSFER];
    uint64_t amount = length;
    if (amount > pipe->count) amount = pipe->count;
    for (uint64_t i = 0U; i < amount; ++i) {
        buffer[i] = pipe->data[pipe->tail];
        pipe->tail = (pipe->tail + 1U) % CLONK_PIPE_CAPACITY;
        --pipe->count;
    }
    if (!user_copy_to(address_space, user_buffer, buffer, (size_t)amount)) {
        return CLONK_FS_ERR_INVALID;
    }
    return (int64_t)amount;
}

static int64_t syscall_pipe_write(userfs_pipe *pipe, uint64_t address_space,
                                   uint64_t user_buffer, uint64_t length) {
    if (length > CLONK_FS_MAX_TRANSFER) return CLONK_FS_ERR_LIMIT;
    if (length == 0U) return 0;
    if (pipe->readers == 0U) return CLONK_FS_ERR_OPERATION;
    if (length > CLONK_PIPE_CAPACITY - pipe->count) return CLONK_FS_ERR_LIMIT;
    uint8_t buffer[CLONK_FS_MAX_TRANSFER];
    if (!user_copy_from(address_space, buffer, user_buffer, (size_t)length)) {
        return CLONK_FS_ERR_INVALID;
    }
    for (uint64_t i = 0U; i < length; ++i) {
        pipe->data[pipe->head] = buffer[i];
        pipe->head = (pipe->head + 1U) % CLONK_PIPE_CAPACITY;
        ++pipe->count;
    }
    return (int64_t)length;
}

static int64_t syscall_fd_read(userfs_context *context, uint64_t address_space,
                                uint64_t descriptor, uint64_t user_buffer,
                                uint64_t length) {
    userfs_handle *handle = get_handle(context, descriptor);
    if (handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    if (handle->kind == USERFS_HANDLE_FILE) {
        return syscall_file_read(context, address_space, descriptor,
                                 user_buffer, length);
    }
    if (handle->kind == USERFS_HANDLE_PIPE_READ) {
        if (handle->pipe == NULL) return CLONK_FS_ERR_OPERATION;
        return syscall_pipe_read(handle->pipe, address_space, user_buffer, length);
    }
    if (handle->kind == USERFS_HANDLE_CONSOLE &&
        (handle->flags & CLONK_FS_OPEN_READ) != 0U) {
        return syscall_console_read(address_space, user_buffer, length);
    }
    return CLONK_FS_ERR_OPERATION;
}

static int64_t syscall_fd_write(userfs_context *context, uint64_t address_space,
                                 uint64_t descriptor, uint64_t user_buffer,
                                 uint64_t length) {
    userfs_handle *handle = get_handle(context, descriptor);
    if (handle == NULL) return CLONK_FS_ERR_BAD_HANDLE;
    if (handle->kind == USERFS_HANDLE_FILE) {
        return syscall_file_write(context, address_space, descriptor,
                                  user_buffer, length);
    }
    if (handle->kind == USERFS_HANDLE_PIPE_WRITE) {
        if (handle->pipe == NULL) return CLONK_FS_ERR_OPERATION;
        return syscall_pipe_write(handle->pipe, address_space, user_buffer, length);
    }
    if (handle->kind == USERFS_HANDLE_CONSOLE &&
        (handle->flags & CLONK_FS_OPEN_WRITE) != 0U) {
        return syscall_console_write(address_space, user_buffer, length);
    }
    return CLONK_FS_ERR_OPERATION;
}

bool userfs_handle_syscall(userfs_context *context, uint64_t number,
                            uint64_t arg1, uint64_t arg2, uint64_t arg3,
                            uint64_t address_space, int64_t *result) {
    if (context == NULL || result == NULL) return false;
    switch (number) {
        case CLONK_SYS_FS_OPEN:
            *result = syscall_open(context, address_space, arg1, arg2);
            return true;
        case CLONK_SYS_FS_READ:
            *result = syscall_file_read(context, address_space, arg1, arg2, arg3);
            return true;
        case CLONK_SYS_FS_WRITE:
            *result = syscall_file_write(context, address_space, arg1, arg2, arg3);
            return true;
        case CLONK_SYS_FS_READDIR:
            *result = syscall_readdir(context, address_space, arg1, arg2);
            return true;
        case CLONK_SYS_FS_CLOSE:
            *result = syscall_close(context, arg1);
            return true;
        case CLONK_SYS_FS_MKDIR:
            *result = syscall_path_operation(address_space, arg1, 1U);
            return true;
        case CLONK_SYS_FS_UNLINK:
            *result = syscall_path_operation(address_space, arg1, 0U);
            return true;
        case CLONK_SYS_FS_RMDIR:
            *result = syscall_path_operation(address_space, arg1, 2U);
            return true;
        case CLONK_SYS_PIPE:
            *result = syscall_pipe(context, address_space, arg1);
            return true;
        case CLONK_SYS_DUP2:
            *result = syscall_dup2(context, arg1, arg2);
            return true;
        case CLONK_SYS_READ_FD:
            *result = syscall_fd_read(context, address_space, arg1, arg2, arg3);
            return true;
        case CLONK_SYS_WRITE_FD:
            *result = syscall_fd_write(context, address_space, arg1, arg2, arg3);
            return true;
        default:
            return false;
    }
}
