#ifndef CLONK_SYSCALL_ABI_H
#define CLONK_SYSCALL_ABI_H

#include <stdint.h>

#define CLONK_SYS_WRITE 1
#define CLONK_SYS_EXIT  2
#define CLONK_SYS_READ  3
#define CLONK_SYS_CLEAR 4

#define CLONK_SYS_FS_OPEN   5
#define CLONK_SYS_FS_READ   6
#define CLONK_SYS_FS_WRITE  7
#define CLONK_SYS_FS_READDIR 8
#define CLONK_SYS_FS_CLOSE  9
#define CLONK_SYS_FS_MKDIR  10
#define CLONK_SYS_FS_UNLINK 11
#define CLONK_SYS_FS_RMDIR  12
#define CLONK_SYS_SPAWN     13
#define CLONK_SYS_WAIT      14
#define CLONK_SYS_YIELD     15
#define CLONK_SYS_GETPID    16
#define CLONK_SYS_GETCWD    17
#define CLONK_SYS_CHDIR     18

#define CLONK_SYS_PIPE      19
#define CLONK_SYS_DUP2      20
#define CLONK_SYS_READ_FD   21
#define CLONK_SYS_WRITE_FD  22
#define CLONK_SYS_GETPROCS  23
#define CLONK_SYS_KILL      24
#define CLONK_SYS_GETTIME   25
#define CLONK_SYS_PANIC     26

/* SPAWN: RDI = path, RSI = argv pointer array (optional), RDX = argc. */
/* PIPE:  RDI = user uint64_t fds[2]; returns 0 and fills read/write fds. */
/* DUP2:  RDI = old fd, RSI = new fd. */
/* READ_FD/WRITE_FD: RDI = fd, RSI = buffer, RDX = length. */
/* GETPROCS: RDI = user clonk_process_info array, RSI = capacity. */
/* KILL: RDI = pid, RSI = signal. Only terminate-style signals are supported. */
/* GETTIME: RDI = user clonk_time_info pointer, RSI = 0. */

#define CLONK_PROCESS_ERR_INVALID  (-1)
#define CLONK_PROCESS_ERR_PATH     (-2)
#define CLONK_PROCESS_ERR_NOT_FOUND (-3)
#define CLONK_PROCESS_ERR_IS_DIRECTORY (-4)
#define CLONK_PROCESS_ERR_NO_MEMORY (-8)
#define CLONK_PROCESS_ERR_LIMIT    (-11)
#define CLONK_PROCESS_ERR_IO       (-12)
#define CLONK_PROCESS_ERR_IMAGE_LIMIT (-14)

#define CLONK_FS_OPEN_READ      0x01U
#define CLONK_FS_OPEN_WRITE     0x02U
#define CLONK_FS_OPEN_CREATE    0x04U
#define CLONK_FS_OPEN_TRUNCATE  0x08U
#define CLONK_FS_OPEN_APPEND    0x10U

#define CLONK_FS_MAX_PATH       256U
#define CLONK_FS_MAX_TRANSFER  512U
#define CLONK_FS_HANDLE_LIMIT   16U
#define CLONK_FS_DIRENT_NAME_MAX 64U

/* Descriptors 1-3 are reserved for standard input/output/error. */
#define CLONK_FD_STDIN       1U
#define CLONK_FD_STDOUT      2U
#define CLONK_FD_STDERR      3U
#define CLONK_FD_RESERVED    3U
#define CLONK_FD_MAX         CLONK_FS_HANDLE_LIMIT
#define CLONK_PIPE_CAPACITY  4096U

#define CLONK_FS_TYPE_FILE 0U
#define CLONK_FS_TYPE_DIR  1U

typedef struct clonk_fs_dirent {
    char name[CLONK_FS_DIRENT_NAME_MAX];
    uint32_t type;
} clonk_fs_dirent;

#define CLONK_FS_ERR_INVALID       (-1)
#define CLONK_FS_ERR_PATH          (-2)
#define CLONK_FS_ERR_NOT_FOUND     (-3)
#define CLONK_FS_ERR_NOT_DIRECTORY (-4)
#define CLONK_FS_ERR_IS_DIRECTORY  (-5)
#define CLONK_FS_ERR_EXISTS        (-6)
#define CLONK_FS_ERR_READ_ONLY     (-7)
#define CLONK_FS_ERR_NO_MEMORY     (-8)
#define CLONK_FS_ERR_NO_SPACE      (-9)
#define CLONK_FS_ERR_BAD_HANDLE    (-10)
#define CLONK_FS_ERR_LIMIT         (-11)
#define CLONK_FS_ERR_IO            (-12)
#define CLONK_FS_ERR_OPERATION     (-13)
#define CLONK_FS_ERR_NOT_EMPTY     (-14)

#define CLONK_SIG_TERM 15U
#define CLONK_SIG_KILL 9U

#define CLONK_PROC_STATE_READY   1U
#define CLONK_PROC_STATE_RUNNING 2U
#define CLONK_PROC_STATE_BLOCKED 3U
#define CLONK_PROC_STATE_ZOMBIE  4U
#define CLONK_PROCESS_INFO_LIMIT 8U

typedef struct clonk_process_info {
    uint64_t pid;
    uint64_t parent_pid;
    uint32_t state;
    uint32_t tty;
    int64_t exit_status;
} clonk_process_info;

typedef struct clonk_time_info {
    int64_t unix_seconds;
    uint64_t nanoseconds;
    int64_t boot_timestamp;
    uint64_t uptime_ticks;
    uint32_t tick_rate_hz;
} clonk_time_info;

#define CLONK_SPAWN_MAX_ARGC 32U
#define CLONK_SPAWN_MAX_ARG_LEN 255U
#define CLONK_SPAWN_MAX_ARG_BYTES 4096U
#define CLONK_SPAWN_STACK_LIMIT 65536U

#endif
