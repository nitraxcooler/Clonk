//! Process table, scheduler, and wait/kill primitives.
//!
//! Rust port of `src/kernel/process.c`.

use core::ffi::{c_char, c_void};
use core::ptr;

use crate::elf::elf_load_user;
use crate::heap::{kfree, kmalloc};
use crate::kpanic::kernel_panic;
use crate::mem::{memcpy, memset};
use crate::vmm::{
    vm_destroy_address_space, vm_get_active_pml4, vm_get_physical_in, vm_phys_to_virt,
    vm_switch_address_space, vm_user_range_writable,
};

const PROCESS_TABLE_LIMIT: usize = 8;
const PROCESS_KERNEL_STACK_SIZE: u64 = 16384;
const PROCESS_FRAME_WORDS: usize = 20;
const PROCESS_FRAME_RAX: usize = 14;
const PROCESS_FRAME_RIP: usize = 15;
const PROCESS_FRAME_CS: usize = 16;
const PROCESS_FRAME_RFLAGS: usize = 17;
const PROCESS_FRAME_RSP: usize = 18;
const PROCESS_FRAME_SS: usize = 19;

const CLONK_VT_COUNT: u32 = 4;
const CLONK_VT_KERNEL: u32 = 0;
const CLONK_VT_USER: u32 = 1;

const CLONK_FS_MAX_PATH: usize = 256;
const CLONK_SPAWN_MAX_ARGC: usize = 32;
const CLONK_SPAWN_MAX_ARG_LEN: usize = 255;
const CLONK_SPAWN_STACK_LIMIT: usize = 4096;
const USER_STACK_TOP: u64 = 0x0000_7FFF_FFFF_E000;
const USER_STACK_BOTTOM: u64 = USER_STACK_TOP - 4 * 4096;

const CLONK_PROCESS_ERR_INVALID: i64 = -1;
const CLONK_PROCESS_ERR_PATH: i64 = -2;
const CLONK_PROCESS_ERR_NOT_FOUND: i64 = -3;
const CLONK_PROCESS_ERR_NO_MEMORY: i64 = -8;
const CLONK_PROCESS_ERR_LIMIT: i64 = -11;

