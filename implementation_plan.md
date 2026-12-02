# Implementation Plan — Clonk Subsystems & Roadmap

## Goal

Track incremental development of the existing Clonk x86-64 kernel while preserving and reusing its PMM, VMM, IDT, panic, CLI, and Limine boot architecture. Clonk now has a bounded **Ring 3 process and round-robin scheduling foundation**, **filesystem-backed static ELF execution**, a QEMU-validated **AHCI persistent FAT32 test path**, and **four framebuffer virtual terminals with per-console input routing** alongside its heap, diagnostics, block-device, VFS, and FAT32 infrastructure. ClonkFS remains future work.

## Scope & Context

This is a freestanding C kernel (no libc, no POSIX, no C++ RTTI/exceptions). Its current relevant infrastructure includes:

- **PMM** (`src/kernel/pmm.[ch]`) — bitmap-based physical page allocator, 4 KiB pages, returns physical addresses (`0` on OOM).
- **VMM** (`src/kernel/vmm.[ch]`) — 4-level page tables (PML4→PDPT→PD→PT), page mapping and translation, user-page permissions/range validation, and private lower-half address spaces sharing supervisor-only kernel mappings.
- **Panic** (`src/kernel/panic.[ch]`) — full-screen red Kernel Panic; `kernel_panic_exception()` and `kernel_panic_page_fault()` already exist. Page-fault path reads CR2 and shows fault address, raw error code, RIP, optional RSP — but does **not** decode the error-code bits nor dump general-purpose registers.
- **IDT/ISR** (`src/arch/x86_64/idt.[ch]`, `isr.s`) — exception and timer stubs save resumable register frames; Ring 3 exceptions terminate the current task, Ring 0 exceptions use the panic path, and PIT ticks schedule only from user frames.
- **CLI/TTY** — keyboard input and virtual-console switching are handled in
  `src/drivers/keyboard/keyboard.c`; per-console input queues live in
  `src/kernel/tty.c`; the framebuffer screen buffers live in `src/kernel/vt.c`;
  command dispatch and VFS-backed file commands live in `src/shell/shell.c`.
- **Build** — GNU Make + Clang + custom `linker.lds`; QEMU test via `make clean` / `make` / `make run` (headless serial output currently).
- **Userspace** (`src/kernel/elf.c`, `src/kernel/process.c`, `src/kernel/usermode.c`, `src/arch/x86_64/gdt.c`, `src/arch/x86_64/usermode.s`) — GDT/TSS privilege transition, bounded ELF64 `ET_EXEC` loading, separate task address spaces/stacks, a PIT/PIC round-robin scheduler, and `/init` plus bundled child tests using `int 0x80`.

## Virtual terminals — implemented foundation and limits

Clonk keeps four framebuffer virtual terminals. `tty1` is the kernel console,
`tty2` is the controlling console for `/init`, and `tty3`/`tty4` are available
as preserved blank consoles. Boot messages stay on `tty1`; immediately before
launching `/init`, the kernel switches the visible framebuffer to `tty2`.
`F1` through `F4` switch the active console.

Each virtual terminal owns a character/color grid and cursor state. Switching
consoles redraws the active framebuffer from that grid instead of clearing or
overwriting another console's screen. Kernel output (`kprint`/`kputc`) writes
to the active console, while userspace `WRITE` and `CLEAR` write to the calling
process's controlling console. Each process records its console at creation and
children inherit it, so output from a background child remains on its own VT
even while another VT is visible.

Keyboard input is queued per console, and keyboard waiters are also tracked per
console. A character typed on the visible VT wakes a waiting process on that
same VT; characters typed on the kernel VT are preserved for the kernel line
editor and are replayed after `/init` exits. This is Unix-like console
separation, not POSIX session management: there are no foreground process
groups, session leaders, scrollback buffers, or separate login processes yet,
and the kernel shell still becomes interactive only after `/init` exits.

## Userspace bring-up — implemented foundation and limits

The kernel installs its own GDT and 64-bit TSS. Ring 3 uses selectors `0x1b`
(data) and `0x23` (code), and privilege transitions land on a dedicated ring
0 stack. IDT vector `0x80` is a DPL-3 interrupt gate. The syscall convention
is defined in `src/abi/syscall.h`: syscall ID in `RAX`, arguments in `RDI`,
`RSI`, and `RDX`, and signed return value in `RAX`. The established syscall
numbers are unchanged: console `WRITE=1`, `EXIT=2`, keyboard `READ=3`, and
`CLEAR=4`. `WRITE` validates up to 256 bytes, writes to the calling process's
virtual terminal, and mirrors bytes to COM1; `READ` validates a writable
one-byte user buffer, consumes an already queued character from the calling
process's virtual terminal, and otherwise blocks on that terminal's keyboard
wait queue; `CLEAR` clears the calling process's virtual terminal; `EXIT`
returns from `/init` or records a child exit status. `READ` still waits inside
kernel code; timer rescheduling from Ring 0 is deferred to a safe syscall
return, so a task waiting for keyboard input can delay other runnable tasks.

The added filesystem ABI uses IDs `FS_OPEN=5`, `FS_READ=6`, `FS_WRITE=7`,
`FS_READDIR=8`, `FS_CLOSE=9`, `FS_MKDIR=10`, `FS_UNLINK=11`, and
`FS_RMDIR=12`. It exposes
opaque descriptors and bounded operations only; kernel-owned VFS objects and
pointers never cross the boundary. `FS_READ` and `FS_WRITE` transfer at most
512 bytes per call; reads return zero at EOF, and directory iteration returns
one entry or zero at end. Open flags distinguish read, write, create, and
explicit truncation. Negative error codes are defined in the shared ABI header
for invalid buffers/arguments, paths, missing paths, type mismatches, existing
paths, read-only storage, memory/space exhaustion, invalid handles, limits,
I/O, unsupported operations, and non-empty directories.

`src/kernel/userfs.c` provides a fixed 16-slot descriptor table per process. Descriptors are
positive integers from 1 through 16, allocated from the first free slot;
invalid and repeated closes fail, and all open objects are closed on process
exit or user exception. `src/kernel/usercopy.c` reuses the VMM's per-page
validation: source buffers must be mapped user pages, destination buffers
must be writable user pages, including every page spanned by a range. Data is
copied through bounded kernel buffers, and paths are copied into a 256-byte
kernel buffer before VFS calls. Paths must be NUL-terminated within that
bound, are normalized relative to `/`, and reject `.`/`..`, empty names,
non-8.3 FAT names, and unsupported characters. Repeated separators are
collapsed. Syscalls execute against the current task's address space and
descriptor context; task switches occur only through saved Ring 3 interrupt
or syscall-return frames.

