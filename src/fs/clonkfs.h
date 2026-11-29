#ifndef CLONKFS_H
#define CLONKFS_H

#include <stddef.h>
#include <stdint.h>

#include "fs/vfs.h"
#include "kernel/blockdev.h"

#define CLONKFS_MAGIC "CLONKFS"
#define CLONKFS_VERSION 1U
#define CLONKFS_BLOCK_SIZE 512U
#define CLONKFS_NAME_MAX 31U
#define CLONKFS_DIRECT_BLOCKS 12U
#define CLONKFS_MAX_FILE_SIZE (1ULL << 32)

#define CLONKFS_TYPE_FILE 1U
#define CLONKFS_TYPE_DIR  2U

#define CLONKFS_FLAG_ALLOCATED 0x00000001U
#define CLONKFS_FLAG_DIR      0x00000002U

#define CLONKFS_FEATURE_METADATA_CHECKSUM 0x00000001U

typedef struct clonkfs_superblock {
    uint8_t magic[8];
    uint32_t version;
    uint32_t block_size;
    uint32_t total_blocks;
    uint32_t inode_count;
    uint32_t root_inode;
    uint32_t inode_bitmap_block;
    uint32_t inode_bitmap_blocks;
    uint32_t data_bitmap_block;
    uint32_t data_bitmap_blocks;
    uint32_t inode_table_block;
    uint32_t inode_table_blocks;
    uint32_t data_region_block;
    uint32_t feature_flags;
    uint32_t checksum;
    uint32_t reserved[16];
} __attribute__((packed)) clonkfs_superblock;

typedef struct clonkfs_inode {
    uint32_t inode_id;
    uint32_t parent;
    uint32_t flags;
    uint32_t type;
    uint64_t size;
    uint32_t direct[CLONKFS_DIRECT_BLOCKS];
    uint32_t indirect;
    uint32_t block_count;
    uint32_t reserved[5];
} __attribute__((packed)) clonkfs_inode;

typedef struct clonkfs_dir_entry {
    uint8_t valid;
    uint8_t type;
    uint16_t reserved;
    uint32_t inode;
    char name[CLONKFS_NAME_MAX + 1U];
} __attribute__((packed)) clonkfs_dir_entry;

typedef struct clonkfs_fs {
    block_device *dev;
    clonkfs_superblock sb;
    uint8_t *inode_bitmap;
    uint8_t *data_bitmap;
    int valid;
} clonkfs_fs;

typedef struct clonkfs_handle {
    uint32_t inode_id;
    uint64_t offset;
    uint32_t dir_index;
    uint32_t type;
} clonkfs_handle;

int clonkfs_format(block_device *dev);
int clonkfs_mount(block_device *dev, clonkfs_fs *fs);

extern struct vfs_fs_ops clonkfs_ops;

#endif
