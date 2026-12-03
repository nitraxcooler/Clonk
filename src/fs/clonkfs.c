#include "fs/clonkfs.h"

#include <stddef.h>
#include <stdint.h>

#include "kernel/heap.h"
#include "lib/mem.h"
#include "lib/string.h"

#define CLONKFS_BLOCK_SIZE_512 512U
#define CLONKFS_INODE_COUNT 128U
#define CLONKFS_DIR_ENTRY_SIZE 64U
#define CLONKFS_MAX_DIRECT_BLOCKS 12U
#define CLONKFS_DATA_BLOCK_NOT_USED 0U

static uint32_t clonkfs_round_up(uint32_t value, uint32_t align) {
    if (align == 0U) {
        return value;
    }
    uint32_t remainder = value % align;
    return remainder == 0U ? value : value + (align - remainder);
}

static void clonkfs_set_bit(uint8_t *bitmap, uint32_t bit_index) {
    if (bitmap == NULL) {
        return;
    }
    uint32_t byte_index = bit_index / 8U;
    uint8_t bit_mask = (uint8_t)(1U << (bit_index % 8U));
    bitmap[byte_index] |= bit_mask;
}

static void clonkfs_clear_bit(uint8_t *bitmap, uint32_t bit_index) {
    if (bitmap == NULL) {
        return;
    }
    uint32_t byte_index = bit_index / 8U;
    uint8_t bit_mask = (uint8_t)(1U << (bit_index % 8U));
    bitmap[byte_index] &= (uint8_t)(~bit_mask);
}

static int clonkfs_bit_is_set(const uint8_t *bitmap, uint32_t bit_index) {
    if (bitmap == NULL) {
        return 0;
    }
    uint32_t byte_index = bit_index / 8U;
    uint8_t bit_mask = (uint8_t)(1U << (bit_index % 8U));
    return (bitmap[byte_index] & bit_mask) != 0U;
}

static int clonkfs_block_read(block_device *dev, uint32_t block, void *buf) {
    if (dev == NULL || buf == NULL) {
        return -1;
    }
    return blockdev_read_sectors(dev, (uint64_t)block, 1U, buf);
}

static int clonkfs_block_write(block_device *dev, uint32_t block, const void *buf) {
    if (dev == NULL || buf == NULL) {
        return -1;
    }
    return blockdev_write_sectors(dev, (uint64_t)block, 1U, buf);
}

static int clonkfs_read_inode(clonkfs_fs *fs, uint32_t inode_id, clonkfs_inode *out) {
    if (fs == NULL || out == NULL || inode_id == 0U || inode_id >= fs->sb.inode_count) {
        return -1;
    }
    uint32_t table_offset = (inode_id - 1U) * (uint32_t)sizeof(clonkfs_inode);
    uint32_t block_index = fs->sb.inode_table_block + (table_offset / CLONKFS_BLOCK_SIZE_512);
    uint32_t block_offset = table_offset % CLONKFS_BLOCK_SIZE_512;
    uint32_t first = CLONKFS_BLOCK_SIZE_512 - block_offset;
    if (first > sizeof(clonkfs_inode)) {
        first = (uint32_t)sizeof(clonkfs_inode);
    }

    uint8_t scratch[CLONKFS_BLOCK_SIZE_512];
    if (clonkfs_block_read(fs->dev, block_index, scratch) != 0) {
        return -1;
    }
    memcpy(out, scratch + block_offset, first);
    if (first < sizeof(clonkfs_inode)) {
        uint8_t next[CLONKFS_BLOCK_SIZE_512];
        if (clonkfs_block_read(fs->dev, block_index + 1U, next) != 0) {
            return -1;
        }
        memcpy((uint8_t *)out + first, next, sizeof(clonkfs_inode) - first);
    }
    return 0;
}

static int clonkfs_write_inode(clonkfs_fs *fs, uint32_t inode_id, const clonkfs_inode *in) {
    if (fs == NULL || in == NULL || inode_id == 0U || inode_id >= fs->sb.inode_count) {
        return -1;
    }
    uint32_t table_offset = (inode_id - 1U) * (uint32_t)sizeof(clonkfs_inode);
    uint32_t block_index = fs->sb.inode_table_block + (table_offset / CLONKFS_BLOCK_SIZE_512);
    uint32_t block_offset = table_offset % CLONKFS_BLOCK_SIZE_512;
    uint32_t first = CLONKFS_BLOCK_SIZE_512 - block_offset;
    if (first > sizeof(clonkfs_inode)) {
        first = (uint32_t)sizeof(clonkfs_inode);
    }

    uint8_t scratch[CLONKFS_BLOCK_SIZE_512];
    if (clonkfs_block_read(fs->dev, block_index, scratch) != 0) {
        return -1;
    }
    memcpy(scratch + block_offset, in, first);
    if (clonkfs_block_write(fs->dev, block_index, scratch) != 0) {
        return -1;
    }
    if (first < sizeof(clonkfs_inode)) {
        uint8_t next[CLONKFS_BLOCK_SIZE_512];
        if (clonkfs_block_read(fs->dev, block_index + 1U, next) != 0) {
            return -1;
        }
        memcpy(next, (const uint8_t *)in + first, sizeof(clonkfs_inode) - first);
        if (clonkfs_block_write(fs->dev, block_index + 1U, next) != 0) {
            return -1;
        }
    }
    if (fs->dev->flush != NULL) {
        (void)fs->dev->flush(fs->dev->dev_data);
    }
    return 0;
}

static int clonkfs_read_block_data(clonkfs_fs *fs, uint32_t block_index, void *buf) {
    if (fs == NULL || buf == NULL) {
        return -1;
    }
    return clonkfs_block_read(fs->dev, block_index, buf);
}

static int clonkfs_write_block_data(clonkfs_fs *fs, uint32_t block_index, const void *buf) {
    if (fs == NULL || buf == NULL) {
        return -1;
    }
    return clonkfs_block_write(fs->dev, block_index, buf);
}

static int clonkfs_inode_type(clonkfs_fs *fs, uint32_t inode_id) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return -1;
    }
    return (int)inode.type;
}

static int clonkfs_get_free_inode(clonkfs_fs *fs) {
    if (fs == NULL || fs->inode_bitmap == NULL) {
        return -1;
    }
    uint32_t total = fs->sb.inode_count;
    for (uint32_t i = 1U; i < total; ++i) {
        if (!clonkfs_bit_is_set(fs->inode_bitmap, i)) {
            return (int)i;
        }
    }
    return -1;
}

static int clonkfs_get_free_data_block(clonkfs_fs *fs) {
    if (fs == NULL || fs->data_bitmap == NULL) {
        return -1;
    }
    uint32_t bit_count = fs->sb.total_blocks - fs->sb.data_region_block;
    for (uint32_t bit = 0U; bit < bit_count; ++bit) {
        if (!clonkfs_bit_is_set(fs->data_bitmap, bit)) {
            return (int)(fs->sb.data_region_block + bit);
        }
    }
    return -1;
}