const CLONK_PROC_STATE_READY: u32 = 1;
const CLONK_PROC_STATE_RUNNING: u32 = 2;
const CLONK_PROC_STATE_BLOCKED: u32 = 3;
const CLONK_PROC_STATE_ZOMBIE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WaitQueue {
    pub entries: [u64; PROCESS_TABLE_LIMIT],
    pub count: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ClonkProcessInfo {
    pid: u64,
    parent_pid: u64,
    state: u32,
    tty: u32,
    exit_status: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessTask {
    pid: u64,
    parent_pid: u64,
    address_space: u64,
    kernel_stack: u64,
    kernel_stack_top: u64,
    saved_frame: *mut u64,
    filesystem: *mut c_void,
    cwd: [u8; CLONK_FS_MAX_PATH],
    tty: u32,
    state: u32, // process_state
    wait_reason: u32,
    _pad: u32,
    wait_user_buffer: u64,
    wait_char: u8,
    wait_char_ready: bool,
    _pad2: [u8; 6],
    exit_status: i64,
    wait_pid: u64,
    wait_status_address: u64,
    wait_claimed: bool,
    _pad3: [u8; 7],
}

const PROCESS_FREE: u32 = 0;
const PROCESS_READY: u32 = 1;
const PROCESS_RUNNING: u32 = 2;
const PROCESS_BLOCKED: u32 = 3;
const PROCESS_ZOMBIE: u32 = 4;

const WAIT_NONE: u32 = 0;
const WAIT_KEYBOARD: u32 = 1;

extern "C" {
    fn arch_set_kernel_stack(stack_top: u64);
    fn arch_kernel_stack_top() -> u64;
    fn keyboard_set_user_mode(active: bool);
    fn process_return_to_kernel() -> !;
    fn userfs_create_context() -> *mut c_void;
    fn userfs_inherit_context(parent: *mut c_void) -> *mut c_void;
    fn userfs_destroy_context(context: *mut c_void);
}

static mut PROCESS_TABLE: [ProcessTask; PROCESS_TABLE_LIMIT] = unsafe { core::mem::zeroed() };
static mut KEYBOARD_WAIT_QUEUES: [WaitQueue; CLONK_VT_COUNT as usize] = [WaitQueue { entries: [0; PROCESS_TABLE_LIMIT], count: 0 }; CLONK_VT_COUNT as usize];
static mut DEFERRED_STACKS: [u64; PROCESS_TABLE_LIMIT] = [0; PROCESS_TABLE_LIMIT];
static mut DEFERRED_STACK_COUNT: usize = 0;
static mut KERNEL_ADDRESS_SPACE: u64 = 0;
static mut NEXT_PROCESS_ID: u64 = 1;
static mut CURRENT_PROCESS: i32 = -1;
static mut SCHEDULER_CURSOR: i32 = -1;
static mut RESCHEDULE_PENDING: bool = false;

#[inline]
unsafe fn irq_save_disable() -> u64 {
    let flags: u64;
    core::arch::asm!("pushfq", "pop {}", "cli", out(reg) flags);
    flags
}
#[inline]
unsafe fn irq_restore(flags: u64) {
    core::arch::asm!("push {}", "popfq", in(reg) flags);
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_init(queue: *mut WaitQueue) {
    if queue.is_null() { return; }
    ptr::write_bytes(queue as *mut u8, 0, core::mem::size_of::<WaitQueue>());
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_add(queue: *mut WaitQueue, pid: u64) -> bool {
    if queue.is_null() || pid == 0 { return false; }
    let q = &mut *queue;
    let mut i = 0usize;
    while i < q.count { if q.entries[i] == pid { return false; } i += 1; }
    if q.count >= PROCESS_TABLE_LIMIT { return false; }
    q.entries[q.count] = pid;
    q.count += 1;
    true
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_remove(queue: *mut WaitQueue, pid: u64) -> bool {
    if queue.is_null() || pid == 0 { return false; }
    let q = &mut *queue;
    let mut i = 0usize;
    while i < q.count {
        if q.entries[i] == pid {
            let mut j = i + 1;
            while j < q.count { q.entries[j - 1] = q.entries[j]; j += 1; }
            q.entries[q.count - 1] = 0;
            q.count -= 1;
            return true;
        }
        i += 1;
    }
    false
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_wake_one(queue: *mut WaitQueue) -> u64 {
    if queue.is_null() { return 0; }
    let q = &mut *queue;
    if q.count == 0 { return 0; }
    let pid = q.entries[0];
    waitqueue_remove(queue, pid);
    pid
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_wake_all(queue: *mut WaitQueue) {
    if queue.is_null() { return; }
    while (*queue).count != 0 { waitqueue_wake_one(queue); }
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_has_waiters(queue: *const WaitQueue) -> bool {
    !queue.is_null() && (*queue).count != 0
}

#[no_mangle]
pub unsafe extern "C" fn waitqueue_contains(queue: *const WaitQueue, pid: u64) -> bool {
    if queue.is_null() || pid == 0 { return false; }
    let q = &*queue;
    let mut i = 0usize;
    while i < q.count { if q.entries[i] == pid { return true; } i += 1; }
    false
}

unsafe fn find_process(pid: u64) -> *mut ProcessTask {
    if pid == 0 { return ptr::null_mut(); }
    let mut i = 0usize;
    while i < PROCESS_TABLE_LIMIT {
        let t = &mut PROCESS_TABLE[i];
        if t.state != PROCESS_FREE && t.pid == pid { return t as *mut ProcessTask; }
        i += 1;
    }
    ptr::null_mut()
}

unsafe fn defer_kernel_stack(task: *mut ProcessTask) {
    if (*task).kernel_stack != 0 && DEFERRED_STACK_COUNT < PROCESS_TABLE_LIMIT {
        DEFERRED_STACKS[DEFERRED_STACK_COUNT] = (*task).kernel_stack;
        DEFERRED_STACK_COUNT += 1;
        (*task).kernel_stack = 0;
    }
}

unsafe fn find_free_slot() -> i32 {
    let mut i = 1usize;
    while i < PROCESS_TABLE_LIMIT {
        if PROCESS_TABLE[i].state == PROCESS_FREE { return i as i32; }
        i += 1;
    }
    -1
}

unsafe fn write_address_space(address_space: u64, destination: u64, source: *const u8, length: usize) -> bool {
    if !vm_user_range_writable(address_space, destination, length as u64) { return false; }
    let mut i = 0usize;
    while i < length {
        let mut physical = 0u64;
        if !vm_get_physical_in(address_space, destination + i as u64, &mut physical) { return false; }
        let dst = vm_phys_to_virt(physical) as *mut u8;
        ptr::write_volatile(dst, ptr::read(source.add(i)));
        i += 1;
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn process_keyboard_wait_init() {
    let mut tty = 0u32;
    while tty < CLONK_VT_COUNT {
        waitqueue_init(&mut KEYBOARD_WAIT_QUEUES[tty as usize] as *mut WaitQueue);
        tty += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn process_has_keyboard_waiters(tty: u32) -> bool {
    if tty >= CLONK_VT_COUNT { return false; }
    waitqueue_has_waiters(&KEYBOARD_WAIT_QUEUES[tty as usize] as *const WaitQueue)
}

#[no_mangle]
pub unsafe extern "C" fn process_block_current_on_keyboard_wait(user_buffer: u64, frame: *mut u64) -> bool {
    if frame.is_null() || CURRENT_PROCESS < 0 { return false; }
    let current = &mut PROCESS_TABLE[CURRENT_PROCESS as usize];
    if current.state != PROCESS_RUNNING || current.tty >= CLONK_VT_COUNT { return false; }
    let flags = irq_save_disable();
    if !waitqueue_add(&mut KEYBOARD_WAIT_QUEUES[current.tty as usize] as *mut WaitQueue, current.pid) {
        irq_restore(flags);
        return false;
    }
    current.state = PROCESS_BLOCKED;
    current.wait_reason = WAIT_KEYBOARD;
    current.wait_user_buffer = user_buffer;
    current.wait_char_ready = false;
    current.saved_frame = frame;
    RESCHEDULE_PENDING = true;
    irq_restore(flags);
    true
}

#[no_mangle]
pub unsafe extern "C" fn process_wake_keyboard_waiter(tty: u32, character: c_char) {
    if tty >= CLONK_VT_COUNT || !waitqueue_has_waiters(&KEYBOARD_WAIT_QUEUES[tty as usize] as *const WaitQueue) { return; }
    let pid = waitqueue_wake_one(&mut KEYBOARD_WAIT_QUEUES[tty as usize] as *mut WaitQueue);
    let task = find_process(pid);
    if task.is_null() || (*task).state != PROCESS_BLOCKED || (*task).wait_reason != WAIT_KEYBOARD { return; }
    let ch = character as u8;
    let copied = write_address_space((*task).address_space, (*task).wait_user_buffer, &ch as *const u8, 1);
    let frame = (*task).saved_frame;
    *frame.add(PROCESS_FRAME_RAX) = if copied { 1 } else { (-1i64) as u64 };
    (*task).state = PROCESS_READY;
    (*task).wait_reason = WAIT_NONE;
    (*task).wait_user_buffer = 0;
    (*task).wait_char_ready = true;
    (*task).wait_char = ch;
    RESCHEDULE_PENDING = true;
}

#[no_mangle]
pub unsafe extern "C" fn process_current_tty() -> u32 {
    if CURRENT_PROCESS < 0 { return CLONK_VT_KERNEL; }
    PROCESS_TABLE[CURRENT_PROCESS as usize].tty
}

#[no_mangle]
pub unsafe extern "C" fn process_set_current_tty(tty: u32) {
    if CURRENT_PROCESS < 0 || tty >= CLONK_VT_COUNT { return; }
    PROCESS_TABLE[CURRENT_PROCESS as usize].tty = tty;
}

#[no_mangle]
pub unsafe extern "C" fn process_reap_deferred_stacks() {
    let mut i = 0usize;
    while i < DEFERRED_STACK_COUNT {
        kfree(DEFERRED_STACKS[i] as *mut c_void);
        DEFERRED_STACKS[i] = 0;
        i += 1;
    }
    DEFERRED_STACK_COUNT = 0;
}

unsafe fn release_address_space(task: *mut ProcessTask) {
    if (*task).address_space == 0 { return; }
    if (*task).address_space == vm_get_active_pml4() {
        kernel_panic(b"PROCESS_ADDRESS_SPACE_ACTIVE_DURING_REAP\0".as_ptr() as *const c_char);
    }
    if !vm_destroy_address_space((*task).address_space) {
        kernel_panic(b"PROCESS_ADDRESS_SPACE_RECLAIM_FAILED\0".as_ptr() as *const c_char);
    }
    (*task).address_space = 0;
}

unsafe fn reap_task(task: *mut ProcessTask) {
    if !(*task).filesystem.is_null() {
        userfs_destroy_context((*task).filesystem);
        (*task).filesystem = ptr::null_mut();
    }
    release_address_space(task);
    if (*task).kernel_stack != 0 {
        kfree((*task).kernel_stack as *mut c_void);
    }
    ptr::write_bytes(task as *mut u8, 0, core::mem::size_of::<ProcessTask>());
}

unsafe fn has_live_children(parent_pid: u64) -> bool {
    let mut i = 0usize;
    while i < PROCESS_TABLE_LIMIT {
        if PROCESS_TABLE[i].state != PROCESS_FREE && PROCESS_TABLE[i].parent_pid == parent_pid { return true; }
        i += 1;
    }
    false
}

unsafe fn orphan_children(parent_pid: u64) {
    let mut i = 0usize;
    while i < PROCESS_TABLE_LIMIT {
        if PROCESS_TABLE[i].state != PROCESS_FREE && PROCESS_TABLE[i].parent_pid == parent_pid {
            PROCESS_TABLE[i].parent_pid = 0;
        }
        i += 1;
    }
}

unsafe fn wake_waiting_parent(child: *mut ProcessTask) {
    let parent = find_process((*child).parent_pid);
    if parent.is_null() || (*parent).state != PROCESS_BLOCKED || (*parent).wait_pid != (*child).pid { return; }
    let status = (*child).exit_status;
    let copied = (*parent).wait_status_address == 0
        || write_address_space((*parent).address_space, (*parent).wait_status_address,
                               (&status as *const i64) as *const u8, core::mem::size_of::<i64>());
    *(*parent).saved_frame.add(PROCESS_FRAME_RAX) = if copied { (*child).pid } else { (-1i64) as u64 };
    (*parent).wait_pid = 0;
    (*parent).wait_status_address = 0;
    (*parent).state = PROCESS_READY;
    (*child).wait_claimed = true;
}

unsafe fn release_wait_queue_membership(task: *mut ProcessTask) {
    if task.is_null() { return; }
    if (*task).wait_reason == WAIT_KEYBOARD && (*task).tty < CLONK_VT_COUNT {
        waitqueue_remove(&mut KEYBOARD_WAIT_QUEUES[(*task).tty as usize] as *mut WaitQueue, (*task).pid);
        (*task).wait_reason = WAIT_NONE;
    }
}

unsafe fn return_orphaned_tasks_to_kernel() -> ! {
    vm_switch_address_space(KERNEL_ADDRESS_SPACE);
    arch_set_kernel_stack(arch_kernel_stack_top());
    let mut i = 0usize;
    while i < PROCESS_TABLE_LIMIT {
        let task = &mut PROCESS_TABLE[i] as *mut ProcessTask;
        if (*task).state != PROCESS_FREE {
            if !(*task).filesystem.is_null() { userfs_destroy_context((*task).filesystem); }
            if (*task).address_space != 0 && !vm_destroy_address_space((*task).address_space) {
                kernel_panic(b"PROCESS_ADDRESS_SPACE_RECLAIM_FAILED\0".as_ptr() as *const c_char);
            }
            if (*task).kernel_stack != 0 { defer_kernel_stack(task); }
            ptr::write_bytes(task as *mut u8, 0, core::mem::size_of::<ProcessTask>());
        }
        i += 1;
    }
    CURRENT_PROCESS = -1;
    SCHEDULER_CURSOR = -1;
    RESCHEDULE_PENDING = false;
    keyboard_set_user_mode(false);
    process_return_to_kernel();
}

unsafe fn schedule_next() -> *mut u64 {
    let previous = CURRENT_PROCESS;
    loop {
        let mut offset = 1usize;
        while offset <= PROCESS_TABLE_LIMIT {
            let index = ((SCHEDULER_CURSOR + offset as i32).rem_euclid(PROCESS_TABLE_LIMIT as i32)) as usize;
            let candidate = &mut PROCESS_TABLE[index] as *mut ProcessTask;
            if (*candidate).state != PROCESS_READY { offset += 1; continue; }

            CURRENT_PROCESS = index as i32;
            SCHEDULER_CURSOR = index as i32;
            (*candidate).state = PROCESS_RUNNING;
            RESCHEDULE_PENDING = false;
            vm_switch_address_space((*candidate).address_space);
            let kstack = if (*candidate).kernel_stack_top != 0 { (*candidate).kernel_stack_top } else { arch_kernel_stack_top() };
            arch_set_kernel_stack(kstack);
            if previous >= 0 && previous != index as i32 && PROCESS_TABLE[previous as usize].state == PROCESS_ZOMBIE {
                let old = &mut PROCESS_TABLE[previous as usize] as *mut ProcessTask;
                let reap = (*old).parent_pid == 0 || (*old).wait_claimed;
                release_address_space(old);
                if reap {
                    defer_kernel_stack(old);
                    ptr::write_bytes(old as *mut u8, 0, core::mem::size_of::<ProcessTask>());
                }
            }
            let mut i = 0usize;
            while i < PROCESS_TABLE_LIMIT {
                let orphan = &mut PROCESS_TABLE[i] as *mut ProcessTask;
                if i as i32 != index as i32 && (*orphan).state == PROCESS_ZOMBIE && (*orphan).parent_pid == 0 {
                    release_address_space(orphan);
                    defer_kernel_stack(orphan);
                    ptr::write_bytes(orphan as *mut u8, 0, core::mem::size_of::<ProcessTask>());
                }
                i += 1;
            }
            return (*candidate).saved_frame;
        }

        let mut any_blocked = false;
        let mut orphaned_zombie = false;
        let mut i = 0usize;
        while i < PROCESS_TABLE_LIMIT {
            if PROCESS_TABLE[i].state == PROCESS_BLOCKED { any_blocked = true; }
            if PROCESS_TABLE[i].state == PROCESS_ZOMBIE && PROCESS_TABLE[i].parent_pid == 0 { orphaned_zombie = true; }
            i += 1;
        }
        if orphaned_zombie && !any_blocked {
            return_orphaned_tasks_to_kernel();
        }
        // Must not be `nomem`: IRQ handlers mutate process-table state while halted.
        core::arch::asm!("sti", "hlt", "cli", options(nostack));
    }
}

#[no_mangle]
pub unsafe extern "C" fn process_manager_start_init(address_space: u64) -> bool {
    if address_space == 0 || CURRENT_PROCESS >= 0 { return false; }
    process_keyboard_wait_init();
    ptr::write_bytes(PROCESS_TABLE.as_mut_ptr() as *mut u8, 0, core::mem::size_of::<[ProcessTask; PROCESS_TABLE_LIMIT]>());
    KERNEL_ADDRESS_SPACE = vm_get_active_pml4();
    if KERNEL_ADDRESS_SPACE == 0 { return false; }
    let filesystem = userfs_create_context();
    if filesystem.is_null() { return false; }

    let t = &mut PROCESS_TABLE[0];
    t.pid = NEXT_PROCESS_ID; NEXT_PROCESS_ID += 1;
    t.address_space = address_space;
    t.kernel_stack_top = arch_kernel_stack_top();
    t.filesystem = filesystem;
    t.cwd[0] = b'/';
    t.tty = CLONK_VT_USER;
    t.state = PROCESS_RUNNING;
    CURRENT_PROCESS = 0;
    SCHEDULER_CURSOR = 0;
    RESCHEDULE_PENDING = false;
    arch_set_kernel_stack(arch_kernel_stack_top());
    true
}

#[no_mangle]
pub unsafe extern "C" fn process_current_address_space() -> u64 {
    if CURRENT_PROCESS < 0 { return 0; }
    PROCESS_TABLE[CURRENT_PROCESS as usize].address_space
}

#[no_mangle]
pub unsafe extern "C" fn process_current_pid() -> u64 {
    if CURRENT_PROCESS < 0 { return 0; }
    PROCESS_TABLE[CURRENT_PROCESS as usize].pid
}

#[no_mangle]
pub unsafe extern "C" fn process_current_userfs() -> *mut c_void {
    if CURRENT_PROCESS < 0 { return ptr::null_mut(); }
    PROCESS_TABLE[CURRENT_PROCESS as usize].filesystem
}

#[no_mangle]
pub unsafe extern "C" fn process_current_cwd() -> *mut c_char {
    if CURRENT_PROCESS < 0 { return ptr::null_mut(); }
    PROCESS_TABLE[CURRENT_PROCESS as usize].cwd.as_mut_ptr() as *mut c_char
}

#[no_mangle]
pub unsafe extern "C" fn process_spawn_image(image: *const c_void, image_size: usize) -> i64 {
    process_spawn_image_with_argv(image, image_size, ptr::null(), 0)
}

unsafe fn cstrlen(s: *const c_char) -> usize {
    let mut n = 0usize;
    while ptr::read(s.add(n)) != 0 { n += 1; }
    n
}

#[no_mangle]
pub unsafe extern "C" fn process_spawn_image_with_argv(image: *const c_void, image_size: usize,
                                                       argv: *const *const c_char, argc: i32) -> i64 {
    if CURRENT_PROCESS < 0 || image.is_null() || image_size == 0 { return CLONK_PROCESS_ERR_INVALID; }
    if argc < 0 || (argc as usize) > CLONK_SPAWN_MAX_ARGC { return CLONK_PROCESS_ERR_PATH; }
    let slot = find_free_slot();
    if slot < 0 { return CLONK_PROCESS_ERR_LIMIT; }

    let mut task: ProcessTask = core::mem::zeroed();
    memcpy(task.cwd.as_mut_ptr() as *mut c_void,
           PROCESS_TABLE[CURRENT_PROCESS as usize].cwd.as_ptr() as *const c_void,
           CLONK_FS_MAX_PATH);
    task.tty = PROCESS_TABLE[CURRENT_PROCESS as usize].tty;
    task.kernel_stack = kmalloc(PROCESS_KERNEL_STACK_SIZE as usize) as u64;
    task.filesystem = userfs_inherit_context(PROCESS_TABLE[CURRENT_PROCESS as usize].filesystem);
    if task.kernel_stack == 0 || task.filesystem.is_null() {
        if !task.filesystem.is_null() { userfs_destroy_context(task.filesystem); }
        if task.kernel_stack != 0 { kfree(task.kernel_stack as *mut c_void); }
        return CLONK_PROCESS_ERR_NO_MEMORY;
    }

    let mut entry_point = 0u64;
    let mut stack_pointer = 0u64;
    if !elf_load_user(image, image_size, &mut task.address_space, &mut entry_point, &mut stack_pointer) {
        userfs_destroy_context(task.filesystem);
        kfree(task.kernel_stack as *mut c_void);
        return CLONK_PROCESS_ERR_INVALID;
    }

    let mut initial_rsp = stack_pointer;
    if argc > 0 && !argv.is_null() {
        let argc_usize = argc as usize;
        let argc_bytes = (argc_usize + 2) * core::mem::size_of::<u64>();
        let mut arg_total: usize = 0;
        let mut i: i32 = 0;
        while i < argc {
            let argp = *argv.add(i as usize);
            if argp.is_null() {
                let _ = vm_destroy_address_space(task.address_space);
                userfs_destroy_context(task.filesystem);
                kfree(task.kernel_stack as *mut c_void);
                return CLONK_PROCESS_ERR_PATH;
            }
            let length = cstrlen(argp);
            if length == 0 || length > CLONK_SPAWN_MAX_ARG_LEN {
                let _ = vm_destroy_address_space(task.address_space);
                userfs_destroy_context(task.filesystem);
                kfree(task.kernel_stack as *mut c_void);
                return CLONK_PROCESS_ERR_PATH;
            }
            if arg_total > usize::MAX - (length + 1) {
                let _ = vm_destroy_address_space(task.address_space);
                userfs_destroy_context(task.filesystem);
                kfree(task.kernel_stack as *mut c_void);
                return CLONK_PROCESS_ERR_PATH;
            }
            arg_total += length + 1;
            i += 1;
        }
        if argc_bytes > usize::MAX - arg_total || argc_bytes + arg_total > CLONK_SPAWN_STACK_LIMIT {
            let _ = vm_destroy_address_space(task.address_space);
            userfs_destroy_context(task.filesystem);
            kfree(task.kernel_stack as *mut c_void);
            return CLONK_PROCESS_ERR_PATH;
        }
        let reserved = (argc_bytes + arg_total) as u64;
        if reserved > USER_STACK_TOP || USER_STACK_TOP - reserved < USER_STACK_BOTTOM {
            let _ = vm_destroy_address_space(task.address_space);
            userfs_destroy_context(task.filesystem);
            kfree(task.kernel_stack as *mut c_void);
            return CLONK_PROCESS_ERR_PATH;
        }
        let stack_base = USER_STACK_TOP - reserved;
        let argc_word = argc as u64;
        if !write_address_space(task.address_space, stack_base,
                                (&argc_word as *const u64) as *const u8, core::mem::size_of::<u64>()) {
            let _ = vm_destroy_address_space(task.address_space);
            userfs_destroy_context(task.filesystem);
            kfree(task.kernel_stack as *mut c_void);
            return CLONK_PROCESS_ERR_PATH;
        }
        let mut string_offset = stack_base + ((argc_usize + 2) * core::mem::size_of::<u64>()) as u64;
        let mut i: i32 = 0;
        while i < argc {
            let ptr_val = string_offset;
            if !write_address_space(task.address_space,
                                    stack_base + ((i as usize + 1) * core::mem::size_of::<u64>()) as u64,
                                    (&ptr_val as *const u64) as *const u8, core::mem::size_of::<u64>()) {
                let _ = vm_destroy_address_space(task.address_space);
                userfs_destroy_context(task.filesystem);
                kfree(task.kernel_stack as *mut c_void);
                return CLONK_PROCESS_ERR_PATH;
            }
            let argp = *argv.add(i as usize);
            let length = cstrlen(argp);
            if string_offset + length as u64 + 1 > USER_STACK_TOP
                || !write_address_space(task.address_space, string_offset, argp as *const u8, length + 1) {
                let _ = vm_destroy_address_space(task.address_space);
                userfs_destroy_context(task.filesystem);
                kfree(task.kernel_stack as *mut c_void);
                return CLONK_PROCESS_ERR_PATH;
            }
            string_offset += length as u64 + 1;
            i += 1;
        }
        let null_ptr: u64 = 0;
        if !write_address_space(task.address_space,
                                stack_base + ((argc_usize + 1) * core::mem::size_of::<u64>()) as u64,
                                (&null_ptr as *const u64) as *const u8, core::mem::size_of::<u64>()) {
            let _ = vm_destroy_address_space(task.address_space);
            userfs_destroy_context(task.filesystem);
            kfree(task.kernel_stack as *mut c_void);
            return CLONK_PROCESS_ERR_PATH;
        }
        initial_rsp = stack_base;
    }

    task.kernel_stack_top = ((task.kernel_stack + PROCESS_KERNEL_STACK_SIZE) & !0xFu64);
    task.saved_frame = (task.kernel_stack_top - (PROCESS_FRAME_WORDS * core::mem::size_of::<u64>()) as u64) as *mut u64;
    ptr::write_bytes(task.saved_frame as *mut u8, 0, PROCESS_FRAME_WORDS * core::mem::size_of::<u64>());
    *task.saved_frame.add(PROCESS_FRAME_RIP) = entry_point;
    *task.saved_frame.add(PROCESS_FRAME_CS) = 0x23;
    *task.saved_frame.add(PROCESS_FRAME_RFLAGS) = 0x202;
    *task.saved_frame.add(PROCESS_FRAME_RSP) = initial_rsp;
    *task.saved_frame.add(PROCESS_FRAME_SS) = 0x1B;
    if NEXT_PROCESS_ID == u64::MAX {
        userfs_destroy_context(task.filesystem);
        let _ = vm_destroy_address_space(task.address_space);
        kfree(task.kernel_stack as *mut c_void);
        return CLONK_PROCESS_ERR_LIMIT;
    }
    task.pid = NEXT_PROCESS_ID; NEXT_PROCESS_ID += 1;
    task.parent_pid = PROCESS_TABLE[CURRENT_PROCESS as usize].pid;
    task.state = PROCESS_READY;
    PROCESS_TABLE[slot as usize] = task;
    task.pid as i64
}

unsafe fn process_public_state(state: u32) -> u32 {
    match state {
        PROCESS_READY => CLONK_PROC_STATE_READY,
        PROCESS_RUNNING => CLONK_PROC_STATE_RUNNING,
        PROCESS_BLOCKED => CLONK_PROC_STATE_BLOCKED,
        PROCESS_ZOMBIE => CLONK_PROC_STATE_ZOMBIE,
        _ => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn process_snapshot(entries: *mut ClonkProcessInfo, capacity: usize) -> usize {
    if entries.is_null() || capacity == 0 { return 0; }
    let mut count = 0usize;
    let mut i = 0usize;
    while i < PROCESS_TABLE_LIMIT && count < capacity {
        let task = &PROCESS_TABLE[i];
        if task.state != PROCESS_FREE {
            let e = &mut *entries.add(count);
            ptr::write_bytes(e as *mut ClonkProcessInfo as *mut u8, 0, core::mem::size_of::<ClonkProcessInfo>());
            e.pid = task.pid;
            e.parent_pid = task.parent_pid;
            e.state = process_public_state(task.state);
            e.tty = task.tty;
            e.exit_status = if task.state == PROCESS_ZOMBIE { task.exit_status } else { 0 };
            count += 1;
        }
        i += 1;
    }
    count
}

#[no_mangle]
pub unsafe extern "C" fn process_kill(pid: u64, signal: u64) -> i64 {
    if signal == 0 || signal > 31 { return CLONK_PROCESS_ERR_INVALID; }
    if CURRENT_PROCESS < 0 || pid == 0 || pid == 1 || pid == process_current_pid() {
        return CLONK_PROCESS_ERR_INVALID;
    }
    let target = find_process(pid);
    if target.is_null() { return CLONK_PROCESS_ERR_NOT_FOUND; }
    if (*target).state == PROCESS_ZOMBIE { return 0; }

    (*target).exit_status = -(signal as i64);
    (*target).state = PROCESS_ZOMBIE;
    if !(*target).filesystem.is_null() {
        userfs_destroy_context((*target).filesystem);
        (*target).filesystem = ptr::null_mut();
    }
    orphan_children((*target).pid);
    if (*target).parent_pid != 0 { wake_waiting_parent(target); }
    release_wait_queue_membership(target);
    0
}

#[no_mangle]
pub unsafe extern "C" fn process_wait(pid: u64, status_address: u64) -> i64 {
    if CURRENT_PROCESS < 0 || pid == 0 || pid == process_current_pid() { return CLONK_PROCESS_ERR_INVALID; }
    let parent = &mut PROCESS_TABLE[CURRENT_PROCESS as usize] as *mut ProcessTask;
    let child = find_process(pid);
    if child.is_null() || (*child).parent_pid != (*parent).pid { return CLONK_PROCESS_ERR_INVALID; }
    if status_address != 0
        && !vm_user_range_writable((*parent).address_space, status_address, core::mem::size_of::<i64>() as u64) {
        return CLONK_PROCESS_ERR_INVALID;
    }

    if (*child).state == PROCESS_ZOMBIE {
        let status = (*child).exit_status;
        if status_address != 0
            && !crate::usercopy::user_copy_to((*parent).address_space, status_address,
                                               (&status as *const i64) as *const c_void,
                                               core::mem::size_of::<i64>()) {
            return CLONK_PROCESS_ERR_INVALID;
        }
        reap_task(child);
        return pid as i64;
    }
    (*parent).wait_pid = pid;
    (*parent).wait_status_address = status_address;
    (*parent).state = PROCESS_BLOCKED;
    (*parent).wait_reason = WAIT_NONE;
    RESCHEDULE_PENDING = true;
    0
}

#[no_mangle]
pub unsafe extern "C" fn process_request_yield() {
    RESCHEDULE_PENDING = true;
}

#[no_mangle]
pub unsafe extern "C" fn process_syscall_return(frame: *mut u64) -> *mut u64 {
    process_reap_deferred_stacks();
    if CURRENT_PROCESS < 0 { return frame; }
    let current = &mut PROCESS_TABLE[CURRENT_PROCESS as usize] as *mut ProcessTask;
    if (*current).state != PROCESS_ZOMBIE && (*current).state != PROCESS_FREE {
        (*current).saved_frame = frame;
    }
    if (*current).state == PROCESS_RUNNING && !RESCHEDULE_PENDING { return frame; }
    if (*current).state == PROCESS_RUNNING { (*current).state = PROCESS_READY; }
    schedule_next()
}

#[no_mangle]
pub unsafe extern "C" fn process_timer_interrupt(frame: *mut u64) -> *mut u64 {
    RESCHEDULE_PENDING = true;
    if CURRENT_PROCESS < 0 || ((*frame.add(PROCESS_FRAME_CS)) & 3) != 3 {
        return frame;
    }
    let current = &mut PROCESS_TABLE[CURRENT_PROCESS as usize] as *mut ProcessTask;
    if (*current).state == PROCESS_RUNNING { (*current).saved_frame = frame; }
    process_syscall_return(frame)
}

unsafe fn process_mark_zombie(current: *mut ProcessTask, status: i64) {
    (*current).exit_status = status;
    (*current).state = PROCESS_ZOMBIE;
    if !(*current).filesystem.is_null() {
        userfs_destroy_context((*current).filesystem);
        (*current).filesystem = ptr::null_mut();
    }
    orphan_children((*current).pid);
    if (*current).parent_pid != 0 { wake_waiting_parent(current); }
    release_wait_queue_membership(current);
}

#[no_mangle]
pub unsafe extern "C" fn process_terminate_current(status: i64) -> *mut u64 {
    if CURRENT_PROCESS < 0 { return ptr::null_mut(); }
    process_mark_zombie(&mut PROCESS_TABLE[CURRENT_PROCESS as usize] as *mut ProcessTask, status);
    schedule_next()
}

#[no_mangle]
pub unsafe extern "C" fn process_request_terminate_current(status: i64) -> bool {
    if CURRENT_PROCESS < 0 { return false; }
    let current = &mut PROCESS_TABLE[CURRENT_PROCESS as usize] as *mut ProcessTask;
    if (*current).state != PROCESS_RUNNING && (*current).state != PROCESS_BLOCKED { return false; }
    process_mark_zombie(current, status);
    RESCHEDULE_PENDING = true;
    true
}

#[no_mangle]
pub unsafe extern "C" fn process_exit_current(status: i64) -> bool {
    if CURRENT_PROCESS < 0 { return false; }
    let current = &mut PROCESS_TABLE[CURRENT_PROCESS as usize] as *mut ProcessTask;
    if has_live_children((*current).pid) { return false; }
    (*current).exit_status = status;
    (*current).state = PROCESS_ZOMBIE;
    RESCHEDULE_PENDING = true;
    if !(*current).filesystem.is_null() {
        userfs_destroy_context((*current).filesystem);
        (*current).filesystem = ptr::null_mut();
    }
    if (*current).parent_pid != 0 { wake_waiting_parent(current); }
    release_wait_queue_membership(current);
    true
}

#[no_mangle]
pub unsafe extern "C" fn process_prepare_init_exit() -> bool {
    if CURRENT_PROCESS != 0 || has_live_children(process_current_pid()) { return false; }
    let init = &mut PROCESS_TABLE[0] as *mut ProcessTask;
    if !(*init).filesystem.is_null() {
        userfs_destroy_context((*init).filesystem);
        (*init).filesystem = ptr::null_mut();
    }
    vm_switch_address_space(KERNEL_ADDRESS_SPACE);
    arch_set_kernel_stack(arch_kernel_stack_top());
    release_address_space(init);
    ptr::write_bytes(init as *mut u8, 0, core::mem::size_of::<ProcessTask>());
    CURRENT_PROCESS = -1;
    SCHEDULER_CURSOR = -1;
    RESCHEDULE_PENDING = false;
    true
}
