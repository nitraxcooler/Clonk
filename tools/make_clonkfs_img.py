#!/usr/bin/env python3
"""Create a minimal ClonkFS root image for boot and filesystem testing."""

import argparse
import os
import struct
import zlib

SECTOR = 512
# Must match sizeof(clonkfs_inode) in c/fs/clonkfs.h.
INODE_SIZE = 100
# Must match sizeof(clonkfs_dir_entry) in c/fs/clonkfs.h.
DIR_ENTRY_SIZE = 40
NAME_MAX = 31


def pack_dir_entry(name, inode, kind):
    data = bytearray(DIR_ENTRY_SIZE)
    data[0] = 1
    data[1] = kind
    struct.pack_into('<I', data, 4, inode)
    encoded = name.encode('utf-8', 'ignore')[:NAME_MAX]
    if encoded:
        data[8:8 + len(encoded)] = encoded
    data[8 + len(encoded)] = 0
    return bytes(data)


def build_inode(inode_id, parent, kind, size=0, direct0=0, flags=1):
    entry = bytearray(INODE_SIZE)
    struct.pack_into('<I', entry, 0, inode_id)
    struct.pack_into('<I', entry, 4, parent)
    struct.pack_into('<I', entry, 8, flags)
    struct.pack_into('<I', entry, 12, kind)
    struct.pack_into('<Q', entry, 16, size)
    struct.pack_into('<I', entry, 24, direct0)
    return entry


def set_bitmap(bitmap, bit_index):
    byte_index = bit_index // 8
    bit = bit_index % 8
    bitmap[byte_index] |= (1 << bit)