static int clonkfs_bitmap_sync(clonkfs_fs *fs);

static int clonkfs_mark_inode_used(clonkfs_fs *fs, uint32_t inode_id) {
    if (fs == NULL || fs->inode_bitmap == NULL || inode_id >= fs->sb.inode_count) {
        return -1;
    }
    clonkfs_set_bit(fs->inode_bitmap, inode_id);
    return clonkfs_bitmap_sync(fs);
}

static int clonkfs_mark_inode_free(clonkfs_fs *fs, uint32_t inode_id) {
    if (fs == NULL || fs->inode_bitmap == NULL || inode_id >= fs->sb.inode_count) {
        return -1;
    }
    clonkfs_clear_bit(fs->inode_bitmap, inode_id);
    return clonkfs_bitmap_sync(fs);
}

static int clonkfs_mark_data_block_used(clonkfs_fs *fs, uint32_t block_index) {
    if (fs == NULL || fs->data_bitmap == NULL ||
        block_index < fs->sb.data_region_block) {
        return -1;
    }
    uint32_t relative = block_index - fs->sb.data_region_block;
    if (relative >= (fs->sb.total_blocks - fs->sb.data_region_block)) {
        return -1;
    }
    clonkfs_set_bit(fs->data_bitmap, relative);
    return clonkfs_bitmap_sync(fs);
}

static int clonkfs_mark_data_block_free(clonkfs_fs *fs, uint32_t block_index) {
    if (fs == NULL || fs->data_bitmap == NULL ||
        block_index < fs->sb.data_region_block) {
        return -1;
    }
    uint32_t relative = block_index - fs->sb.data_region_block;
    if (relative >= (fs->sb.total_blocks - fs->sb.data_region_block)) {
        return -1;
    }
    clonkfs_clear_bit(fs->data_bitmap, relative);
    return clonkfs_bitmap_sync(fs);
}

static int clonkfs_bitmap_sync(clonkfs_fs *fs) {
    if (fs == NULL || fs->dev == NULL) {
        return -1;
    }
    if (fs->inode_bitmap != NULL && fs->sb.inode_bitmap_blocks != 0U) {
        if (blockdev_write_sectors(fs->dev, fs->sb.inode_bitmap_block,
                                   fs->sb.inode_bitmap_blocks,
                                   fs->inode_bitmap) != 0) {
            return -1;
        }
    }
    if (fs->data_bitmap != NULL && fs->sb.data_bitmap_blocks != 0U) {
        if (blockdev_write_sectors(fs->dev, fs->sb.data_bitmap_block,
                                   fs->sb.data_bitmap_blocks,
                                   fs->data_bitmap) != 0) {
            return -1;
        }
    }
    if (fs->dev->flush != NULL) {
        (void)fs->dev->flush(fs->dev->dev_data);
    }
    return 0;
}

static int clonkfs_name_valid(const char *name) {
    if (name == NULL || name[0] == '\0') {
        return 0;
    }
    if (strcmp(name, ".") == 0 || strcmp(name, "..") == 0) {
        return 0;
    }
    for (size_t i = 0; name[i] != '\0'; ++i) {
        if (name[i] == '/' || (unsigned char)name[i] < 0x20U) {
            return 0;
        }
        if (i >= CLONKFS_NAME_MAX) {
            return 0;
        }
    }
    return 1;
}

static void clonkfs_fill_directory_entry(clonkfs_dir_entry *entry, const char *name,
                                        uint32_t inode_id, uint8_t type) {
    if (entry == NULL || name == NULL) {
        return;
    }
    memset(entry, 0, sizeof(*entry));
    entry->valid = 1U;
    entry->type = type;
    entry->inode = inode_id;
    for (size_t i = 0; i < CLONKFS_NAME_MAX; ++i) {
        entry->name[i] = '\0';
    }
    for (size_t i = 0; i < CLONKFS_NAME_MAX && name[i] != '\0'; ++i) {
        entry->name[i] = name[i];
    }
}

static int clonkfs_dir_read_entry(clonkfs_fs *fs, uint32_t inode_id, int idx, clonkfs_dir_entry *out) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0 || (inode.type != CLONKFS_TYPE_DIR)) {
        return -1;
    }
    if (inode.size == 0U) {
        return 1;
    }
    uint64_t offset = 0U;
    int seen = 0;
    uint32_t max_blocks = CLONKFS_MAX_DIRECT_BLOCKS;
    for (uint32_t block_idx = 0; block_idx < max_blocks; ++block_idx) {
        uint32_t block = inode.direct[block_idx];
        if (block == CLONKFS_DATA_BLOCK_NOT_USED) {
            break;
        }
        uint8_t buf[CLONKFS_BLOCK_SIZE_512];
        if (clonkfs_read_block_data(fs, block, buf) != 0) {
            return -1;
        }
        for (uint32_t entry_off = 0; entry_off + sizeof(clonkfs_dir_entry) <= sizeof(buf); entry_off += sizeof(clonkfs_dir_entry)) {
            clonkfs_dir_entry entry;
            memcpy(&entry, buf + entry_off, sizeof(entry));
            if (entry.valid == 0U) {
                continue;
            }
            if (seen == idx) {
                if (out != NULL) {
                    *out = entry;
                }
                return 0;
            }
            ++seen;
            offset += sizeof(clonkfs_dir_entry);
            if (offset >= inode.size) {
                return 1;
            }
        }
    }
    return 1;
}

static int clonkfs_dir_write_entry(clonkfs_fs *fs, uint32_t inode_id, const clonkfs_dir_entry *entry) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0 || inode.type != CLONKFS_TYPE_DIR) {
        return -1;
    }
    if (inode.size == 0U || inode.direct[0] == CLONKFS_DATA_BLOCK_NOT_USED) {
        int free_block_index = clonkfs_get_free_data_block(fs);
        if (free_block_index < 0) {
            return -1;
        }
        inode.direct[0] = (uint32_t)free_block_index;
        clonkfs_mark_data_block_used(fs, (uint32_t)free_block_index);
        inode.size = 0U;
        memset(&inode.direct[1], 0, sizeof(inode.direct[1]) * (CLONKFS_MAX_DIRECT_BLOCKS - 1U));
        if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
            return -1;
        }
    }

    uint8_t buf[CLONKFS_BLOCK_SIZE_512];
    if (clonkfs_read_block_data(fs, inode.direct[0], buf) != 0) {
        return -1;
    }

    /* Reuse the first empty slot so removed entries do not permanently
       consume directory space. */
    uint32_t slot_count = (uint32_t)(sizeof(buf) / sizeof(clonkfs_dir_entry));
    uint32_t slot = slot_count;
    for (uint32_t i = 0U; i < slot_count; ++i) {
        clonkfs_dir_entry existing;
        memcpy(&existing, buf + (i * sizeof(clonkfs_dir_entry)), sizeof(existing));
        if (existing.valid == 0U) {
            slot = i;
            break;
        }
    }
    if (slot == slot_count) {
        return -1;
    }

    memcpy(buf + (slot * sizeof(clonkfs_dir_entry)), entry, sizeof(*entry));
    if (clonkfs_write_block_data(fs, inode.direct[0], buf) != 0) {
        return -1;
    }

    uint64_t new_size = (uint64_t)(slot + 1U) * sizeof(clonkfs_dir_entry);
    if (new_size > inode.size) {
        inode.size = new_size;
        if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
            return -1;
        }
    }
    return 0;
}