`/init` preserves `help`, `echo`, `clear`, `version`, and `exit`, and adds
`pwd`, `cd [PATH|-]`, `ls [PATH]`, `cat FILE...`, `touch PATH`, `write PATH TEXT`,
`rm [-r] PATH`, `mkdir [-p] PATH`, `rmdir PATH`, and `exec PATH [ARG...]`.
It also provides a Unix-like utility batch implemented directly over the
filesystem ABI: `uname`, `printf`, `seq`, `wc`, `head`, `tail`, `grep`, `sort`,
`uniq`, `rev`, `nl`, `strings`, `tr`, `cut`, `diff`, `basename`, `dirname`,
`cp`, `mv`, and `history`. `echo -n` suppresses its trailing newline, and
`cd -` returns to the previous directory. Paths may be relative to the current
directory, and `exec` passes its arguments to the new process. `ls` defaults to
the current directory; `touch` creates a missing file without truncating an
existing one; `write` creates if needed, explicitly truncates, then writes the
remaining text while preserving spaces within it; `rm` removes files but
rejects directories unless `-r` is given; `mkdir -p` creates missing parent
directories; `rmdir` removes only empty directories.

These utilities are in-process commands using the bounded syscall interface and
mounted VFS rather than filesystem backend internals. They are not full POSIX
implementations: there are no pipes or redirection, regular-expression `grep`,
permissions/users, signals, job control, networking, or external binaries.
File filters buffer at most 16 KiB, `sort` tracks at most 1024 lines, and
recursive removal snapshots at most 64 directory entries before deleting them.
The line buffer allows at most 511 characters.

The default FAT32 root comes from the `ramdisk0` Limine module and remains
writable-in-memory but volatile. The separate `make run-ahci` configuration
bundles a Limine marker and attaches only the generated 64 MiB
`build/ahci-test.img` to QEMU's ICH9 AHCI controller. In this explicit mode,
the kernel selects `sata0` as `/`, validates known sectors, and halts on a
missing/unsupported device or failed test rather than falling back to RAM.
The AHCI driver uses LBA48 DMA, physically allocated page-aligned buffers,
one polled command slot, and ATA cache-flush commands after writes. It accepts
512-byte logical sectors and requires a controller with 64-bit DMA; devices
without a supported cache flush are read-only. The tested setup identified a
64 MiB disk with 131072 sectors of 512 bytes. Its image persists across
repeated `make run-ahci` boots and is recreated after `make clean`.

The FAT32 backend accepts only 8.3 names, has a 32-bit file-size limit, and
provides neither long filenames, permissions, journaling, nor crash recovery.
AHCI writes are flushed individually, but multi-sector FAT updates are not
transactional. The syscall ABI does not yet expose metadata, seek, or rename.

The ELF loader checks ELF64/little-endian/x86-64 `ET_EXEC` headers, program
header bounds, file/memory sizes, alignment, user virtual-address bounds, and
that the entry lies in an executable `PT_LOAD` segment before allocating
process pages. The initial format limit is 128 program headers and 64 MiB of
non-overlapping load pages; writable+executable segments are rejected. It
maps supported segments with user permissions, honors writable/executable
flags, rejects dynamic/interpreter/TLS and unknown program segment types, and
creates a fixed four-page user stack with an unmapped guard page below it.
Boot-time ELF self-tests cover malformed inputs, permissions, guard placement,
and address-space reclamation; `/init` checks invalid syscall pointers in ring
3. A test-only `CLONK_TEST_SUPERVISOR_FAULT` build verifies that a user access
to a supervisor mapping terminates the process and returns to the kernel.
Each process gets a separate PML4 with the kernel's supervisor-only upper-half
mappings copied; private lower-half pages and page tables are reclaimed on
exit. User exceptions terminate only the faulting process instead of entering
the kernel panic handler.

`src/userspace/init.c` is linked as a static ELF and bundled as a Limine
module. The kernel initializes the heap, block devices, VFS, and FAT32 root
mount before starting `/init`. Boot-time ELF and syscall self-tests cover
malformed ELF input, permissions, guard placement, address-space cleanup,
invalid and cross-page user pointers, read-only destinations, invalid
descriptors, transfer/path limits, and descriptor exhaustion. QEMU command
tests verified filesystem create/list/write/read/remove, empty files and
directories, explicit truncation, error cases, oversized-path rejection, and
the exit handoff marker. A 300-byte file was read across bounded chunks, and
the kernel shell read back a file written by `/init` after the userspace exit.
The kernel-shell `selftest` command passed PMM, VMM, and heap checks; the
`panic` and `pfault` commands also emitted their expected QEMU serial
diagnostics. These checks do not constitute exhaustive security testing. A
test-only `CLONK_TEST_SUPERVISOR_FAULT` build previously exercised termination
on a user access to supervisor memory; normal builds do not trigger it.

The AHCI QEMU path additionally verified reads of the FAT32 boot/FSInfo
sectors and a known final-sector marker, invalid-range rejection, one- and
two-sector write/read-back, cache flush, and restoration of reserved test
sectors. A Ring 3 file was read through the kernel shell after creation,
survived a QEMU stop and a new boot with the same image, and its file and
empty-directory removal remained effective after another boot. Booting the
AHCI-marked ISO without a controller halted explicitly without RAM-disk
fallback. These tests validate only the QEMU ICH9 setup; physical hardware,
unsupported-sector devices, and forced timeout/error injection were not
tested.

Filesystem executable loading is capped at 1 MiB per file image. `SPAWN`
copies and validates a bounded user path using the same normalization as
filesystem syscalls, opens a regular file through VFS, and reads it in
512-byte-or-smaller chunks into temporary kernel heap memory. It rejects
empty, oversized, directory, incomplete, and unreadable files before calling
the existing loader. The temporary buffer and VFS handle are released on
success and failure; the ELF loader maps segment contents into the new
address space rather than retaining the source image. `exec PATH` in `/init`
waits for the new process and reports its exit status.

The generated FAT32 image contains `HELLO.ELF` (exit 0), `EXIT.ELF` (exit 42),
and the scheduler regression programs as ordinary files with cluster chains.
The existing `run` harness continues to exercise scheduler interleaving,
isolation, user-fault termination, and process-table exhaustion through those
files. Empty, malformed, and over-limit test files exercise the spawn error
paths. The standard image is regenerated from the ELF build outputs. The AHCI
image is generated with the same files when it does not already exist; an
existing persistent AHCI test image is preserved.

There is no dynamic linker, PIE, shared libraries, environment setup, libc,
seek, or POSIX compatibility. Argument vectors are passed to spawned ELF
programs on the initial user stack. FAT32 retains its 8.3 filename
restrictions. The
single-CPU scheduler remains non-preemptible while executing kernel code. NX
protection is enabled when supported by the CPU; processors without NX cannot
enforce non-executable data pages. Physical hardware has not been tested. The
older planning sections below describe other subsystems and future work; this
current-state summary takes precedence where they disagree.

## Process management and scheduler — implemented foundation