def make_image(path, sectors=4096, programs=None):
    if sectors < 1024:
        raise ValueError('clonkfs image is too small')

    inode_count = 128
    inode_table_blocks = (inode_count * INODE_SIZE + SECTOR - 1) // SECTOR
    inode_bitmap_blocks = max(1, (inode_count + 7) // 8)
    inode_bitmap_blocks = (inode_bitmap_blocks + SECTOR - 1) // SECTOR
    data_bitmap_blocks = max(1, ((sectors + 7) // 8 + SECTOR - 1) // SECTOR)
    journal_block = 1 + inode_bitmap_blocks + data_bitmap_blocks + inode_table_blocks
    journal_blocks = 2
    data_region_block = journal_block + journal_blocks

    superblock = bytearray(SECTOR)
    superblock[0:8] = b'CLONKFS\0'
    struct.pack_into('<I', superblock, 8, 1)
    struct.pack_into('<I', superblock, 12, SECTOR)
    struct.pack_into('<I', superblock, 16, sectors)
    struct.pack_into('<I', superblock, 20, inode_count)
    struct.pack_into('<I', superblock, 24, 1)
    struct.pack_into('<I', superblock, 28, 1)
    struct.pack_into('<I', superblock, 32, inode_bitmap_blocks)
    struct.pack_into('<I', superblock, 36, 1 + inode_bitmap_blocks)
    struct.pack_into('<I', superblock, 40, data_bitmap_blocks)
    struct.pack_into('<I', superblock, 44, 1 + inode_bitmap_blocks + data_bitmap_blocks)
    struct.pack_into('<I', superblock, 48, inode_table_blocks)
    struct.pack_into('<I', superblock, 52, data_region_block)
    struct.pack_into('<I', superblock, 56, 3)  # CHECKSUM | JOURNAL
    struct.pack_into('<I', superblock, 60, 0)  # checksum
    struct.pack_into('<I', superblock, 64, journal_block)

    image = bytearray(sectors * SECTOR)
    image[0:SECTOR] = superblock
    # empty journal header (2 blocks reserved: header + payload)
    jh = bytearray(SECTOR)
    jh[0:4] = b'CLJ1'
    struct.pack_into('<I', jh, 4, 0)  # EMPTY
    image[journal_block * SECTOR:(journal_block + 1) * SECTOR] = jh

    inode_bitmap = bytearray(inode_bitmap_blocks * SECTOR)
    data_bitmap = bytearray(data_bitmap_blocks * SECTOR)
    inode_table = bytearray(inode_table_blocks * SECTOR)

    allocated_data_blocks = []
    next_data_block = data_region_block

    def alloc_data_block():
        nonlocal next_data_block
        block = next_data_block
        next_data_block += 1
        allocated_data_blocks.append(block)
        set_bitmap(data_bitmap, block - data_region_block)
        return block

    # Data-bitmap bit 0 maps to data_region_block, so metadata blocks are
    # outside the bitmap and must not be reserved here.

    # Root directory entries: . .. files + directories + bundled test programs.
    root_inode_id = 1
    root_entries = [
        ('.', root_inode_id, 2),
        ('..', root_inode_id, 2),
        ('WELCOME.TXT', 2, 1),
        ('HELLO.ELF', 3, 1),
        ('EXIT.ELF', 4, 1),
        ('PROGRAMS', 5, 2),
        ('TESTS', 6, 2),
        ('SCHED-A.ELF', 8, 1),
        ('SCHED-B.ELF', 9, 1),
        ('FAULT.ELF', 10, 1),
        ('BAD.ELF', 11, 1),
        ('EMPTY.ELF', 12, 1),
        ('TOOBIG.ELF', 13, 1),
    ]
    # Each directory block holds 12 entries of 40 bytes, with 32 padding
    # bytes at the end. Entries must not spill across a block boundary.
    entries_per_block = SECTOR // DIR_ENTRY_SIZE
    root_blocks_count = (len(root_entries) + entries_per_block - 1) // entries_per_block
    root_blocks = [alloc_data_block() for _ in range(root_blocks_count)]
    root_block = root_blocks[0]
    root_size = ((root_blocks_count - 1) * SECTOR +
                 (len(root_entries) - (root_blocks_count - 1) * entries_per_block) * DIR_ENTRY_SIZE)
    root_inode = build_inode(root_inode_id, 0, 2, root_size, root_block, flags=3)
    for index, block in enumerate(root_blocks[1:], start=1):
        struct.pack_into('<I', root_inode, 24 + index * 4, block)
    inode_table[(root_inode_id - 1) * INODE_SIZE:(root_inode_id * INODE_SIZE)] = root_inode
    set_bitmap(inode_bitmap, root_inode_id)
    for index, block in enumerate(root_blocks):
        chunk = bytearray(SECTOR)
        for slot, (name, inode_id, kind) in enumerate(
                root_entries[index * entries_per_block:(index + 1) * entries_per_block]):
            chunk[slot * DIR_ENTRY_SIZE:(slot + 1) * DIR_ENTRY_SIZE] = pack_dir_entry(name, inode_id, kind)
        image[block * SECTOR:(block + 1) * SECTOR] = chunk

    # Inode entries for files and folders
    welcome_inode = build_inode(2, root_inode_id, 1, len(b'Welcome to ClonkFS!\n'), 0)
    hello_inode = build_inode(3, root_inode_id, 1, len(b'Hello from ClonkFS!\n'), 0)
    exit_inode = build_inode(4, root_inode_id, 1, len(b'Exit status 42\n'), 0)
    programs_inode = build_inode(5, root_inode_id, 2, 0, 0, flags=3)
    tests_inode = build_inode(6, root_inode_id, 2, 0, 0, flags=3)
    inode_table[(2 - 1) * INODE_SIZE:2 * INODE_SIZE] = welcome_inode
    inode_table[(3 - 1) * INODE_SIZE:3 * INODE_SIZE] = hello_inode
    inode_table[(4 - 1) * INODE_SIZE:4 * INODE_SIZE] = exit_inode
    inode_table[(5 - 1) * INODE_SIZE:5 * INODE_SIZE] = programs_inode
    inode_table[(6 - 1) * INODE_SIZE:6 * INODE_SIZE] = tests_inode
    for bit in (2, 3, 4, 5, 6):
        set_bitmap(inode_bitmap, bit)

    # File data blocks
    welcome_block = alloc_data_block(); hello_block = alloc_data_block(); exit_block = alloc_data_block()
    welcome_data = b'Welcome to ClonkFS!\n'
    hello_data = b'Hello from ClonkFS!\n'
    exit_data = b'Exit status 42\n'
    # Slice assignments must match the data length; a longer slice would
    # shrink the bytearray and truncate the image.
    image[welcome_block * SECTOR:welcome_block * SECTOR + len(welcome_data)] = welcome_data
    image[hello_block * SECTOR:hello_block * SECTOR + len(hello_data)] = hello_data
    image[exit_block * SECTOR:exit_block * SECTOR + len(exit_data)] = exit_data

    # Fix inode direct pointers and sizes
    welcome = bytearray(inode_table[(2 - 1) * INODE_SIZE:2 * INODE_SIZE])
    hello = bytearray(inode_table[(3 - 1) * INODE_SIZE:3 * INODE_SIZE])
    exitf = bytearray(inode_table[(4 - 1) * INODE_SIZE:4 * INODE_SIZE])
    struct.pack_into('<I', welcome, 24, welcome_block)
    struct.pack_into('<Q', welcome, 16, len(b'Welcome to ClonkFS!\n'))
    struct.pack_into('<I', hello, 24, hello_block)
    struct.pack_into('<Q', hello, 16, len(b'Hello from ClonkFS!\n'))
    struct.pack_into('<I', exitf, 24, exit_block)
    struct.pack_into('<Q', exitf, 16, len(b'Exit status 42\n'))
    inode_table[(2 - 1) * INODE_SIZE:2 * INODE_SIZE] = welcome
    inode_table[(3 - 1) * INODE_SIZE:3 * INODE_SIZE] = hello
    inode_table[(4 - 1) * INODE_SIZE:4 * INODE_SIZE] = exitf
    for inode_id in (2, 3, 4, 5, 6):
        set_bitmap(inode_bitmap, inode_id)

    # Directory blocks for PROGRAMS and TESTS
    programs_block = alloc_data_block()
    tests_block = alloc_data_block()
    programs_inode = bytearray(inode_table[(5 - 1) * INODE_SIZE:5 * INODE_SIZE])
    tests_inode = bytearray(inode_table[(6 - 1) * INODE_SIZE:6 * INODE_SIZE])
    struct.pack_into('<I', programs_inode, 24, programs_block)
    struct.pack_into('<Q', programs_inode, 16, 4 * DIR_ENTRY_SIZE)
    struct.pack_into('<I', tests_inode, 24, tests_block)
    struct.pack_into('<Q', tests_inode, 16, 3 * DIR_ENTRY_SIZE)
    inode_table[(5 - 1) * INODE_SIZE:5 * INODE_SIZE] = programs_inode
    inode_table[(6 - 1) * INODE_SIZE:6 * INODE_SIZE] = tests_inode

    programs_data = bytearray(SECTOR)
    programs_data[0:DIR_ENTRY_SIZE] = pack_dir_entry('.', 5, 2)
    programs_data[DIR_ENTRY_SIZE:2 * DIR_ENTRY_SIZE] = pack_dir_entry('..', 1, 2)
    programs_data[2 * DIR_ENTRY_SIZE:3 * DIR_ENTRY_SIZE] = pack_dir_entry('HELLO.ELF', 3, 1)
    programs_data[3 * DIR_ENTRY_SIZE:4 * DIR_ENTRY_SIZE] = pack_dir_entry('EXIT.ELF', 4, 1)
    image[programs_block * SECTOR:(programs_block + 1) * SECTOR] = programs_data

    tests_data = bytearray(SECTOR)
    tests_data[0:DIR_ENTRY_SIZE] = pack_dir_entry('.', 6, 2)
    tests_data[DIR_ENTRY_SIZE:2 * DIR_ENTRY_SIZE] = pack_dir_entry('..', 1, 2)
    tests_data[2 * DIR_ENTRY_SIZE:3 * DIR_ENTRY_SIZE] = pack_dir_entry('CHECK.TXT', 7, 1)
    image[tests_block * SECTOR:(tests_block + 1) * SECTOR] = tests_data

    # Additional entry for CHECK.TXT inode
    check_data = b'ClonkFS ok\n'
    check_inode = build_inode(7, 6, 1, len(check_data), 0)
    inode_table[(7 - 1) * INODE_SIZE:7 * INODE_SIZE] = check_inode
    set_bitmap(inode_bitmap, 7)
    check_block = alloc_data_block()
    image[check_block * SECTOR:check_block * SECTOR + len(check_data)] = check_data
    check_inode = bytearray(check_inode)
    struct.pack_into('<I', check_inode, 24, check_block)
    inode_table[(7 - 1) * INODE_SIZE:7 * INODE_SIZE] = check_inode
    image[tests_block * SECTOR:(tests_block + 1) * SECTOR] = tests_data

    def embed_program(inode_id, data):
        nblocks = (len(data) + SECTOR - 1) // SECTOR
        inode = bytearray(inode_table[(inode_id - 1) * INODE_SIZE:inode_id * INODE_SIZE])
        struct.pack_into('<I', inode, 0, inode_id)
        struct.pack_into('<I', inode, 4, root_inode_id)
        struct.pack_into('<I', inode, 8, 1)
        struct.pack_into('<I', inode, 12, 1)
        blocks = []
        for i in range(nblocks):
            b = alloc_data_block()
            blocks.append(b)
            chunk = data[i * SECTOR:(i + 1) * SECTOR]
            image[b * SECTOR:b * SECTOR + len(chunk)] = chunk
        for i, b in enumerate(blocks[:12]):
            struct.pack_into('<I', inode, 24 + i * 4, b)
        if nblocks > 12:
            ib = alloc_data_block()
            struct.pack_into('<I', inode, 72, ib)
            ind = bytearray(SECTOR)
            for i, b in enumerate(blocks[12:]):
                struct.pack_into('<I', ind, i * 4, b)
            image[ib * SECTOR:(ib + 1) * SECTOR] = ind
        struct.pack_into('<Q', inode, 16, len(data))
        inode_table[(inode_id - 1) * INODE_SIZE:inode_id * INODE_SIZE] = inode

    if programs:
        if 'HELLO.ELF' in programs:
            embed_program(3, programs['HELLO.ELF'])
        if 'EXIT.ELF' in programs:
            embed_program(4, programs['EXIT.ELF'])
        for name, inode_id in (('SCHED-A.ELF', 8), ('SCHED-B.ELF', 9),
                               ('FAULT.ELF', 10), ('BAD.ELF', 11)):
            if name in programs:
                embed_program(inode_id, programs[name])
    # EMPTY.ELF and TOOBIG.ELF exercise spawn validation; TOOBIG records an
    # oversized inode without allocating data blocks because spawn rejects it
    # by size before reading.
    empty_inode = build_inode(12, root_inode_id, 1, 0, 0)
    toobig_inode = build_inode(13, root_inode_id, 1, 1024 * 1024 + 1, 0)
    inode_table[11 * INODE_SIZE:12 * INODE_SIZE] = empty_inode
    inode_table[12 * INODE_SIZE:13 * INODE_SIZE] = toobig_inode

    # Recompute bitmaps from inode table so the generated image matches the
    # kernel's mount-time repair logic (avoids spurious repair counts).
    inode_bitmap = bytearray(inode_bitmap_blocks * SECTOR)
    data_bitmap = bytearray(data_bitmap_blocks * SECTOR)
    set_bitmap(inode_bitmap, 0)  # inode 0 is reserved
    for ino in range(1, inode_count):
        off = (ino - 1) * INODE_SIZE
        flags = struct.unpack_from('<I', inode_table, off + 8)[0]
        if not (flags & 1):
            continue
        set_bitmap(inode_bitmap, ino)
        directs = [struct.unpack_from('<I', inode_table, off + 24 + j * 4)[0] for j in range(12)]
        indirect = struct.unpack_from('<I', inode_table, off + 72)[0]
        def mark_data(block):
            if block >= data_region_block and block < sectors:
                set_bitmap(data_bitmap, block - data_region_block)
        for b in directs:
            mark_data(b)
        if indirect >= data_region_block and indirect < sectors:
            mark_data(indirect)
            blk = image[indirect * SECTOR:(indirect + 1) * SECTOR]
            for e in range(SECTOR // 4):
                mark_data(struct.unpack_from('<I', blk, e * 4)[0])

    # Write bitmap and inode table to image
    image[SECTOR:SECTOR + (inode_bitmap_blocks * SECTOR)] = inode_bitmap
    image[(1 + inode_bitmap_blocks) * SECTOR:(1 + inode_bitmap_blocks + data_bitmap_blocks) * SECTOR] = data_bitmap
    inode_table_offset = (1 + inode_bitmap_blocks + data_bitmap_blocks) * SECTOR
    # Inode-table checksum lives in the last four bytes and is computed with
    # that field zeroed.
    struct.pack_into('<I', inode_table, len(inode_table) - 4, 0)
    table_crc = zlib.crc32(inode_table) & 0xFFFFFFFF
    struct.pack_into('<I', inode_table, len(inode_table) - 4, table_crc)
    image[inode_table_offset:inode_table_offset + inode_table_blocks * SECTOR] = inode_table

    # Superblock checksum, computed over the 512-byte block with the checksum
    # field zeroed. The metadata-checksum feature flag is already set above.
    struct.pack_into('<I', superblock, 60, 0)
    sb_crc = zlib.crc32(superblock) & 0xFFFFFFFF
    struct.pack_into('<I', superblock, 60, sb_crc)
    image[0:SECTOR] = superblock

    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    with open(path, 'wb') as fp:
        fp.write(image)
    print(f'wrote {path} ({sectors * SECTOR} bytes)')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Create a ClonkFS boot image')
    parser.add_argument('--output', default='build/clonkfs.img')
    parser.add_argument('--sectors', type=int, default=4096)
    parser.add_argument('--hello-elf', default=None)
    parser.add_argument('--exit-elf', default=None)
    parser.add_argument('--sched-a-elf', default=None)
    parser.add_argument('--sched-b-elf', default=None)
    parser.add_argument('--fault-elf', default=None)
    parser.add_argument('--bad-elf', default=None)
    args = parser.parse_args()
    programs = {}
    for option, name in (
            (args.hello_elf, 'HELLO.ELF'),
            (args.exit_elf, 'EXIT.ELF'),
            (args.sched_a_elf, 'SCHED-A.ELF'),
            (args.sched_b_elf, 'SCHED-B.ELF'),
            (args.fault_elf, 'FAULT.ELF'),
            (args.bad_elf, 'BAD.ELF')):
        if option:
            with open(option, 'rb') as fp:
                programs[name] = fp.read()
    make_image(args.output, args.sectors, programs)