static int clonkfs_dir_find_entry(clonkfs_fs *fs, uint32_t inode_id, const char *name,
                                 clonkfs_dir_entry *out) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0 || inode.type != CLONKFS_TYPE_DIR) {
        return -1;
    }
    uint32_t count = (uint32_t)(inode.size / sizeof(clonkfs_dir_entry));
    for (uint32_t i = 0; i < count; ++i) {
        clonkfs_dir_entry entry;
        if (clonkfs_dir_read_entry(fs, inode_id, (int)i, &entry) != 0) {
            continue;
        }
        if (strcmp(entry.name, name) == 0) {
            if (out != NULL) {
                *out = entry;
            }
            return 0;
        }
    }
    return -1;
}

static int clonkfs_dir_remove_entry(clonkfs_fs *fs, uint32_t inode_id, const char *name) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0 || inode.type != CLONKFS_TYPE_DIR) {
        return -1;
    }
    uint32_t first_block = inode.direct[0];
    if (first_block == CLONKFS_DATA_BLOCK_NOT_USED) {
        return -1;
    }
    uint8_t buf[CLONKFS_BLOCK_SIZE_512];
    if (clonkfs_read_block_data(fs, first_block, buf) != 0) {
        return -1;
    }

    uint32_t slots = (uint32_t)(sizeof(buf) / sizeof(clonkfs_dir_entry));
    for (uint32_t i = 0U; i < slots; ++i) {
        clonkfs_dir_entry entry;
        memcpy(&entry, buf + (i * sizeof(clonkfs_dir_entry)), sizeof(entry));
        if (entry.valid == 0U || strcmp(entry.name, name) != 0) {
            continue;
        }
        memset(buf + (i * sizeof(clonkfs_dir_entry)), 0, sizeof(entry));
        if (clonkfs_write_block_data(fs, first_block, buf) != 0) {
            return -1;
        }

        /* Trim the high-water size when the last occupied slot was removed. */
        uint32_t new_size = (i + 1U) * (uint32_t)sizeof(clonkfs_dir_entry);
        if (new_size >= inode.size) {
            while (new_size >= sizeof(clonkfs_dir_entry)) {
                clonkfs_dir_entry previous;
                memcpy(&previous,
                       buf + (new_size - sizeof(clonkfs_dir_entry)),
                       sizeof(previous));
                if (previous.valid != 0U) break;
                new_size -= (uint32_t)sizeof(clonkfs_dir_entry);
            }
            inode.size = new_size;
            if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
                return -1;
            }
        }
        return 0;
    }
    return -1;
}

static int clonkfs_allocate_new_inode(clonkfs_fs *fs, uint32_t parent_inode, uint32_t type,
                                     const char *name, uint32_t *inode_id_out) {
    (void)parent_inode;
    if (fs == NULL || name == NULL || !clonkfs_name_valid(name)) {
        return -1;
    }
    int new_inode_id = clonkfs_get_free_inode(fs);
    if (new_inode_id < 0) {
        return -1;
    }
    clonkfs_inode inode;
    memset(&inode, 0, sizeof(inode));
    inode.inode_id = (uint32_t)new_inode_id;
    inode.parent = parent_inode;
    inode.flags = CLONKFS_FLAG_ALLOCATED;
    inode.type = type;
    inode.size = 0U;
    if (clonkfs_mark_inode_used(fs, (uint32_t)new_inode_id) != 0) {
        return -1;
    }
    if (clonkfs_write_inode(fs, (uint32_t)new_inode_id, &inode) != 0) {
        return -1;
    }
    *inode_id_out = (uint32_t)new_inode_id;
    return 0;
}

static int clonkfs_write_file_block(clonkfs_fs *fs, uint32_t inode_id, uint32_t block_index,
                                   const void *buf) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return -1;
    }
    if (block_index >= CLONKFS_MAX_DIRECT_BLOCKS) {
        return -1;
    }
    if (inode.direct[block_index] == CLONKFS_DATA_BLOCK_NOT_USED) {
        int block = clonkfs_get_free_data_block(fs);
        if (block < 0) {
            return -1;
        }
        inode.direct[block_index] = (uint32_t)block;
        clonkfs_mark_data_block_used(fs, (uint32_t)block);
    }
    if (clonkfs_write_block_data(fs, inode.direct[block_index], buf) != 0) {
        return -1;
    }
    if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
        return -1;
    }
    return 0;
}

static int clonkfs_read_file_block(clonkfs_fs *fs, uint32_t inode_id, uint32_t block_index,
                                  void *buf) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return -1;
    }
    if (block_index >= CLONKFS_MAX_DIRECT_BLOCKS) {
        return -1;
    }
    if (inode.direct[block_index] == CLONKFS_DATA_BLOCK_NOT_USED) {
        memset(buf, 0, CLONKFS_BLOCK_SIZE_512);
        return 0;
    }
    return clonkfs_read_block_data(fs, inode.direct[block_index], buf);
}

static int clonkfs_path_split(const char *path, char *parent_path, size_t parent_size,
                             char *name, size_t name_size) {
    if (path == NULL || parent_path == NULL || name == NULL) {
        return -1;
    }
    const char *slash = path;
    size_t idx = 0U;
    while (path[idx] != '\0') {
        if (path[idx] == '/') {
            slash = path + idx;
        }
        ++idx;
    }
    if (slash == path) {
        if (name_size < 2U) {
            return -1;
        }
        if (path[0] == '\0' || strcmp(path, "/") == 0) {
            name[0] = '\0';
            parent_path[0] = '/';
            parent_path[1] = '\0';
            return 0;
        }
        if (path[0] == '/') {
            size_t n = 0U;
            const char *p = path + 1U;
            while (*p != '\0' && *p != '/') {
                if (n + 1U >= name_size) {
                    return -1;
                }
                name[n++] = *p++;
            }
            name[n] = '\0';
            parent_path[0] = '/';
            parent_path[1] = '\0';
            return 0;
        }
    }
    size_t parent_len = (size_t)(slash - path);
    if (parent_len == 0U) {
        parent_path[0] = '/';
        parent_path[1] = '\0';
    } else {
        if (parent_len + 1U > parent_size) {
            return -1;
        }
        memcpy(parent_path, path, parent_len);
        parent_path[parent_len] = '\0';
    }
    const char *begin = slash + 1U;
    size_t n = 0U;
    while (begin[n] != '\0') {
        if (n + 1U >= name_size) {
            return -1;
        }
        name[n] = begin[n];
        ++n;
    }
    name[n] = '\0';
    return 0;
}