`src/kernel/process.c` owns a fixed eight-slot task table, including `/init`.
Tasks move through free, ready, running, blocked, and zombie states. Each
spawned child receives a unique PID, a 16 KiB kernel stack, a private ELF
address space and user stack, and a private filesystem handle context. The
VMM copies only supervisor-only kernel mappings into each new address space.
The supported loader still accepts only validated static x86-64 ELF64
`ET_EXEC` images.

The existing PIC is configured to deliver IRQ0 and IRQ1, and the PIT is set
to 100 Hz. On a Ring 3 timer frame, the ISR saves all general registers and
lets the scheduler select the next ready task. Returning to a task switches
CR3, updates TSS `RSP0`, and restores the saved register and `iretq` frame.
Timer ticks received in Ring 0 request a reschedule but do not switch using a
kernel interrupt frame; the next syscall return is the safe scheduling
boundary. The scheduler is single-CPU. `WAIT` is the implemented blocking
operation; the legacy keyboard `READ` remains a kernel wait and can hold the
CPU until input is received.

Child exit closes its filesystem context immediately and marks it
unschedulable. The scheduler switches address spaces before destroying the
child's user mappings. A parent that waited before exit reaps the child after
the switch; otherwise the zombie remains until `WAIT`. Kernel stacks are
retained until the task cannot be executing on them and are freed on safe
reaping. The initial `/init` cannot exit while it still has live children.
An exception in a child records `-(128 + vector)` and leaves other tasks
runnable; Ring 0 exceptions continue to use the kernel panic path.

The process ABI keeps the established syscall IDs unchanged and adds
`SPAWN=13`, `WAIT=14`, `YIELD=15`, `GETPID=16`, `GETCWD=17`, and `CHDIR=18` in
`src/abi/syscall.h`. `SPAWN` accepts a normalized filesystem path and loads the
regular file via VFS; the scheduler test programs and malformed image are FAT32
files, not spawnable Limine modules. `SPAWN` optionally accepts an array of
user string pointers plus an argument count; the kernel validates and copies
them before constructing a conventional `argc`/`argv`/NULL layout on the new
task's initial user stack. Environment setup is not implemented. `WAIT` takes a
child PID and an optional validated writable status pointer. `YIELD` requests a
scheduling decision, and `GETPID` returns the current PID. The process table
and resource limits return errors rather than exposing kernel objects to
userspace.

The `/init` `run` command is a regression harness. It checks invalid paths,
malformed ELF rejection, invalid PIDs and output buffers, and syscall
arguments; launches seven child processes to exercise the table limit; then
waits and verifies each status. The two busy-loop programs verify distinct
process IDs and private data and stack state. A third child executes `ud2` to
verify that a user exception kills only that task. Three repeated QEMU test
cycles showed alternating Ring 3 output from the busy-loop processes, all
normal children exiting with status zero, the faulting process reporting
exception 6/status `-134`, and all slots being reusable afterward. Existing
userspace filesystem commands, the kernel-shell self-tests, and `/init`'s
return to the kernel shell also passed in QEMU. These tests are not a formal
memory-safety proof or physical-hardware validation.

A separate QEMU command-batch run exercised the expanded `/init` utilities on
the ClonkFS RAM-disk root. It verified system information, formatted output,
sequences, history, path helpers, line/word/byte counts, head/tail, substring
grep, sort/uniq/rev/nl/strings, character translation, field extraction,
diff, recursive directory creation and removal, relative-path copy/move, and
filesystem error reporting. The earlier argv, per-process CWD, relative-path,
scheduler, and virtual-terminal regression scripts also passed afterward.

The filesystem execution milestone was also exercised interactively in QEMU:
`exec /HELLO.ELF` printed its greeting and returned status 0, repeated
execution succeeded, and `exec /EXIT.ELF` returned status 42. Missing,
directory, empty, non-ELF, and over-limit files were rejected. Two RAM-disk
scheduler runs and one AHCI scheduler run passed, with the AHCI boot also
executing both test ELFs. The RAM-disk image was checked for matching FAT
copies, correct file contents, and multi-cluster chains. ELF self-tests
covered malformed headers, architecture, program-header offsets, segment
bounds/overflow, and page reclamation. Device read-error injection and
numerical heap/page-count comparisons remain untested.

## High-level approach

1. Reuse PMM for physical pages and VMM for mapping — never build a second allocator or page tables from scratch.
2. Reserve a contiguous virtual heap region in an unmapped gap; extend it one page at a time via `pmm_alloc_page()` + `vm_map_page()` (scattered physical pages are fine — VMM maps arbitrary physical → virtual).
3. Extend existing `panic.c`/`idt.c` rather than replacing them; decode x86-64 page-fault error bits and render the already-saved general-purpose registers.
4. Add a thin block-device abstraction and a RAM-backed device for testing.
5. Build a small VFS (filesystem ops vtable + mount table) that does **not** assume FAT32.
6. Implement FAT32 read-only first, then write support, as a clean Clonk-native implementation.
7. Design and implement a minimal ClonkFS with its own spec (superblock, inode area, free-space bitmap, directory blocks).
8. Add deliberate failure tests and CLI commands; run self-tests on boot via serial so headless QEMU is verifiable.
## Types

The following types are new. C structure/function-pointer conventions are used (this is a C codebase — no C++ classes are introduced).

### 1. Kernel heap (new `src/kernel/heap.h`)

```c
#define HEAP_ALIGN            16UL
#define HEAP_BLOCK_ALIGN      16UL
#define HEAP_MAGIC            0x48454150514D4F4DULL   /* "HEAPQMOM" */
#define HEAP_BLOCK_HEADER_SIZE 16UL   /* size|used + reserved magic area */
#define HEAP_BLOCK_FOOTER_SIZE  8UL   /* boundary tag (size|used) at end */
#define HEAP_MIN_BLOCK         32UL   /* header + mini payload + footer  */

typedef struct heap_block {
    uint64_t size;    /* bit0 = used flag; field holds total block size   */
    uint64_t tag;     /* HEAP_MAGIC when allocated                         */
    /* When free, the next 16 bytes hold prev/next free-list links        */
} heap_block;

typedef struct {
    uint64_t arena_bytes;   /* total reserved virtual arena               */
    uint64_t mapped_bytes;  /* bytes backed by physical pages             */
    uint64_t used_bytes;    /* bytes currently held by allocations        */
    uint64_t free_bytes;    /* bytes available in the free list           */
    uint64_t alloc_count;   /* outstanding allocations                    */
    uint64_t free_count;    /* total kfree() calls served                 */
    uint64_t peak_bytes;    /* high-water mark of used_bytes              */
} heap_stats;

void  heap_init(void);
bool  heap_is_initialized(void);
void *kmalloc(size_t size);
void *kcalloc(size_t count, size_t size);
void *krealloc(void *ptr, size_t new_size);
void  kfree(void *ptr);
void  heap_get_stats(struct heap_stats *out);
void  heap_self_test(void);
```

