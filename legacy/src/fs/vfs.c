
#include "fs/vfs.h"

#include "boot/limine.h"
#include "kernel/panic.h"
#include "lib/mem.h"
#include "lib/string.h"

static struct vfs_mount vfs_mounts[VFS_MAX_MOUNTS];
static bool vfs_ready = false;

int vfs_init(void) {
    for (int i = 0; i < VFS_MAX_MOUNTS; ++i) {
        vfs_mounts[i].in_use = 0;
        vfs_mounts[i].path = NULL;
        vfs_mounts[i].dev = NULL;
        vfs_mounts[i].fs_data = NULL;
    }
    vfs_ready = true;
    return 0;
}

int vfs_do_mount(const char *mount_point, const char *fs_name,
                 block_device *dev, struct vfs_fs_ops *ops, void *fs_data) {
    if (!vfs_ready || mount_point == NULL || ops == NULL || dev == NULL) {
        return -1;
    }

    for (int i = 0; i < VFS_MAX_MOUNTS; ++i) {
        if (vfs_mounts[i].in_use &&
            strcmp(vfs_mounts[i].path, mount_point) == 0) {
            return -1;
        }
    }

    for (int i = 0; i < VFS_MAX_MOUNTS; ++i) {
        if (!vfs_mounts[i].in_use) {
            vfs_mounts[i].path = mount_point;
            vfs_mounts[i].name = fs_name;
            vfs_mounts[i].dev = dev;
            vfs_mounts[i].ops = *ops;
            vfs_mounts[i].fs_data = fs_data;
            vfs_mounts[i].in_use = 1;
            return 0;
        }
    }
    return -1;
}

int vfs_unmount(const char *mount_point) {
    for (int i = 0; i < VFS_MAX_MOUNTS; ++i) {
        if (vfs_mounts[i].in_use &&
            strcmp(vfs_mounts[i].path, mount_point) == 0) {
            vfs_mounts[i].in_use = 0;
            vfs_mounts[i].path = NULL;
            vfs_mounts[i].dev = NULL;
            vfs_mounts[i].fs_data = NULL;
            return 0;
        }
    }
    return -1;
}

vfs_mount *vfs_find_mount(const char *path) {
    if (path == NULL) {
        return NULL;
    }

    vfs_mount *best = NULL;
    size_t best_len = 0;

    for (int i = 0; i < VFS_MAX_MOUNTS; ++i) {
        if (!vfs_mounts[i].in_use) {
            continue;
        }
        size_t mlen = strlen(vfs_mounts[i].path);

        if (strncmp(path, vfs_mounts[i].path, mlen) == 0 &&
            (mlen == 1 || path[mlen] == '\0' || path[mlen] == '/')) {
            if (mlen >= best_len) {
                best = &vfs_mounts[i];
                best_len = mlen;
            }
        }
    }
    return best;
}

static const char *vfs_relative_path(vfs_mount *mount, const char *path) {
    size_t mount_len = strlen(mount->path);
    if (mount_len == 1U) {
        return path;
    }
    return path + mount_len;
}