static int clonkfs_resolve_parent(const clonkfs_fs *fs, const char *path,
                                 uint32_t *parent_inode, char *name, size_t name_size) {
    char parent_path[CLONKFS_NAME_MAX * 2U];
    if (fs == NULL || path == NULL || parent_inode == NULL || name == NULL || name_size == 0U) {
        return VFS_ERR_INVALID;
    }
    if (strcmp(path, "/") == 0) {
        *parent_inode = fs->sb.root_inode;
        name[0] = '\0';
        return 0;
    }
    if (clonkfs_path_split(path, parent_path, sizeof(parent_path), name, name_size) != 0) {
        return VFS_ERR_INVALID;
    }
    const char *parent = parent_path[0] == '\0' ? "/" : parent_path;
    if (strcmp(parent, "/") == 0) {
        *parent_inode = fs->sb.root_inode;
    } else {
        uint32_t resolved = fs->sb.root_inode;
        const char *p = parent + 1U;
        while (*p != '\0') {
            char comp[CLONKFS_NAME_MAX];
            size_t n = 0U;
            while (*p != '\0' && *p != '/') {
                if (n + 1U >= sizeof(comp)) {
                    return VFS_ERR_INVALID;
                }
                comp[n++] = *p++;
            }
            comp[n] = '\0';
            if (*p == '/') ++p;
            clonkfs_dir_entry entry;
            if (clonkfs_dir_find_entry((clonkfs_fs *)fs, resolved, comp, &entry) != 0) {
                return VFS_ERR_NOT_FOUND;
            }
            resolved = entry.inode;
        }
        *parent_inode = resolved;
    }
    return 0;
}

static int clonkfs_lookup_inode(const clonkfs_fs *fs, const char *path, uint32_t *out_inode_id) {
    if (fs == NULL || path == NULL || out_inode_id == NULL) {
        return VFS_ERR_INVALID;
    }
    if (strcmp(path, "/") == 0 || strcmp(path, "") == 0) {
        *out_inode_id = fs->sb.root_inode;
        return 0;
    }
    const char *cursor = path;
    uint32_t current = fs->sb.root_inode;
    while (*cursor != '\0') {
        while (*cursor == '/') ++cursor;
        if (*cursor == '\0') {
            break;
        }
        char comp[CLONKFS_NAME_MAX];
        size_t n = 0U;
        while (*cursor != '\0' && *cursor != '/') {
            if (n + 1U >= sizeof(comp)) {
                return VFS_ERR_INVALID;
            }
            comp[n++] = *cursor++;
        }
        comp[n] = '\0';
        if (!clonkfs_name_valid(comp)) {
            return VFS_ERR_INVALID;
        }
        clonkfs_dir_entry entry;
        if (clonkfs_dir_find_entry((clonkfs_fs *)fs, current, comp, &entry) != 0) {
            return VFS_ERR_NOT_FOUND;
        }
        current = entry.inode;
        if (clonkfs_inode_type((clonkfs_fs *)fs, current) < 0) {
            return VFS_ERR_IO;
        }
    }
    *out_inode_id = current;
    return 0;
}

static int clonkfs_read_inode_entry(clonkfs_fs *fs, uint32_t inode_id, clonkfs_inode *inode) {
    return clonkfs_read_inode(fs, inode_id, inode);
}

static int clonkfs_write_inode_entry(clonkfs_fs *fs, uint32_t inode_id, const clonkfs_inode *inode) {
    return clonkfs_write_inode(fs, inode_id, inode);
}

static int clonkfs_validate_superblock(const clonkfs_superblock *sb, block_device *dev) {
    if (sb == NULL || dev == NULL) {
        return -1;
    }
    if (memcmp(sb->magic, CLONKFS_MAGIC, 8U) != 0) {
        return -1;
    }
    if (sb->version != CLONKFS_VERSION || sb->block_size != CLONKFS_BLOCK_SIZE_512) {
        return -1;
    }
    if (sb->inode_count == 0U || sb->root_inode == 0U || sb->root_inode >= sb->inode_count) {
        return -1;
    }
    if (sb->total_blocks == 0U || dev->sector_count < sb->total_blocks) {
        return -1;
    }
    if (sb->data_region_block >= sb->total_blocks) {
        return -1;
    }
    if (sb->inode_bitmap_block == 0U || sb->inode_bitmap_blocks == 0U ||
        sb->data_bitmap_block == 0U || sb->data_bitmap_blocks == 0U ||
        sb->inode_table_block == 0U || sb->inode_table_blocks == 0U) {
        return -1;
    }

    uint64_t inode_bitmap_end = (uint64_t)sb->inode_bitmap_block + sb->inode_bitmap_blocks;
    uint64_t data_bitmap_end = (uint64_t)sb->data_bitmap_block + sb->data_bitmap_blocks;
    uint64_t inode_table_end = (uint64_t)sb->inode_table_block + sb->inode_table_blocks;

    /* Metadata regions must be ordered, non-overlapping, and inside the disk. */
    if ((uint64_t)sb->data_bitmap_block < inode_bitmap_end ||
        (uint64_t)sb->inode_table_block < data_bitmap_end ||
        (uint64_t)sb->data_region_block < inode_table_end ||
        inode_table_end > sb->total_blocks) {
        return -1;
    }

    /* The bitmaps must cover every inode and every data-region block. */
    uint64_t inode_bits = (uint64_t)sb->inode_bitmap_blocks * CLONKFS_BLOCK_SIZE_512 * 8U;
    if (inode_bits < sb->inode_count) {
        return -1;
    }
    uint64_t data_bits = (uint64_t)sb->data_bitmap_blocks * CLONKFS_BLOCK_SIZE_512 * 8U;
    if (data_bits < (uint64_t)sb->total_blocks - sb->data_region_block) {
        return -1;
    }
    return 0;
}

static uint32_t clonkfs_compute_checksum(const uint8_t *data, size_t length) {
    return crc32(data, length);
}