### 2. CPU register frame / page-fault decode (`src/kernel/panic.h`)

```c
typedef struct {
    uint64_t rax, rbx, rcx, rdx, rsi, rdi, rbp, rsp;
    uint64_t r8, r9, r10, r11, r12, r13, r14, r15;
    uint64_t rip, cs, rflags, ss;
} cpu_reg_frame;

typedef struct {
    bool present;     /* bit0 of error code: page present?            */
    bool write;       /* bit1: attempted write                        */
    bool user;        /* bit2: user-mode access                       */
    bool reserved;    /* bit3: reserved-bit violation                 */
    bool instruction; /* bit4: instruction fetch (if set by hardware) */
} pf_decode;

void decode_page_error(uint64_t error, pf_decode *out);
```

The page-fault API is extended (the single caller in `idt.c` is updated):

```c
void kernel_panic_page_fault(const char *reason, uint8_t vector, const char *name,
                             uint64_t error_code, uint64_t fault_address,
                             uint64_t rip, uint64_t cs, uint64_t rflags,
                             uint64_t rsp, uint64_t ss,
                             const cpu_reg_frame *regs);
```
### 3. Block device (`src/kernel/blockdev.h`)

```c
typedef struct block_device {
    uint64_t block_size;
    uint64_t num_blocks;
    int (*read_blocks)(struct block_device *dev, uint64_t lba, uint32_t count,
                       void *buf);
    int (*write_blocks)(struct block_device *dev, uint64_t lba, uint32_t count,
                        const void *buf);
    void *private_data;
} block_device;

#define BLOCK_OK 0
#define BLOCK_ERR_BOUNDS (-1)   /* LBA+count exceeds device size */
#define BLOCK_ERR_READ    (-2)
#define BLOCK_ERR_WRITE   (-3)

int blockdev_read(struct block_device *dev, uint64_t lba, uint32_t count, void *buf);
int blockdev_write(struct block_device *dev, uint64_t lba, uint32_t count, const void *buf);
```

### 4. RAM-backed block device (`src/drivers/storage/ramdisk.[ch]`)

```c
typedef struct {
    uint8_t *data;
    uint64_t block_size;
    uint64_t num_blocks;
} ramdisk;

int  ramdisk_create(struct block_device *out, uint64_t blocks, uint64_t block_size);
void ramdisk_destroy(struct block_device *dev);
```

### 5. VFS (`src/fs/vfs.h`)

```c
/* A filesystem implementation exposes these operations. */
typedef struct fs_ops {
    int (*open)(void *fs, const char *path, int flags, struct vfs_file *out,
                void **fs_handle);
    int (*close)(void *fs, struct vfs_file *f, void *fs_handle);
    int (*read)(void *fs, struct vfs_file *f, void *buf, size_t len,
                size_t *consumed);
    int (*write)(void *fs, struct vfs_file *f, const void *buf, size_t len,
                 size_t *consumed);
    int (*seek)(void *fs, struct vfs_file *f, uint64_t off);
    int (*create)(void *fs, const char *path);
    int (*unlink)(void *fs, const char *path);
    int (*mkdir)(void *fs, const char *path);
    int (*readdir)(void *fs, const char *dir, struct vfs_entry *entry, int index);
    int (*flush)(void *fs, struct vfs_file *f);
} fs_ops;

typedef struct vfs_mount {
    const char    *mount_path;  /* "/", "/fat32/", "/mnt/"            */
    uint64_t fs_type;           /* FS_FAT32 or FS_CLONKFS             */
    struct block_device *dev;   /* underlying block device            */
    void *fs;                   /* private filesystem context         */
    fs_ops *ops;                /* method table                       */
} vfs_mount;

typedef struct vfs_file {
    struct vfs_mount *mount;
    uint64_t size;
    uint64_t offset;
    void *fs_handle;            /* per-filesystem handle data         */
} vfs_file;

typedef struct vfs_entry {
    char     name[64];
    uint32_t is_dir;
    uint64_t size;
} vfs_entry;

#define FS_FAT32   1
#define FS_CLONKFS 2
```

### 6. FAT32 (`src/fs/fat32/fat32.h`)

```c
typedef struct {
    uint8_t  jmp[3];
    char     oem[8];
    uint16_t bytes_per_sector;
    uint8_t  sectors_per_cluster;
    uint16_t reserved_sectors;
    uint8_t  num_fats;
    uint16_t root_entries;
    uint16_t total16;
    uint8_t  media;
    uint16_t fat16_size;
    uint16_t sectors_per_track;
    uint16_t num_heads;
    uint32_t hidden_sectors;
    uint32_t total32;
    uint32_t fat_size32;
    uint16_t ext_flags;
    uint16_t fs_version;
    uint32_t root_cluster;
    uint16_t fs_info;
    uint16_t boot_backup;
    uint8_t  reserved[12];
    uint8_t  drive_number;
    uint8_t  reserved1;
    uint8_t  boot_sig;
    uint32_t volume_id;
    char     volume_label[11];
    char     fs_type_str[8];
    /* plus the 64-byte boot-code / 0x55 0xAA at offsets 510-511 */
} fat32_bpb;

typedef struct {
    struct block_device *dev;
    fat32_bpb bpb;
    uint64_t fat_start;       /* first FAT sector                        */
    uint64_t root_cluster;
    uint64_t data_start;      /* first data sector                        */
    uint64_t cluster_bytes;
    uint64_t max_cluster;
    uint64_t fat_copies;
    uint64_t next_index;      /* free-cluster allocation hint (write)    */
} fat32_fs;

typedef struct {
    uint32_t start_cluster;
    uint32_t cur_cluster;
    uint32_t cluster_count;
    uint64_t size;            /* file length                              */
} fat32_handle;
```
### 7. ClonkFS (`src/fs/clonkfs/clonkfs.h`)

```c
#define CLONKFS_MAGIC   0x434C4F4E4B4653ULL   /* "CLONKFS" packed */
#define CLONKFS_VERSION 1

typedef struct {
    uint64_t magic;
    uint32_t version;
    uint32_t block_size_log;      /* log2 of data block byte size     */
    uint64_t total_blocks;
    uint64_t superblock_location; /* = 0                                */
    uint64_t bitmap_block;        /* free-space bitmap start block    */
    uint64_t bitmap_blocks;
    uint64_t inode_block;         /* inode area start block            */
    uint64_t inode_blocks;
    uint64_t root_inode;
    uint64_t flags_reserved;
} clonkfs_superblock;

typedef struct {
    uint32_t used       : 1;
    uint32_t is_dir     : 1;
    uint32_t type       : 5;
    uint32_t size_lo    : 24;
    uint64_t size_hi;
    uint64_t first_block;         /* first data block / dir block list */
    uint32_t block_count;
    uint32_t parent_inode;
    uint64_t ctime;
    /* future: permissions, checksums, journal state */
} clonkfs_inode;

typedef struct {
    uint32_t name_len;
    char     name[12];    /* packed 8.3-style, hierarchical later   */
    uint32_t inode;
    uint8_t  kind;        /* MB_FILE / MB_DIR                       */
    uint8_t  reserved[3];
} clonkfs_dir_entry;
```