int vfs_open(const char *path, vfs_file *out) {
    if (path == NULL || out == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.open == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.open(m, vfs_relative_path(m, path), out);
}

void vfs_close(vfs_file *f) {
    if (f == NULL || f->mount == NULL) {
        return;
    }
    vfs_mount *m = (vfs_mount *)f->mount;
    if (m->ops.close != NULL) {
        m->ops.close(m, f);
    }
    f->mount = NULL;
    f->fs_handle = NULL;
    f->size = 0;
}

int vfs_read(vfs_file *f, uint64_t offset, uint64_t size,
             void *buf, uint64_t *got) {
    if (f == NULL || f->mount == NULL || buf == NULL || got == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = (vfs_mount *)f->mount;
    if (m->ops.read == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.read(m, f, offset, size, buf, got);
}

int vfs_write(vfs_file *f, uint64_t offset, uint64_t size,
              const void *buf, uint64_t *written) {
    if (f == NULL || f->mount == NULL || buf == NULL || written == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = (vfs_mount *)f->mount;
    if (m->ops.write == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.write(m, f, offset, size, buf, written);
}

int vfs_truncate(vfs_file *f, uint64_t size) {
    if (f == NULL || f->mount == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = (vfs_mount *)f->mount;
    if (m->ops.truncate == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.truncate(m, f, size);
}

int vfs_readdir(const char *path, int idx, char *name,
                size_t name_cap, uint32_t *type) {
    if (path == NULL || name == NULL || name_cap == 0U || type == NULL || idx < 0) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.readdir == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.readdir(m, vfs_relative_path(m, path), idx, name, name_cap, type);
}

int vfs_stat(const char *path, uint64_t *size, uint32_t *type) {
    if (path == NULL || size == NULL || type == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.stat == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.stat(m, vfs_relative_path(m, path), size, type);
}

int vfs_create(const char *path) {
    if (path == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.create == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.create(m, vfs_relative_path(m, path));
}

int vfs_unlink(const char *path) {
    if (path == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.unlink == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.unlink(m, vfs_relative_path(m, path));
}

int vfs_mkdir(const char *path) {
    if (path == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.mkdir == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.mkdir(m, vfs_relative_path(m, path));
}

int vfs_rmdir(const char *path) {
    if (path == NULL) {
        return VFS_ERR_INVALID;
    }
    vfs_mount *m = vfs_find_mount(path);
    if (m == NULL || m->ops.rmdir == NULL) {
        return VFS_ERR_OPERATION;
    }
    return m->ops.rmdir(m, vfs_relative_path(m, path));
}

/*
 * Turn an absolute path into a canonical one: collapse repeated slashes and
 * "." / ".." components without ever going above "/".  `out` is written as
 * an absolute path starting with '/'.
 */
static int vfs_normalize_absolute(const char *path, char *out, size_t cap) {
    if (path == NULL || out == NULL || cap < 2U || path[0] != '/') {
        return VFS_ERR_INVALID;
    }

    /* Component start offsets within `out`; stack depth is bounded by cap. */
    size_t starts[VFS_MAX_PATH / 2U];
    size_t depth = 0;
    size_t pos = 1;
    out[0] = '/';

    size_t i = 0;
    while (path[i] != '\0') {
        while (path[i] == '/') {
            ++i;
        }
        if (path[i] == '\0') {
            break;
        }

        size_t start = i;
        while (path[i] != '\0' && path[i] != '/') {
            ++i;
        }
        size_t len = i - start;

        if (len == 1U && path[start] == '.') {
            continue;
        }
        if (len == 2U && path[start] == '.' && path[start + 1] == '.') {
            if (depth > 0) {
                pos = starts[depth - 1];
                --depth;
                while (pos > 1 && out[pos - 1] == '/') {
                    --pos;
                }
            }
            continue;
        }

        if (len > VFS_NAME_MAX || depth >= VFS_MAX_PATH / 2U) {
            return VFS_ERR_LIMIT;
        }
        /* Need room for a separating slash (unless root) and NUL. */
        if (pos + (pos > 1 ? 1U : 0U) + len + 1U > cap) {
            return VFS_ERR_LIMIT;
        }
        if (pos > 1) {
            out[pos++] = '/';
        }
        starts[depth++] = pos;
        for (size_t j = 0; j < len; ++j) {
            out[pos++] = path[start + j];
        }
    }

    out[pos] = '\0';
    return 0;
}

int vfs_resolve_path(const char *path, const char *cwd,
                    char *out, size_t cap) {
    if (path == NULL || cwd == NULL || out == NULL || cap == 0U ||
        cwd[0] != '/') {
        return VFS_ERR_INVALID;
    }

    char absolute[VFS_MAX_PATH];

    if (path[0] == '/') {
        size_t len = strlen(path);
        if (len + 1U > sizeof(absolute)) {
            return VFS_ERR_LIMIT;
        }
        for (size_t i = 0; i <= len; ++i) {
            absolute[i] = path[i];
        }
    } else {
        size_t cwd_len = strlen(cwd);
        size_t path_len = strlen(path);
        if (path_len == 0U ||
            cwd_len + 1U + path_len + 1U > sizeof(absolute)) {
            return VFS_ERR_LIMIT;
        }
        size_t i = 0;
        for (; i < cwd_len; ++i) {
            absolute[i] = cwd[i];
        }
        absolute[i++] = '/';
        for (size_t j = 0; j <= path_len; ++j) {
            absolute[i++] = path[j];
        }
    }

    return vfs_normalize_absolute(absolute, out, cap);
}

int vfs_chdir(const char *path, const char *cwd,
              char *new_cwd, size_t cap) {
    if (new_cwd == NULL || cap == 0U) {
        return VFS_ERR_INVALID;
    }

    char resolved[VFS_MAX_PATH];
    int rc = vfs_resolve_path(path, cwd, resolved, sizeof(resolved));
    if (rc != 0) {
        return rc;
    }

    uint64_t size = 0;
    uint32_t type = 0;
    rc = vfs_stat(resolved, &size, &type);
    if (rc != 0) {
        return rc;
    }
    if (type != VFS_TYPE_DIR) {
        return VFS_ERR_NOT_DIRECTORY;
    }

    size_t len = strlen(resolved);
    if (len + 1U > cap) {
        return VFS_ERR_LIMIT;
    }
    for (size_t i = 0; i <= len; ++i) {
        new_cwd[i] = resolved[i];
    }
    return 0;
}