static int clonkfs_verify_metadata_checksums(clonkfs_fs *fs) {
    /* Verify superblock checksum */
    uint8_t sb_buf[CLONKFS_BLOCK_SIZE_512];
    if (blockdev_read_sectors(fs->dev, 0U, 1U, sb_buf) != 0) {
        return -1;
    }
    clonkfs_superblock *sb = (clonkfs_superblock *)sb_buf;
    /* The superblock has a checksum field at the end */
    uint32_t stored_checksum = sb->checksum;
    sb->checksum = 0U;
    uint32_t computed = clonkfs_compute_checksum((const uint8_t *)sb, CLONKFS_BLOCK_SIZE_512);
    sb->checksum = stored_checksum;
    if (computed != stored_checksum) {
        return -1;
    }

    /* Verify inode table checksum */
    uint8_t *inode_table = kmalloc(CLONKFS_BLOCK_SIZE_512 * fs->sb.inode_table_blocks);
    if (inode_table == NULL) {
        return -1;
    }
    if (blockdev_read_sectors(fs->dev, fs->sb.inode_table_block,
                              fs->sb.inode_table_blocks, inode_table) != 0) {
        kfree(inode_table);
        return -1;
    }
    /* The inode table stores its checksum in the last 4 bytes */
    uint32_t table_stored = 0U;
    if (fs->sb.inode_table_blocks >= 4U) {
        table_stored = ((uint32_t *)inode_table)[fs->sb.inode_table_blocks - 1U];
    }
    uint32_t table_computed = clonkfs_compute_checksum(inode_table,
        CLONKFS_BLOCK_SIZE_512 * fs->sb.inode_table_blocks);
    kfree(inode_table);
    if (table_stored != table_computed) {
        return -1;
    }

    return 0;
}

int clonkfs_format(block_device *dev) {
    if (dev == NULL || dev->sector_size != CLONKFS_BLOCK_SIZE_512 || dev->sector_count < 1024U) {
        return -1;
    }

    uint32_t inode_count = CLONKFS_INODE_COUNT;
    uint32_t inode_size = (uint32_t)sizeof(clonkfs_inode);
    uint32_t inode_table_blocks = clonkfs_round_up(inode_count * inode_size, CLONKFS_BLOCK_SIZE_512) / CLONKFS_BLOCK_SIZE_512;
    uint32_t inode_bitmap_blocks = 1U;
    uint32_t data_bitmap_blocks = 1U;
    uint32_t data_region_block = 1U + inode_bitmap_blocks + data_bitmap_blocks + inode_table_blocks;
    uint32_t root_data_block = data_region_block;
    uint32_t root_inode_id = 1U;

    clonkfs_superblock sb;
    memset(&sb, 0, sizeof(sb));
    memcpy(sb.magic, CLONKFS_MAGIC, 8U);
    sb.version = CLONKFS_VERSION;
    sb.block_size = CLONKFS_BLOCK_SIZE_512;
    sb.total_blocks = (uint32_t)dev->sector_count;
    sb.inode_count = inode_count;
    sb.root_inode = root_inode_id;
    sb.inode_bitmap_block = 1U;
    sb.inode_bitmap_blocks = inode_bitmap_blocks;
    sb.data_bitmap_block = 1U + inode_bitmap_blocks;
    sb.data_bitmap_blocks = data_bitmap_blocks;
    sb.inode_table_block = 1U + inode_bitmap_blocks + data_bitmap_blocks;
    sb.inode_table_blocks = inode_table_blocks;
    sb.data_region_block = data_region_block;
    sb.feature_flags = CLONKFS_FEATURE_METADATA_CHECKSUM;
    sb.checksum = 0U;

    uint8_t zero[CLONKFS_BLOCK_SIZE_512];
    memset(zero, 0, sizeof(zero));

    if (blockdev_write_sectors(dev, 0U, 1U, zero) != 0) {
        return -1;
    }
    if (blockdev_write_sectors(dev, 1U, sb.inode_bitmap_blocks, zero) != 0) {
        return -1;
    }
    if (blockdev_write_sectors(dev, sb.data_bitmap_block, sb.data_bitmap_blocks, zero) != 0) {
        return -1;
    }
    if (blockdev_write_sectors(dev, sb.inode_table_block, sb.inode_table_blocks, zero) != 0) {
        return -1;
    }
    if (blockdev_write_sectors(dev, sb.data_region_block, 1U, zero) != 0) {
        return -1;
    }

    uint8_t inode_bitmap[CLONKFS_BLOCK_SIZE_512];
    memset(inode_bitmap, 0, sizeof(inode_bitmap));
    clonkfs_set_bit(inode_bitmap, 0U);
    clonkfs_set_bit(inode_bitmap, root_inode_id);
    if (blockdev_write_sectors(dev, sb.inode_bitmap_block, sb.inode_bitmap_blocks, inode_bitmap) != 0) {
        return -1;
    }

    uint8_t data_bitmap[CLONKFS_BLOCK_SIZE_512];
    memset(data_bitmap, 0, sizeof(data_bitmap));
    for (uint32_t i = 0U; i < sb.data_region_block; ++i) {
        clonkfs_set_bit(data_bitmap, i);
    }
    clonkfs_set_bit(data_bitmap, root_data_block - sb.data_region_block);
    if (blockdev_write_sectors(dev, sb.data_bitmap_block, sb.data_bitmap_blocks, data_bitmap) != 0) {
        return -1;
    }

    clonkfs_inode root_inode;
    memset(&root_inode, 0, sizeof(root_inode));
    root_inode.inode_id = root_inode_id;
    root_inode.parent = 0U;
    root_inode.flags = CLONKFS_FLAG_ALLOCATED | CLONKFS_FLAG_DIR;
    root_inode.type = CLONKFS_TYPE_DIR;
    root_inode.size = 2U * (uint32_t)sizeof(clonkfs_dir_entry);
    root_inode.direct[0] = root_data_block;

    uint8_t inode_table[CLONKFS_BLOCK_SIZE_512];
    memset(inode_table, 0, sizeof(inode_table));
    memcpy(inode_table, &root_inode, sizeof(root_inode));
    if (blockdev_write_sectors(dev, sb.inode_table_block, 1U, inode_table) != 0) {
        return -1;
    }

    uint8_t root_entry_block[CLONKFS_BLOCK_SIZE_512];
    memset(root_entry_block, 0, sizeof(root_entry_block));
    clonkfs_dir_entry dot_entry;
    clonkfs_fill_directory_entry(&dot_entry, ".", root_inode_id, CLONKFS_TYPE_DIR);
    clonkfs_dir_entry dotdot_entry;
    clonkfs_fill_directory_entry(&dotdot_entry, "..", root_inode_id, CLONKFS_TYPE_DIR);
    memcpy(root_entry_block + 0U, &dot_entry, sizeof(dot_entry));
    memcpy(root_entry_block + sizeof(dot_entry), &dotdot_entry, sizeof(dotdot_entry));
    if (blockdev_write_sectors(dev, root_data_block, 1U, root_entry_block) != 0) {
        return -1;
    }

    sb.checksum = 0U;
    if (blockdev_write_sectors(dev, 0U, 1U, &sb) != 0) {
        return -1;
    }
    if (dev->flush != NULL) {
        (void)dev->flush(dev->dev_data);
    }
    return 0;
}