*(ClonkFS layout above is the starting point; the exact packed layout is finalized in `docs/clonkfs.md` before implementation. ClonkFS uses inode-like metadata so it can grow into large files, hierarchical dirs, permissions, timestamps, and crash-consistency without cloning FAT32.)*

### 8. Self-test

Self-test functions panic on failure, consistent with the existing `pmm_self_test()` / `vm_self_test()` style, and also print a serial heartbeat. Deliberate-failure tests are CLI commands (see Testing).
## Files

### New files

| Path | Purpose |
| ---- | ------- |
| `src/lib/mem.h` | `memcpy`, `memset`, `memcmp` (freestanding helpers) |
| `src/lib/mem.c` | implementations |
| `src/kernel/heap.h` | heap API, block header struct, stats |
| `src/kernel/heap.c` | boundary-tag free-list allocator + PMM/VMM integration + `heap_self_test()` |
| `src/kernel/blockdev.h` | block-device abstraction |
| `src/kernel/blockdev.c` | bounds-checked read/write wrappers |
| `src/drivers/storage/ramdisk.h` | RAM-backed block device |
| `src/drivers/storage/ramdisk.c` | heap-backed RAM block-device read/write |
| `src/fs/vfs.h` | VFS types + public API |
| `src/fs/vfs.c` | mount table, dispatch, path helpers |
| `src/fs/fat32/fat32.h` | FAT32 structures |
| `src/fs/fat32/fat32.c` | FAT32 filesystem implementation |
| `src/fs/clonkfs/clonkfs.h` | ClonkFS on-disk + API types |
| `src/fs/clonkfs/clonkfs.c` | ClonkFS implementation |
| `tools/make_fat32_image.py` | host-side stdlib script to generate a small FAT32 image for embedding |
| `src/boot/fat32_image.h` | generated byte-array from the above tool |
| `docs/memory.md` | memory architecture (PMM/VMM/heap layout) |
| `docs/heap.md` | allocator design, metadata, usage |
| `docs/pagefault.md` | error-code decode + register diagnostics |
| `docs/vfs_blockdev.md` | block-device + VFS design |
| `docs/fat32.md` | FAT32 implementation notes |
| `docs/clonkfs.md` | ClonkFS specification |

### Modified files

| Path | Change |
| ---- | ------ |
| `GNUmakefile` | add new `.c` sources to `C_SOURCES`; add `fat32img` target to regenerate the embedded image |
| `src/abi/syscall.h` | preserve syscall IDs 1–4 and define the filesystem ABI, flags, limits, directory entries, and errors |
| `src/kernel/usercopy.c/.h` | validate user mappings and copy user data through bounded kernel buffers |
| `src/kernel/userfs.c/.h` | implement VFS-backed filesystem syscalls and the kernel-owned 16-slot descriptor table |
| `src/kernel/usermode.c` | dispatch filesystem syscalls and close handles during userspace teardown |
| `src/kernel/vmm.c/.h` | validate user-writable ranges across every page-table level |
| `src/fs/vfs.c/.h` | provide truncate/EOF/error semantics and mount-relative path dispatch |
| `src/fs/fat32.c` | implement the required truncate, directory iteration, and file/directory operations |
| `src/userspace/init.c` | add bounded filesystem shell commands and syscall boundary self-tests |
| `src/kernel/main.c` | call `heap_init()` after `vm_init()`; auto-run `heap_self_test()`; register new CLI commands |
| `README.md`, `implementation_plan.md` | document the implemented syscall ABI, commands, limits, storage model, and remaining work |
| `src/kernel/panic.h` | add `cpu_reg_frame` + `pf_decode`; extend `kernel_panic_page_fault` signature |
| `src/kernel/panic.c` | decode error-code bits; render Present/Write/User/Instruction/Reserved + register columns on page-fault screen |
| `src/arch/x86_64/idt.c` | build `cpu_reg_frame` from saved ISR registers (`stack[0..14]`), keep CR2 read, pass frame to `kernel_panic_page_fault` |
| `src/arch/x86_64/isr.s` | capture fault-time RSP (derived = saved stack pointer + 15 GPRs + 32-byte hw frame) if straightforward; otherwise document approximate RSP. Kept minimal to avoid regression |
| `src/drivers/keyboard/keyboard.c` | register/dispatch new CLI commands |
| `src/lib/string.h`/`.c` | add `strcpy`/`strcat`/`strrchr` if path handling needs them |

## Functions

### Heap (`src/kernel/heap.c`)

| Name | File | Purpose |
| ---- | ---- | ------- |
| `void heap_init(void)` | `heap.c` | carve the heap virtual region, seed an empty free list; panic if impossible |
| `void *kmalloc(size_t)` | `heap.c` | allocate >= size bytes, 16-aligned, first-fit with boundary-tag coalescing |
| `void *kcalloc(n, el)` | `heap.c` | `memset(kmalloc(n*el), 0, ..)` with overflow check |
| `void *krealloc(p, ns)` | `heap.c` | grow/shrink; copy old contents; free old |
| `void kfree(void *p)` | `heap.c` | validate magic, coalesce prev/next free blocks, re-insert |
| `void heap_get_stats(out)` | `heap.c` | fill stats struct |
| `void heap_self_test(void)` | `heap.c` | exhaustive checks (see Testing) |

### Page fault (`panic.c`, `idt.c`)
- `void decode_page_error(uint64_t, pf_decode*)` — `panic.c`
- `void kernel_panic_page_fault(...)` — extended existing function
- `exception_handler_noerr/err` — modified to fill `cpu_reg_frame`

### Block device
- `int blockdev_read(...)`, `int blockdev_write(...)` — bounds + delegate
- `int ramdisk_create(...)`, `void ramdisk_destroy(...)` — `ramdisk.c`

### VFS (`vfs.c`)
`vfs_init`, `vfs_mount`, `vfs_open`, `vfs_close`, `vfs_read`, `vfs_write`, `vfs_seek`, `vfs_create`, `vfs_unlink`, `vfs_mkdir`, `vfs_readdir`, `vfs_list`.

### FAT32 (`fat32.c`)
Read-only: `fat32_mount`, `fat32_open`, `fat32_read`, `fat32_seek`, `fat32_readdir`, `fat32_find`, `cluster_to_sector`, `read_chain`, `is_eoc`, `read_fat`. Helpers: `cluster_to_sector`, `read_chain`, `is_eoc`, `read_fat`.
Write later: `fat32_format`, `fat32_write`, `fat32_create`, `fat32_unlink`, `fat32_mkdir`, `fat32_truncate`, `write_fat`.