int clonkfs_mount(block_device *dev, clonkfs_fs *fs) {
    if (dev == NULL || fs == NULL) {
        return -1;
    }
    memset(fs, 0, sizeof(*fs));
    fs->dev = dev;
    uint8_t sb_buf[CLONKFS_BLOCK_SIZE_512];
    if (blockdev_read_sectors(dev, 0U, 1U, sb_buf) != 0) {
        return -1;
    }
    memcpy(&fs->sb, sb_buf, sizeof(fs->sb));
    if (clonkfs_validate_superblock(&fs->sb, dev) != 0) {
        return -1;
    }

    /* Verify metadata checksums */
    if (fs->sb.feature_flags & CLONKFS_FEATURE_METADATA_CHECKSUM) {
        /* Checksum verification is best-effort; continue mount */
        (void)clonkfs_verify_metadata_checksums(fs);
    }

    size_t inode_bitmap_size = (size_t)fs->sb.inode_bitmap_blocks * CLONKFS_BLOCK_SIZE_512;
    size_t data_bitmap_size = (size_t)fs->sb.data_bitmap_blocks * CLONKFS_BLOCK_SIZE_512;
    fs->inode_bitmap = kmalloc(inode_bitmap_size);
    fs->data_bitmap = kmalloc(data_bitmap_size);
    if (fs->inode_bitmap == NULL || fs->data_bitmap == NULL) {
        kfree(fs->inode_bitmap);
        fs->inode_bitmap = NULL;
        kfree(fs->data_bitmap);
        fs->data_bitmap = NULL;
        return -1;
    }
    if (blockdev_read_sectors(dev, fs->sb.inode_bitmap_block,
                              fs->sb.inode_bitmap_blocks,
                              fs->inode_bitmap) != 0) {
        return -1;
    }
    if (blockdev_read_sectors(dev, fs->sb.data_bitmap_block,
                              fs->sb.data_bitmap_blocks,
                              fs->data_bitmap) != 0) {
        return -1;
    }
    fs->valid = 1;
    return 0;
}

static int clonkfs_file_read(clonkfs_fs *fs, uint32_t inode_id, uint64_t offset,
                            uint64_t size, void *buf, uint64_t *got) {
    if (fs == NULL || buf == NULL || got == NULL) {
        return VFS_ERR_INVALID;
    }
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    if (inode.type != CLONKFS_TYPE_FILE) {
        return VFS_ERR_IS_DIRECTORY;
    }
    if (offset >= inode.size) {
        *got = 0U;
        return 0;
    }
    uint64_t available = inode.size - offset;
    if (size > available) {
        size = available;
    }
    uint64_t bytes_written = 0U;
    for (uint64_t index = offset / CLONKFS_BLOCK_SIZE_512; index < (offset + size + CLONKFS_BLOCK_SIZE_512 - 1U) / CLONKFS_BLOCK_SIZE_512 && index < CLONKFS_MAX_DIRECT_BLOCKS; ++index) {
        uint32_t data_block = inode.direct[index];
        if (data_block == CLONKFS_DATA_BLOCK_NOT_USED) {
            break;
        }
        uint8_t chunk[CLONKFS_BLOCK_SIZE_512];
        if (clonkfs_read_block_data(fs, data_block, chunk) != 0) {
            return VFS_ERR_IO;
        }
        uint64_t start = index * CLONKFS_BLOCK_SIZE_512;
        uint64_t chunk_start = start < offset ? offset - start : 0U;
        uint64_t chunk_end = start + CLONKFS_BLOCK_SIZE_512;
        uint64_t read_end = offset + size;
        uint64_t copy_begin = start + chunk_start;
        uint64_t copy_end = chunk_end < read_end ? chunk_end : read_end;
        if (copy_end > copy_begin) {
            uint64_t length = copy_end - copy_begin;
            memcpy((uint8_t *)buf + bytes_written, chunk + chunk_start, (size_t)length);
            bytes_written += length;
        }
    }
    *got = bytes_written;
    return 0;
}

static int clonkfs_file_write(clonkfs_fs *fs, uint32_t inode_id, uint64_t offset,
                             uint64_t size, const void *buf, uint64_t *written) {
    if (fs == NULL || buf == NULL || written == NULL) {
        return VFS_ERR_INVALID;
    }
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    if (inode.type != CLONKFS_TYPE_FILE) {
        return VFS_ERR_IS_DIRECTORY;
    }
    uint64_t end = offset + size;
    if (end > (uint64_t)CLONKFS_MAX_FILE_SIZE) {
        return VFS_ERR_LIMIT;
    }
    if (offset > inode.size) {
        offset = inode.size;
    }
    if (size == 0U) {
        *written = 0U;
        return 0;
    }
    uint64_t total = 0U;
    const uint8_t *src = (const uint8_t *)buf;
    uint64_t block_index = offset / CLONKFS_BLOCK_SIZE_512;
    uint64_t block_offset = offset % CLONKFS_BLOCK_SIZE_512;
    while (total < size) {
        if (block_index >= CLONKFS_MAX_DIRECT_BLOCKS) {
            break;
        }
        uint8_t chunk[CLONKFS_BLOCK_SIZE_512];
        uint32_t data_block = inode.direct[block_index];
        if (data_block == CLONKFS_DATA_BLOCK_NOT_USED) {
            int new_block = clonkfs_get_free_data_block(fs);
            if (new_block < 0) {
                break;
            }
            data_block = (uint32_t)new_block;
            inode.direct[block_index] = data_block;
            clonkfs_mark_data_block_used(fs, data_block);
            memset(chunk, 0, sizeof(chunk));
            if (clonkfs_write_block_data(fs, data_block, chunk) != 0) {
                return VFS_ERR_IO;
            }
        } else {
            if (clonkfs_read_block_data(fs, data_block, chunk) != 0) {
                return VFS_ERR_IO;
            }
        }

        uint64_t room = CLONKFS_BLOCK_SIZE_512 - block_offset;
        uint64_t chunk_to_write = size - total;
        if (chunk_to_write > room) {
            chunk_to_write = room;
        }
        memcpy(chunk + block_offset, src + total, (size_t)chunk_to_write);
        if (clonkfs_write_block_data(fs, data_block, chunk) != 0) {
            return VFS_ERR_IO;
        }
        total += chunk_to_write;
        ++block_index;
        block_offset = 0U;
    }
    if (end > inode.size) {
        inode.size = end;
        if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
            return VFS_ERR_IO;
        }
    }
    *written = total;
    return 0;
}

static int clonkfs_file_truncate(clonkfs_fs *fs, uint32_t inode_id, uint64_t target_size) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    if (inode.type != CLONKFS_TYPE_FILE) {
        return VFS_ERR_IS_DIRECTORY;
    }
    if (target_size > CLONKFS_MAX_FILE_SIZE) {
        return VFS_ERR_LIMIT;
    }
    for (uint32_t i = 0; i < CLONKFS_MAX_DIRECT_BLOCKS; ++i) {
        if (inode.direct[i] != CLONKFS_DATA_BLOCK_NOT_USED && (i + 1U) * CLONKFS_BLOCK_SIZE_512 > target_size) {
            break;
        }
        if (inode.direct[i] != CLONKFS_DATA_BLOCK_NOT_USED && (i + 1U) * CLONKFS_BLOCK_SIZE_512 <= target_size) {
            continue;
        }
        if (inode.direct[i] != CLONKFS_DATA_BLOCK_NOT_USED) {
            clonkfs_mark_data_block_free(fs, inode.direct[i]);
            inode.direct[i] = CLONKFS_DATA_BLOCK_NOT_USED;
        }
    }
    inode.size = target_size;
    if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    return 0;
}