### ClonkFS (`clonkfs.c`)
`clonkfs_format`, `clonkfs_mount`, `clonkfs_create`, `clonkfs_write`, `clonkfs_read`, `clonkfs_list`, `clonkfs_delete`.

## Classes

This is a C codebase — there are **no C++ classes**. The function-pointer structural analogues are `fs_ops` (VFS vtable), `block_device` (provider interface), and the state structs (`heap_block`, `fat32_fs`, `clonkfs_superblock`). **Do not rename `.c` files or convert to C++** per `AGENTS.md`. No existing module is removed; internal `fat32_handle`/ClonkFS layout may be adjusted as specs are finalized.
## Dependencies

- **No external libraries or packages.** The kernel stays freestanding.
- New helper `src/lib/mem.[ch]` implements `memcpy`/`memset`/`memcmp` because libc is unavailable.
- `tools/make_fat32_image.py` uses only the Python `struct` stdlib; its committed output array (`src/boot/fat32_image.h`) needs no runtime library.
- Reuses existing PMM / VMM / IDT / panic / string subsystems entirely. No new build toolchains.

## Testing

Build/run cycle after each milestone:

```text
make clean
make
make run            # QEMU: boot runs self-tests, prints to serial + framebuffer
```

Automated boot self-tests (headless-friendly serial heartbeat):
- `heap_self_test()` runs automatically after `vm_self_test()` in `main.c`.
- Coverage: small alloc, large alloc, many allocs, free + reuse, deterministic random pattern, `kmalloc(0)` → NULL, 16-byte alignment, `kcalloc` zero init, `krealloc` preserves data, OOM returns NULL without corrupting.
- `selftest` CLI command re-runs all; results printed to framebuffer and serial.

Deliberate-fault tests (manual CLI, must panic visibly):
- `pfault` — dereference an unmapped virtual address → verify page-fault screen shows fault address, CR2-derived address, decoded `Present: No / Write: No / User: No / Reserved: No / Instruction: No`, and register dump.
- `pfaultw` — write to a read-only mapping → `Write: Yes`.
- `badmalloc` — huge overflow allocation → `kmalloc` returns NULL gracefully (no corruption).

FAT32:
- `mount /` against embedded pre-generated FAT32 image; `ls` lists root; `cat` reads a known file; `vfs_list` returns expected sizes.
- `mountbad` loads a corrupted image (broken FAT chain / bad BPB tag) and verifies a diagnostic panic rather than silent corruption.
- RAM-disk write test: format, create file, write, read back, `ls`, delete → verify byte round-trip.

ClonkFS:
- `mbfmt` (format RAM disk), `mbmount`, `mkdir`, `create`, `write`, `read`, `list`, `delete`; corrupt a superblock magic to verify clean mount failure.
- `fill` — full-disk exhaustion → graceful error, no corruption.

QEMU specifics: the standard ISO uses the Limine RAM disk. A separate
AHCI-marked ISO attaches only the generated disposable FAT32 test image to an
ICH9 controller, selects it as the root, and refuses RAM-disk fallback.
Physical SATA hardware and other controllers remain unvalidated.

## Implementation Order

1. `src/lib/mem.[ch]` (`memcpy`/`memset`/`memcmp`) — pure helpers.
2. Heap subsystem (`heap.h`/`heap.c`): boundary-tag free list + PMM/VMM integration; build.
3. `heap_self_test` + auto-run on boot + `heap`/`mem`/`selftest` CLI wiring; build + QEMU.
4. Page-fault diagnostics: `panic.c`/`.h` decode + register frame; `idt.c` supplies registers; `isr.s` RSP capture (if safe); `pfault`/`pfaultw`/`badalloc` commands; build + QEMU.
5. Block-device abstraction + RAM disk; build + minimal serial self-test.
6. VFS (`vfs.c`) layered on block devices; dispatcher; build.
7. FAT32 read-only: BPB parse, validation, FAT read, cluster→sector, root traversal, 8.3 lookup, file read, readdir; QEMU check against embedded image (`mount`, `ls`, `cat`).
8. FAT32 write: format, free-cluster alloc, create, write, truncate, delete, mkdir (root + one-level dirs); QEMU round-trip.
9. ClonkFS spec (`docs/clonkfs.md`) finalized; implement format/mount/create/write/read/list/delete; corrupt-input tests.
10. Integration pass: `make clean && make`; boot; run full self-test battery + CLI suites; update `docs/*` and `README.md`; commit in focused reviewable stages.

## Userspace ABI: descriptors, pipes, processes, and time (2026-11-30)

The kernel now exposes a generalized 16-slot descriptor table. Descriptors are
1-based: fd 1/2/3 are standard input/output/error console handles and
filesystem or pipe allocations begin at fd 4. File descriptions are
reference-counted, so `DUP2` and process spawning can share them safely.

New syscalls:

```text
19 PIPE       uint64_t fds[2] output
20 DUP2       old fd, new fd
21 READ_FD    fd, buffer, length
22 WRITE_FD   fd, buffer, length
23 GETPROCS   clonk_process_info[8], capacity
24 KILL       pid, signal (terminate-only)
25 GETTIME    clonk_time_info*, 0
```

`SPAWN` inherits every in-use non-reserved descriptor. `KILL` accepts signals
1..31 but only implements termination; it rejects pid 0, pid 1, and self-kills.
`GETPROCS` reports pid, parent pid, state, tty, and exit status for at most
eight processes. `GETTIME` combines the Limine boot timestamp with PIT ticks
at 100 Hz. `CLONK_FS_OPEN_APPEND` was added so `>>` does not need a seek
syscall.

The `/init` shell now supports `<`, `>`, `>>`, and `|`. Pipelines run their
stages sequentially rather than concurrently: each stage completes with its
stdout attached to one bounded, nonblocking 4 KiB kernel pipe, then the next
stage reads that pipe as stdin. Output beyond the pipe capacity is not retried.
Standard input and output are saved and restored around every command line so
a failed redirection cannot detach the prompt from the console. File filters
such as `cat`, `wc`, `grep`, `sort`, `head`, and `tail` read standard input
when no file path is supplied.

New shell commands: `ps`, `kill PID [SIGNAL]`, `date`, and `spawn PATH
[ARG...]`. `spawn` starts an ELF without waiting and is useful with `ps` and
`kill`. A small `IDLE.ELF` test program was added to the FAT32 fixture to give
terminate-only `kill` a stable target.

QEMU verification (2026-11-30):

- New `test_abi.py` verified help, `ps`, `date`, file redirection, append
  redirection, input redirection, `cat | wc`, `cat | grep`, `seq | tail`,
  `spawn`, no-such-process `kill`, and zombie state after a real `kill`.
- All existing regressions passed: argv, command batch, kernel-shell relative
  paths, per-process CWD, pwd/cd, relative paths, rm debug, scheduler `run`,
  virtual terminals, and userspace pwd/cd.