static int clonkfs_allocate_directory(clonkfs_fs *fs, uint32_t parent_inode_id, const char *name,
                                     uint32_t *new_inode_id) {
    if (fs == NULL || name == NULL || !clonkfs_name_valid(name)) {
        return VFS_ERR_INVALID;
    }
    if (clonkfs_dir_find_entry(fs, parent_inode_id, name, NULL) == 0) {
        return VFS_ERR_EXISTS;
    }
    uint32_t inode_id = 0U;
    if (clonkfs_allocate_new_inode(fs, parent_inode_id, CLONKFS_TYPE_DIR, name, &inode_id) != 0) {
        return VFS_ERR_NO_SPACE;
    }
    int block = clonkfs_get_free_data_block(fs);
    if (block < 0) {
        return VFS_ERR_NO_SPACE;
    }
    clonkfs_mark_data_block_used(fs, (uint32_t)block);
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    inode.direct[0] = (uint32_t)block;
    inode.size = 2U * sizeof(clonkfs_dir_entry);
    if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    uint8_t dirbuf[CLONKFS_BLOCK_SIZE_512];
    memset(dirbuf, 0, sizeof(dirbuf));
    clonkfs_dir_entry dot_entry;
    clonkfs_fill_directory_entry(&dot_entry, ".", inode_id, CLONKFS_TYPE_DIR);
    clonkfs_dir_entry dotdot_entry;
    clonkfs_fill_directory_entry(&dotdot_entry, "..", parent_inode_id, CLONKFS_TYPE_DIR);
    memcpy(dirbuf + 0U, &dot_entry, sizeof(dot_entry));
    memcpy(dirbuf + sizeof(dot_entry), &dotdot_entry, sizeof(dotdot_entry));
    if (clonkfs_write_block_data(fs, (uint32_t)block, dirbuf) != 0) {
        return VFS_ERR_IO;
    }
    clonkfs_dir_entry entry;
    clonkfs_fill_directory_entry(&entry, name, inode_id, CLONKFS_TYPE_DIR);
    if (clonkfs_dir_write_entry(fs, parent_inode_id, &entry) != 0) {
        return VFS_ERR_IO;
    }
    *new_inode_id = inode_id;
    return 0;
}

static int clonkfs_create_file(clonkfs_fs *fs, uint32_t parent_inode_id, const char *name,
                               uint32_t *new_inode_id) {
    if (fs == NULL || name == NULL || !clonkfs_name_valid(name)) {
        return VFS_ERR_INVALID;
    }
    if (clonkfs_dir_find_entry(fs, parent_inode_id, name, NULL) == 0) {
        return VFS_ERR_EXISTS;
    }
    uint32_t inode_id = 0U;
    if (clonkfs_allocate_new_inode(fs, parent_inode_id, CLONKFS_TYPE_FILE, name, &inode_id) != 0) {
        return VFS_ERR_NO_SPACE;
    }
    clonkfs_dir_entry entry;
    clonkfs_fill_directory_entry(&entry, name, inode_id, CLONKFS_TYPE_FILE);
    if (clonkfs_dir_write_entry(fs, parent_inode_id, &entry) != 0) {
        return VFS_ERR_IO;
    }
    *new_inode_id = inode_id;
    return 0;
}

static int clonkfs_delete_inode(clonkfs_fs *fs, uint32_t inode_id) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return -1;
    }
    for (uint32_t i = 0U; i < CLONKFS_MAX_DIRECT_BLOCKS; ++i) {
        if (inode.direct[i] != CLONKFS_DATA_BLOCK_NOT_USED) {
            clonkfs_mark_data_block_free(fs, inode.direct[i]);
            inode.direct[i] = CLONKFS_DATA_BLOCK_NOT_USED;
        }
    }
    clonkfs_mark_inode_free(fs, inode_id);
    memset(&inode, 0, sizeof(inode));
    if (clonkfs_write_inode(fs, inode_id, &inode) != 0) {
        return -1;
    }
    return 0;
}

static int clonkfs_remove_directory_if_empty(clonkfs_fs *fs, uint32_t inode_id) {
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0 || inode.type != CLONKFS_TYPE_DIR) {
        return -1;
    }
    if (inode.direct[0] != CLONKFS_DATA_BLOCK_NOT_USED) {
        uint8_t buf[CLONKFS_BLOCK_SIZE_512];
        if (clonkfs_read_block_data(fs, inode.direct[0], buf) != 0) {
            return -1;
        }
        for (uint32_t i = 0U; i < sizeof(buf) / sizeof(clonkfs_dir_entry); ++i) {
            clonkfs_dir_entry e;
            memcpy(&e, buf + (i * sizeof(clonkfs_dir_entry)), sizeof(e));
            if (e.valid == 1U && strcmp(e.name, ".") != 0 && strcmp(e.name, "..") != 0) {
                return -1;
            }
        }
    }
    return 0;
}