- The keyboard driver was corrected to apply Shift to punctuation as well as
  letters, which is required to type `>` and `|` on real hardware.

## Unix parity utilities: time, waiting, and byte inspection (2026-11-30)

Four more `/init` utilities were added on top of the descriptor and time ABI:

```text
uptime           Report uptime as days and zero-padded HH:MM:SS
sleep SECONDS    Yield until GETTIME uptime_ticks advances by SECONDS * rate
tee [-a] FILE... Copy stdin to stdout and to one or more files
hexdump [FILE]   Print 16-byte offset/hex/ASCII rows (stdin when FILE omitted)
```

`sleep` polls `GETTIME` and calls `YIELD` while waiting, so it uses the real
100 Hz PIT tick count instead of a fabricated delay. It rejects non-numeric or
overflowing durations. `tee` uses `CLONK_FS_OPEN_APPEND` for `-a` and otherwise
truncates; it chunks file writes at the kernel's 512-byte transfer limit.
`hexdump` follows the familiar `hexdump -C` layout with a final total-length
line. The date and uptime clocks now use zero padding, so single-digit fields
render as `01` rather than ` 1`.

QEMU verification (2026-11-30):

- New `test_parity2.py` checked help text, `uptime` formatting, a timed
  `sleep 2`, `tee` and `tee -a` through pipelines, `hexdump` of a file and of
  stdin via `<`, and `hexdump` offsets across two 16-byte rows.
- All 12 QEMU regressions passed after the change, including the ABI, argv,
  command, kernel-shell, CWD, path, rm, scheduler, tty, and parity scripts.

## Unix parity utilities: line comparison and text shaping (2026-11-30)

The next shell-only batch adds four sorted/text utilities with no new kernel
ABI:

```text
comm FILE1 FILE2          Compare sorted files: unique-A, unique-B, common
join FILE1 FILE2          Join sorted files on the first blank-delimited field
fold [-w WIDTH] [FILE]    Byte-fold lines to WIDTH (default 80)
expand [-t TABSTOP] [FILE] Expand tabs to spaces at TABSTOP (default 8)
```

`comm` and `join` reuse the existing `next_line` and `compare_slices` helpers
and the two 16 KiB text buffers. `join` is deliberately one-to-one: repeated
keys are not cross-produced, and unmatched lines are skipped. `fold` is a byte
fold rather than word wrapping; `expand` resets its column counter at each
newline. Both read stdin when no file is supplied.

QEMU verification (2026-11-30):

- New `test_parity3.py` checked `comm`'s three columns, `join` on tab-separated
  sorted files, `fold -w 4` from both a file and a pipeline, and `expand -t 4`
  from both a file and a pipeline.
- All 13 QEMU regressions pass after the change.

## Shell-only parity and filesystem correctness fixes (2026-12-01)

The next batch stayed entirely in `/init` and added five small utilities:

```text
tac [FILE]                    Print lines in reverse order
paste FILE1 FILE2             Merge two files line by line with a tab
unexpand [-t TABSTOP] [FILE]  Convert leading space runs back to tabs
true / false                  No-output status placeholders
```

`tac` reuses the line-offset arrays from `sort`; `paste` interleaves two files
until both are exhausted; `unexpand` tracks the column so it only converts
space runs that land on a tab stop. At this point `true` and `false` produced
no output but did not yet set an exit status; that was added in the later
shell exit-status milestone.

Two real bugs found during verification were also fixed:

- The `/init` filesystem self-test opened only the non-reserved descriptor
  slots but still closed all slots, calling `fs_close(0)` on unused entries and
  always reporting failure. The close loop now uses the same bound as the
  open loop.
- FAT32 directory entries beyond the first cluster stored the *current*
  cluster in `find_ctx.parent_cluster` while `entry_offset` was absolute.
  `f32_read_dir_entry`/`f32_write_dir_entry` then skipped past the end of the
  FAT chain, so unlinking such a file failed with I/O error. `find_ctx` now
  records the directory's base cluster, and the callback uses it for every
  open/create/unlink/rmdir/mkdir lookup.

QEMU verification (2026-12-01):

- New `test_parity4.py` checked `tac` from a file and a pipeline, `paste`,
  an `expand` → `unexpand` tab round trip from both a file and a pipeline,
  and that `true`/`false` precede a normal command without output.
- Both boot-time self-tests now report passed on ClonkFS and on FAT32/AHCI.
- All 14 QEMU regression scripts pass.

## Unix parity options for filtering and sorting (2026-12-02)

This batch kept the work in `/init` but filled in the option gaps that made
the existing text tools awkward to use:

```text
grep [-ivncl] PATTERN FILE...  -i ignore case, -v invert, -n line numbers,
                               -c match count, -l files with matches
sort [-nruf] [FILE]            -n numeric, -r reverse, -u unique, -f fold case
uniq [-cdui] [FILE]            -c prefix counts, -d duplicates only,
                               -u unique only, -i ignore case
cut [-s] [-d DELIM] -f LIST [FILE]  -f accepts 1, 1,3, 2-4, 3-
```

`grep` now prefixes `path:` when more than one file is given, matching normal
shell behavior. An empty pattern matches every line. `sort -n` parses optional
signs and surrounding whitespace, treating non-numeric lines as zero; `-u`
removes adjacent equal keys after the sort. `uniq -c` uses the conventional
seven-character count column. `cut -f` accepts comma-separated fields and
ranges, emits selected fields in input order, prints lines with no delimiter
unchanged, and skips them with `-s`.

QEMU verification (2026-12-02):

- New `test_parity5.py` checked numeric/reverse/unique/fold sorting, all four
  `uniq` modes including padded counts, `grep` inversion, numbering, counting,
  case folding, and multi-file prefixes, plus `cut` field lists, ranges, and
  `-s` on lines without a delimiter.
- All 15 QEMU regression scripts pass.

## Numeric and path inspection utilities (2026-12-02)

The next shell-only batch added five small commands that make arithmetic,
byte inspection, and path handling easier without new kernel ABI:

```text
factor NUMBER...   Print prime factors (trial division, up to 10^12)
expr A OP B        Integer arithmetic: + - * / % and = != < <= > >=
expr LENGTH STRING Print the byte length of STRING
od [-c] [FILE]     Dump bytes as octal (default) or characters (-c)
realpath PATH...   Print normalized absolute paths
unlink FILE        Remove one file without tree recursion
```

`factor` reports invalid input per argument and refuses numbers above
`FACTOR_MAX` rather than guessing primality outside the trial-division range.
`expr` uses 128-bit intermediates for `+`, `-`, and `*` so signed overflow is
reported instead of wrapping; division and modulo check for zero and the
`INT64_MIN / -1` case. `od` shares the existing 16 KiB stream buffer with the
other text tools. `realpath` reuses the shell's `resolve_shell_path`
normalizer, which collapses `.` and `..`, and it verifies the result exists
before printing it. `unlink` is the single-file form of `rm`.

QEMU verification (2026-12-02):

- New `test_parity6.py` checked multi-argument `factor`, arithmetic and
  comparison `expr`, `expr length`, octal and character `od` output,
  normalization through `realpath`, and `unlink` on both files and directories.
- All 16 QEMU regression scripts pass.

## Shell exit status and control flow (2026-12-02)

The shell now tracks a command exit status and uses it to chain commands:

```text
test EXPR / [ EXPR ]   Evaluate a conditional expression
;                      Always run the next command
&&                     Run the next command only on success (status 0)
||                     Run the next command only on failure (non-zero)
```

`command_status` holds the status of the most recently executed command.
Filesystem and redirection failures, unknown commands, usage errors, and
`false` set it non-zero; `true`, successful commands, and satisfied tests set
it to zero. `exec` now propagates the waited child's exit status, so
`exec /EXIT.ELF || echo failed` observes status 42 from the child.

`test` supports path checks (`-e`, `-f`, `-d`), string checks (`-z`, `-n`,
`=`, `!=`), integer comparisons (`-eq`, `-ne`, `-lt`, `-le`, `-gt`, `-ge`),
single-string truth, and `!` negation. `[` is the same evaluator with a
required trailing `]`. Path checks open the target and use `fs_readdir` to
distinguish a directory from a regular file; they do not add a new stat
syscall.

Control operators are split left to right at the top level before each
segment is handed to the existing pipeline/redirection executor. A skipped
segment does not execute and leaves the previous status untouched, so
`false && echo skipped || echo recovered` prints only `recovered`.

QEMU verification (2026-12-02):

- New `test_parity7.py` checked every `test`/`[` operator form, missing `]`,
  `&&`/`||` short-circuiting, `;` sequencing, mixed chains, and failure status
  from invalid or missing ELF paths.
- New `test_shell_exec_status.py` ran against the FAT32/AHCI image and verified
  exact child-status propagation for status 0 and status 42, including chains
  such as `true && exec /HELLO.ELF && echo chain-zero`.
- All 18 QEMU regression scripts pass; both boot-time self-tests pass on
  ClonkFS and FAT32/AHCI.

## Conditional blocks in the shell (2026-12-02)

`if` supports `elif` chains, an optional `else`, and nesting, in both forms:

```text
if COND; then CMD...; elif COND; then CMD...; else CMD...; fi
```

```text
if COND
then
    CMD...
elif COND
then
    CMD...
else
    CMD...
fi
```

The multi-line form is driven by `control_block_complete`, which normalizes
the input and counts `if` versus `fi` tokens; until the count balances, the
shell prompts with `> ` and appends each line to a 2 KiB `control_buffer`.
Single-line and multi-line input converge on `execute_control_block`, which
splits the block into `;`/newline separated statements with
`split_control_statements`.

A normalization pass (`normalize_control_statements`) then splits control
keywords away from any inline remainder, so `then echo hi` becomes the two
tokens `then` and `echo hi`. The normalized token list is parsed recursively:
`execute_if_construct` evaluates `if`/`elif` clauses in order, while
`execute_statement_list` walks a branch body, recursively consumes nested
`if` constructs, and stops at `else`/`elif`/`fi`. When a branch is skipped,
the recursive walk still parses nested constructs so their `fi` tokens are
consumed rather than mistaken for the outer terminator.

Conditions and branch bodies are passed back through `execute_line`, so they
inherit pipelines, `<`/`>`/`>>` redirection, `test`/`[`, and `&&`/`||`
chaining. `if` records the status of the last branch command it ran; if no
branch command runs (for example `if false; then echo x; fi`) it sets status 0.
Statements after `fi` on the same line are executed in order.

Limitations are explicit rather than silent:

- `elif` requires a condition and a `then`.
- A `fi` followed directly by a control operator is not parsed as a compound
  command; use a `;` before any trailing command, which the statement splitter
  already handles.

QEMU verification (2026-12-02):

- `test_if.py` checks single-line true/false branches, `else`, multiple
  commands in a branch, `[` conditions, `&&` inside conditions and bodies,
  pipelines inside branches, elif chains (including a middle clause that
  matches), inline and multi-line nesting, split multi-line input,
  file-existence conditions, and trailing commands after `fi`.
- All 19 QEMU regression scripts pass; both boot-time self-tests still pass on
  ClonkFS and FAT32/AHCI.

## Deferred / Honest limitations

- Pipeline stages are sequential, not concurrent. A stage that writes more
  than 4 KiB before the next stage runs will lose the excess output because
  kernel pipes are bounded and writes are nonblocking.
- Signals are terminate-only. Catchable handlers, `SIGINT`/`SIGSTOP` behavior,
  job control, and process groups remain unimplemented.
- `ps` is capped at eight entries to match the current process table.
- `uptime` intentionally omits user counts and load averages because Clonk has
  neither user accounts nor a load-average sampler; printing them would be fake.
- `tee`, `hexdump`, `fold`, `expand`, `tac`, and `unexpand` buffer at most
  16 KiB, matching the other text filters. Console stdin has no EOF signal,
  so running `tee FILE` interactively without a pipe or `<` redirection
  returns immediately instead of waiting for input.
- `true` and `false` set exit status 0 and 1 respectively. `if`/`then`/`elif`/
  `else`/`fi` (including nesting) now exists, but `while`, `for`, `case`, `$?`,
  `{ ... }` grouping, and subshell syntax remain unimplemented. Quoting is not
  implemented, so an argument cannot contain spaces and operators are always
  interpreted as shell syntax.
- `sort` is an insertion sort over at most 1024 lines from a 16 KiB buffer.
  It is intended for small shell pipelines, not large datasets.
- `cut` selects at most 256 fields; higher field numbers in a list are ignored.
- `factor` uses trial division and rejects inputs above 10^12 instead of
  pretending to factor arbitrary 64-bit values.
- `expr` is integer-only (plus `length`) and has no parenthesized or chained
  expressions. `realpath` requires the target to exist and has no symbolic
  links to resolve.
- ClonkFS directories currently occupy a single data block. Creating enough
  new root entries to fill that block fails with a filesystem I/O error;
  multi-block directory growth remains future work.
- `join` is one-to-one and does not cross-produce duplicate keys.
- Long filenames: optional, only if time permits; default to clean 8.3 that can be extended (`docs/fat32.md`).
- Other physical storage/controller drivers and configurations beyond the
  tested QEMU ICH9 AHCI setup remain deferred and unvalidated.
- FAT32 multi-FAT mirroring write policy: reads always checked across copies; writes may update only a single copy in the first pass (documented).
- Heap fragmentation: first-fit + forward/backward coalescing mitigates; a dedicated bump region is not implemented.
- RSP on the page-fault screen is derived from the saved ISR frame (approximate); labels will be explicit so the value is not misleadingly presented as exact.
- All hardening is validated only in QEMU; physical-hardware behavior is deferred.