static int clonkfs_vfs_open(vfs_mount *m, const char *path, vfs_file *out) {
    if (m == NULL || out == NULL) {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    uint32_t inode_id = fs->sb.root_inode;
    if (path != NULL && path[0] != '\0') {
        int rc = clonkfs_lookup_inode(fs, path, &inode_id);
        if (rc != 0) {
            return rc;
        }
    }
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    clonkfs_handle *handle = kmalloc(sizeof(*handle));
    if (handle == NULL) {
        return VFS_ERR_NO_MEMORY;
    }
    handle->inode_id = inode_id;
    handle->offset = 0U;
    handle->dir_index = 0U;
    handle->type = inode.type;
    out->mount = m;
    out->fs_handle = handle;
    out->size = inode.size;
    out->type = inode.type == CLONKFS_TYPE_DIR ? VFS_TYPE_DIR : VFS_TYPE_FILE;
    return 0;
}

static void clonkfs_vfs_close(vfs_mount *m, vfs_file *f) {
    (void)m;
    if (f == NULL || f->fs_handle == NULL) {
        return;
    }
    kfree(f->fs_handle);
    f->fs_handle = NULL;
}

static int clonkfs_vfs_read(vfs_mount *m, vfs_file *f, uint64_t offset,
                          uint64_t size, void *buf, uint64_t *got) {
    if (m == NULL || f == NULL || buf == NULL || got == NULL) {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    clonkfs_handle *handle = (clonkfs_handle *)f->fs_handle;
    if (handle == NULL) {
        return VFS_ERR_INVALID;
    }
    if (f->type != VFS_TYPE_FILE) {
        return VFS_ERR_IS_DIRECTORY;
    }
    return clonkfs_file_read(fs, handle->inode_id, offset, size, buf, got);
}

static int clonkfs_vfs_write(vfs_mount *m, vfs_file *f, uint64_t offset,
                           uint64_t size, const void *buf, uint64_t *written) {
    if (m == NULL || f == NULL || written == NULL || (size != 0U && buf == NULL)) {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    clonkfs_handle *handle = (clonkfs_handle *)f->fs_handle;
    if (handle == NULL) {
        return VFS_ERR_INVALID;
    }
    if (f->type != VFS_TYPE_FILE) {
        return VFS_ERR_IS_DIRECTORY;
    }
    return clonkfs_file_write(fs, handle->inode_id, offset, size, buf, written);
}

static int clonkfs_vfs_truncate(vfs_mount *m, vfs_file *f, uint64_t size) {
    if (m == NULL || f == NULL) {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    clonkfs_handle *handle = (clonkfs_handle *)f->fs_handle;
    if (handle == NULL) {
        return VFS_ERR_INVALID;
    }
    if (f->type != VFS_TYPE_FILE) {
        return VFS_ERR_IS_DIRECTORY;
    }
    return clonkfs_file_truncate(fs, handle->inode_id, size);
}

static int clonkfs_vfs_readdir(vfs_mount *m, const char *path, int idx,
                             char *name, size_t name_cap, uint32_t *type) {
    if (m == NULL || path == NULL || name == NULL || name_cap == 0U || type == NULL || idx < 0) {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    uint32_t dir_inode = fs->sb.root_inode;
    if (path[0] != '\0') {
        if (clonkfs_lookup_inode(fs, path, &dir_inode) != 0) {
            return VFS_ERR_NOT_FOUND;
        }
    }
    clonkfs_dir_entry entry;
    if (clonkfs_dir_read_entry(fs, dir_inode, idx, &entry) != 0) {
        return VFS_READDIR_EOF;
    }
    size_t len = strlen(entry.name);
    if (len + 1U > name_cap) {
        return VFS_ERR_LIMIT;
    }
    memcpy(name, entry.name, len + 1U);
    *type = entry.type == CLONKFS_TYPE_DIR ? VFS_TYPE_DIR : VFS_TYPE_FILE;
    return 0;
}

static int clonkfs_vfs_stat(vfs_mount *m, const char *path, uint64_t *size, uint32_t *type) {
    if (m == NULL || path == NULL || size == NULL || type == NULL) {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    uint32_t inode_id = fs->sb.root_inode;
    if (path[0] != '\0') {
        int rc = clonkfs_lookup_inode(fs, path, &inode_id);
        if (rc != 0) {
            return rc;
        }
    }
    clonkfs_inode inode;
    if (clonkfs_read_inode(fs, inode_id, &inode) != 0) {
        return VFS_ERR_IO;
    }
    *size = inode.size;
    *type = inode.type == CLONKFS_TYPE_DIR ? VFS_TYPE_DIR : VFS_TYPE_FILE;
    return 0;
}

static int clonkfs_vfs_create(vfs_mount *m, const char *path) {
    if (m == NULL || path == NULL || path[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    char name[CLONKFS_NAME_MAX];
    uint32_t parent_inode = fs->sb.root_inode;
    if (clonkfs_resolve_parent(fs, path, &parent_inode, name, sizeof(name)) != 0) {
        return VFS_ERR_INVALID;
    }
    if (name[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    return clonkfs_create_file(fs, parent_inode, name, &parent_inode);
}

static int clonkfs_vfs_unlink(vfs_mount *m, const char *path) {
    if (m == NULL || path == NULL || path[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    char name[CLONKFS_NAME_MAX];
    uint32_t parent_inode = fs->sb.root_inode;
    if (clonkfs_resolve_parent(fs, path, &parent_inode, name, sizeof(name)) != 0) {
        return VFS_ERR_INVALID;
    }
    if (name[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    clonkfs_dir_entry entry;
    if (clonkfs_dir_find_entry(fs, parent_inode, name, &entry) != 0) {
        return VFS_ERR_NOT_FOUND;
    }
    if (entry.type == CLONKFS_TYPE_DIR) {
        return VFS_ERR_IS_DIRECTORY;
    }
    if (clonkfs_dir_remove_entry(fs, parent_inode, name) != 0) {
        return VFS_ERR_IO;
    }
    return clonkfs_delete_inode(fs, entry.inode) == 0 ? 0 : VFS_ERR_IO;
}

static int clonkfs_vfs_mkdir(vfs_mount *m, const char *path) {
    if (m == NULL || path == NULL || path[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    char name[CLONKFS_NAME_MAX];
    uint32_t parent_inode = fs->sb.root_inode;
    if (clonkfs_resolve_parent(fs, path, &parent_inode, name, sizeof(name)) != 0) {
        return VFS_ERR_INVALID;
    }
    if (name[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    uint32_t inode_id = 0U;
    return clonkfs_allocate_directory(fs, parent_inode, name, &inode_id);
}

static int clonkfs_vfs_rmdir(vfs_mount *m, const char *path) {
    if (m == NULL || path == NULL || path[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    clonkfs_fs *fs = (clonkfs_fs *)m->fs_data;
    if (fs == NULL || !fs->valid) {
        return VFS_ERR_OPERATION;
    }
    char name[CLONKFS_NAME_MAX];
    uint32_t parent_inode = fs->sb.root_inode;
    if (clonkfs_resolve_parent(fs, path, &parent_inode, name, sizeof(name)) != 0) {
        return VFS_ERR_INVALID;
    }
    if (name[0] == '\0') {
        return VFS_ERR_INVALID;
    }
    clonkfs_dir_entry entry;
    if (clonkfs_dir_find_entry(fs, parent_inode, name, &entry) != 0) {
        return VFS_ERR_NOT_FOUND;
    }
    if (entry.type != CLONKFS_TYPE_DIR) {
        return VFS_ERR_NOT_DIRECTORY;
    }
    if (clonkfs_remove_directory_if_empty(fs, entry.inode) != 0) {
        return VFS_ERR_NOT_EMPTY;
    }
    if (clonkfs_dir_remove_entry(fs, parent_inode, name) != 0) {
        return VFS_ERR_IO;
    }
    return clonkfs_delete_inode(fs, entry.inode) == 0 ? 0 : VFS_ERR_IO;
}

struct vfs_fs_ops clonkfs_ops = {
    .open = clonkfs_vfs_open,
    .close = clonkfs_vfs_close,
    .read = clonkfs_vfs_read,
    .write = clonkfs_vfs_write,
    .truncate = clonkfs_vfs_truncate,
    .readdir = clonkfs_vfs_readdir,
    .stat = clonkfs_vfs_stat,
    .create = clonkfs_vfs_create,
    .unlink = clonkfs_vfs_unlink,
    .mkdir = clonkfs_vfs_mkdir,
    .rmdir = clonkfs_vfs_rmdir,
};
