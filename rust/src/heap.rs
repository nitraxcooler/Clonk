//! Kernel heap allocator.
//!
//! Rust port of `src/kernel/heap.c`.  A boundary-tagged free-list allocator
//! backed by pages mapped at `HEAP_VIRT_BASE`.  Blocks carry a 16-byte header
//! and an 8-byte footer; free blocks reuse the payload for doubly-linked
//! free-list pointers.

use core::ffi::{c_char, c_void};
use core::ptr;

use crate::kpanic::kernel_panic;
use crate::mem::{memcpy, memset};
use crate::pmm::{pmm_alloc_page, pmm_free_page, pmm_is_initialized};
use crate::vmm::{vm_is_initialized, vm_map_page, vm_phys_to_virt};

const PAGE_SIZE: u64 = 4096;

const HEAP_VIRT_BASE: u64 = 0xFFFF_FFFF_C000_0000;
const HEAP_INIT_SIZE: u64 = 0x1_0000;
const HEAP_ARENA_SIZE: u64 = 0x4000_0000;
const HEAP_MAX_SIZE: usize = usize::MAX - 256;

const HEAP_MAGIC: u64 = 0x4845_4150_514D_4F4D;
const HEADER: u64 = 16;
const FOOTER: u64 = 8;
const MIN_BLOCK: u64 = 48;

#[repr(C)]
struct HeapBlock {
    size: u64,
    magic: u64,
}

#[repr(C)]
pub struct HeapStats {
    pub arena_bytes: u64,
    pub mapped_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub alloc_count: u64,
    pub free_count: u64,
    pub peak_bytes: u64,
}

static mut HEAP_MAPPED_BYTES: u64 = 0;
static mut HEAP_USED_BYTES: u64 = 0;
static mut HEAP_FREE_TOTAL: u64 = 0;
static mut HEAP_ALLOC_COUNT: u64 = 0;
static mut HEAP_FREE_CALLS: u64 = 0;
static mut HEAP_PEAK_BYTES: u64 = 0;
static mut HEAP_INITIALIZED: bool = false;
static mut HEAP_FREE_HEAD: *mut HeapBlock = ptr::null_mut();

#[inline]
fn align_up16(v: u64) -> u64 {
    (v + 15) & !15
}

#[inline]
fn align_up_page(v: u64) -> u64 {
    (v + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

#[inline]
fn blk_size(sf: u64) -> u64 {
    sf & !1
}

#[inline]
fn blk_is_used(sf: u64) -> bool {
    (sf & 1) != 0
}

#[inline]
unsafe fn fl_prev(b: *mut HeapBlock) -> *mut *mut HeapBlock {
    (b as *mut u8).add(HEADER as usize) as *mut *mut HeapBlock
}

#[inline]
unsafe fn fl_next(b: *mut HeapBlock) -> *mut *mut HeapBlock {
    (b as *mut u8).add(HEADER as usize + 8) as *mut *mut HeapBlock
}

unsafe fn fl_remove(b: *mut HeapBlock) {
    let p = *fl_prev(b);
    let n = *fl_next(b);
    if !p.is_null() {
        *fl_next(p) = n;
    } else {
        HEAP_FREE_HEAD = n;
    }
    if !n.is_null() {
        *fl_prev(n) = p;
    }
    *fl_prev(b) = ptr::null_mut();
    *fl_next(b) = ptr::null_mut();
}

unsafe fn fl_insert(b: *mut HeapBlock) {
    *fl_prev(b) = ptr::null_mut();
    *fl_next(b) = HEAP_FREE_HEAD;
    if !HEAP_FREE_HEAD.is_null() {
        *fl_prev(HEAP_FREE_HEAD) = b;
    }
    HEAP_FREE_HEAD = b;
}

unsafe fn blk_set_free(b: *mut HeapBlock, size: u64) {
    (*b).size = size;
    (*b).magic = 0;
    *((b as *mut u8).add(size as usize - FOOTER as usize) as *mut u64) = size;
}

unsafe fn blk_set_used(b: *mut HeapBlock, size: u64) {
    (*b).size = size | 1;
    (*b).magic = HEAP_MAGIC;
    *((b as *mut u8).add(size as usize - FOOTER as usize) as *mut u64) = size | 1;
}

#[inline]
unsafe fn block_next(b: *mut HeapBlock) -> *mut HeapBlock {
    (b as *mut u8).add(blk_size((*b).size) as usize) as *mut HeapBlock
}

unsafe fn heap_top() -> *mut HeapBlock {
    if HEAP_MAPPED_BYTES == 0 {
        return ptr::null_mut();
    }
    let end = HEAP_VIRT_BASE + HEAP_MAPPED_BYTES;
    let last_size = blk_size(ptr::read_volatile((end - FOOTER) as *const u64));
    (end - last_size) as *mut HeapBlock
}

unsafe fn heap_grow(need_size: u64) -> bool {
    let extra = align_up_page(need_size);
    if HEAP_MAPPED_BYTES + extra > HEAP_ARENA_SIZE {
        return false;
    }
    let old_end = HEAP_MAPPED_BYTES;
    let mut new_end = old_end;

    while new_end - old_end < extra {
        let phys = pmm_alloc_page();
        if phys == 0 {
            break;
        }
        let virt = HEAP_VIRT_BASE + new_end;

        memset(vm_phys_to_virt(phys) as *mut c_void, 0, PAGE_SIZE as usize);
        if !vm_map_page(virt, phys, 0x1 | 0x2) {
            pmm_free_page(phys);
            break;
        }
        new_end += PAGE_SIZE;
    }
    if new_end == old_end {
        return false;
    }

    let add = new_end - old_end;
    let t = heap_top();
    if !t.is_null() && !blk_is_used((*t).size) {
        let tsz = blk_size((*t).size);
        blk_set_free(t, tsz + add);
        HEAP_FREE_TOTAL += add;
    } else {
        let nb = (HEAP_VIRT_BASE + old_end) as *mut HeapBlock;
        blk_set_free(nb, add);
        fl_insert(nb);
        HEAP_FREE_TOTAL += add;
    }
    HEAP_MAPPED_BYTES = new_end;
    true
}

unsafe fn heap_alloc_from_free(total: u64) -> *mut c_void {
    let mut b = HEAP_FREE_HEAD;
    while !b.is_null() {
        let bsz = blk_size((*b).size);
        if bsz < total {
            b = *fl_next(b);
            continue;
        }
        let rem = bsz - total;
        if rem >= MIN_BLOCK {
            fl_remove(b);
            blk_set_used(b, total);
            let r = (b as *mut u8).add(total as usize) as *mut HeapBlock;
            blk_set_free(r, rem);
            fl_insert(r);
            HEAP_FREE_TOTAL -= total;
            HEAP_USED_BYTES += total - HEADER - FOOTER;
        } else {
            fl_remove(b);
            blk_set_used(b, bsz);
            HEAP_FREE_TOTAL -= bsz;
            HEAP_USED_BYTES += bsz - HEADER - FOOTER;
        }
        return (b as *mut u8).add(HEADER as usize) as *mut c_void;
    }
    ptr::null_mut()
}

fn block_total_for(size: usize) -> usize {
    let mut need = align_up16(size as u64) + HEADER + FOOTER;
    if need < MIN_BLOCK {
        need = MIN_BLOCK;
    }
    align_up16(need) as usize
}

#[no_mangle]
pub unsafe extern "C" fn kmalloc(size: usize) -> *mut c_void {
    if !HEAP_INITIALIZED {
        kernel_panic(b"heap: kmalloc before heap_init\0".as_ptr() as *const c_char);
    }
    if size == 0 || size > HEAP_MAX_SIZE {
        return ptr::null_mut();
    }
    let total = block_total_for(size);
    let mut p = heap_alloc_from_free(total as u64);
    if p.is_null() && heap_grow(total as u64) {
        p = heap_alloc_from_free(total as u64);
    }
    if !p.is_null() {
        HEAP_ALLOC_COUNT += 1;
        if HEAP_USED_BYTES > HEAP_PEAK_BYTES {
            HEAP_PEAK_BYTES = HEAP_USED_BYTES;
        }
    }
    p
}

#[no_mangle]
pub unsafe extern "C" fn kcalloc(count: usize, size: usize) -> *mut c_void {
    if count != 0 && size > usize::MAX / count {
        return ptr::null_mut();
    }
    let total = count * size;
    let p = kmalloc(total);
    if p.is_null() {
        return ptr::null_mut();
    }
    memset(p, 0, total);
    p
}

#[no_mangle]
pub unsafe extern "C" fn krealloc(ptr_in: *mut c_void, new_size: usize) -> *mut c_void {
    if ptr_in.is_null() {
        return kmalloc(new_size);
    }
    if new_size == 0 {
        kfree(ptr_in);
        return ptr::null_mut();
    }
    if !HEAP_INITIALIZED {
        kernel_panic(b"heap: krealloc before heap_init\0".as_ptr() as *const c_char);
    }
    if new_size > HEAP_MAX_SIZE {
        return ptr::null_mut();
    }
    let b = (ptr_in as *mut u8).sub(HEADER as usize) as *mut HeapBlock;
    if (*b).magic != HEAP_MAGIC || !blk_is_used((*b).size) {
        kernel_panic(b"heap: krealloc on invalid pointer\0".as_ptr() as *const c_char);
    }
    let cap = blk_size((*b).size) - HEADER - FOOTER;
    if new_size as u64 <= cap {
        return ptr_in;
    }
    let np = kmalloc(new_size);
    if np.is_null() {
        return ptr::null_mut();
    }
    memcpy(np, ptr_in, cap as usize);
    kfree(ptr_in);
    np
}

#[no_mangle]
pub unsafe extern "C" fn kfree(ptr_in: *mut c_void) {
    if !HEAP_INITIALIZED {
        kernel_panic(b"heap: kfree before heap_init\0".as_ptr() as *const c_char);
    }
    if ptr_in.is_null() {
        return;
    }
    let mut b = (ptr_in as *mut u8).sub(HEADER as usize) as *mut HeapBlock;
    if (*b).magic != HEAP_MAGIC || !blk_is_used((*b).size) {
        kernel_panic(b"heap: kfree on corrupted or invalid pointer\0".as_ptr() as *const c_char);
    }

    let mut bsz = blk_size((*b).size);
    blk_set_free(b, bsz);
    HEAP_USED_BYTES -= bsz - HEADER - FOOTER;
    HEAP_FREE_TOTAL += bsz;
    HEAP_ALLOC_COUNT -= 1;
    HEAP_FREE_CALLS += 1;

    let end = HEAP_VIRT_BASE + HEAP_MAPPED_BYTES;

    let n = block_next(b);
    if (n as u64) < end && !blk_is_used((*n).size) {
        fl_remove(n);
        let nsz = blk_size((*n).size);
        bsz += nsz;
        blk_set_free(b, bsz);
    }

    if (b as u64) > HEAP_VIRT_BASE {
        let prev_sf = ptr::read_volatile((b as *const u8).sub(FOOTER as usize) as *const u64);
        if !blk_is_used(prev_sf) {
            let p = (b as *mut u8).sub(blk_size(prev_sf) as usize) as *mut HeapBlock;
            fl_remove(p);
            let psz = blk_size((*p).size);
            b = p;
            blk_set_free(b, psz + bsz);
        }
    }

    fl_insert(b);
}

#[no_mangle]
pub unsafe extern "C" fn heap_get_stats(out: *mut HeapStats) {
    if out.is_null() {
        return;
    }
    (*out).arena_bytes = HEAP_ARENA_SIZE;
    (*out).mapped_bytes = HEAP_MAPPED_BYTES;
    (*out).used_bytes = HEAP_USED_BYTES;
    (*out).free_bytes = HEAP_FREE_TOTAL;
    (*out).alloc_count = HEAP_ALLOC_COUNT;
    (*out).free_count = HEAP_FREE_CALLS;
    (*out).peak_bytes = HEAP_PEAK_BYTES;
}

unsafe fn heap_capacity(ptr_in: *const c_void) -> usize {
    let b = (ptr_in as *const u8).sub(HEADER as usize) as *const HeapBlock;
    (blk_size((*b).size) - HEADER - FOOTER) as usize
}

unsafe fn heap_validate(_where: *const c_char) {
    let end = HEAP_VIRT_BASE + HEAP_MAPPED_BYTES;
    let mut addr = HEAP_VIRT_BASE;
    let mut walk_used = 0u64;
    let mut walk_free = 0u64;
    let mut walk_free_blocks = 0u64;

    while addr < end {
        let b = addr as *mut HeapBlock;
        let sz = blk_size((*b).size);
        if sz < MIN_BLOCK || (sz & 15) != 0 {
            kernel_panic(b"heap validate: bad block size\0".as_ptr() as *const c_char);
        }
        if addr + sz > end {
            kernel_panic(b"heap validate: block overruns mapped region\0".as_ptr() as *const c_char);
        }
        let foot = ptr::read_volatile((addr + sz - FOOTER) as *const u64);
        if foot != (*b).size {
            kernel_panic(b"heap validate: footer boundary-tag mismatch\0".as_ptr() as *const c_char);
        }
        if blk_is_used((*b).size) {
            if (*b).magic != HEAP_MAGIC {
                kernel_panic(b"heap validate: used block missing magic\0".as_ptr() as *const c_char);
            }
            walk_used += sz - HEADER - FOOTER;
        } else {
            walk_free += sz;
            walk_free_blocks += 1;
        }
        addr += sz;
    }
    if addr != end {
        kernel_panic(b"heap validate: blocks do not tile mapped region\0".as_ptr() as *const c_char);
    }

    let cap = (end - HEAP_VIRT_BASE) / MIN_BLOCK;
    let mut list_count = 0u64;
    let mut b = HEAP_FREE_HEAD;
    while !b.is_null() {
        if blk_is_used((*b).size) {
            kernel_panic(b"heap validate: used block in free list\0".as_ptr() as *const c_char);
        }
        list_count += 1;
        if list_count > cap {
            kernel_panic(b"heap validate: free list cycle\0".as_ptr() as *const c_char);
        }
        b = *fl_next(b);
    }
    if list_count != walk_free_blocks {
        kernel_panic(b"heap validate: free-list node count mismatch\0".as_ptr() as *const c_char);
    }
    if walk_used != HEAP_USED_BYTES || walk_free != HEAP_FREE_TOTAL {
        kernel_panic(b"heap validate: allocator accounting mismatch\0".as_ptr() as *const c_char);
    }
}

#[no_mangle]
pub unsafe extern "C" fn heap_init() {
    if HEAP_INITIALIZED {
        return;
    }
    if !pmm_is_initialized() {
        kernel_panic(b"heap_init requires PMM\0".as_ptr() as *const c_char);
    }
    if !vm_is_initialized() {
        kernel_panic(b"heap_init requires VMM\0".as_ptr() as *const c_char);
    }
    HEAP_FREE_HEAD = ptr::null_mut();
    HEAP_MAPPED_BYTES = 0;
    HEAP_USED_BYTES = 0;
    HEAP_FREE_TOTAL = 0;
    HEAP_ALLOC_COUNT = 0;
    HEAP_FREE_CALLS = 0;
    HEAP_PEAK_BYTES = 0;
    if !heap_grow(HEAP_INIT_SIZE) {
        kernel_panic(b"heap_init: could not map initial region\0".as_ptr() as *const c_char);
    }
    HEAP_INITIALIZED = true;
    heap_validate(b"heap_init\0".as_ptr() as *const c_char);
}

#[no_mangle]
pub unsafe extern "C" fn heap_is_initialized() -> bool {
    HEAP_INITIALIZED
}

unsafe fn heap_fill_pattern(ptr_in: *mut c_void, bytes: usize, base: u8) {
    let p = ptr_in as *mut u8;
    let mut i = 0usize;
    while i < bytes {
        ptr::write_volatile(p.add(i), base.wrapping_add(i as u8));
        i += 1;
    }
}

unsafe fn heap_verify_pattern(ptr_in: *mut c_void, bytes: usize, base: u8) -> bool {
    let p = ptr_in as *const u8;
    let cap = heap_capacity(ptr_in);
    let mut i = 0usize;
    while i < bytes && i < cap {
        if ptr::read_volatile(p.add(i)) != base.wrapping_add(i as u8) {
            return false;
        }
        i += 1;
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn heap_self_test() {
    if !HEAP_INITIALIZED {
        kernel_panic(b"heap_self_test requires heap_init\0".as_ptr() as *const c_char);
    }
    heap_validate(b"selftest:start\0".as_ptr() as *const c_char);

    if !kmalloc(0).is_null() {
        kernel_panic(b"heap_self_test: kmalloc(0) returned non-NULL\0".as_ptr() as *const c_char);
    }

    let a = kmalloc(1);
    let b = kmalloc(24);
    let c = kmalloc(40);
    if a.is_null() || b.is_null() || c.is_null() {
        kernel_panic(b"heap_self_test: small allocation failed\0".as_ptr() as *const c_char);
    }
    if ((a as usize) & 15) != 0 || ((b as usize) & 15) != 0 || ((c as usize) & 15) != 0 {
        kernel_panic(b"heap_self_test: small allocation not 16-aligned\0".as_ptr() as *const c_char);
    }
    if a == b || a == c || b == c {
        kernel_panic(b"heap_self_test: overlapping small allocations\0".as_ptr() as *const c_char);
    }

    let big = kmalloc(2 * 1024 * 1024);
    if big.is_null() || ((big as usize) & 15) != 0 {
        kernel_panic(b"heap_self_test: large allocation failed/misaligned\0".as_ptr() as *const c_char);
    }

    heap_fill_pattern(a, 1, 0x10);
    heap_fill_pattern(b, 24, 0x20);
    heap_fill_pattern(c, 40, 0x30);
    heap_fill_pattern(big, 2 * 1024 * 1024, 0x40);
    if !heap_verify_pattern(a, 1, 0x10)
        || !heap_verify_pattern(b, 24, 0x20)
        || !heap_verify_pattern(c, 40, 0x30)
        || !heap_verify_pattern(big, 2 * 1024 * 1024, 0x40)
    {
        kernel_panic(b"heap_self_test: live-allocation data corrupted\0".as_ptr() as *const c_char);
    }

    kfree(a);
    kfree(b);
    kfree(c);
    heap_validate(b"selftest:after-free\0".as_ptr() as *const c_char);

    let d = kmalloc(24);
    if d.is_null() {
        kernel_panic(b"heap_self_test: could not reuse freed space\0".as_ptr() as *const c_char);
    }
    kfree(d);

    let z = kcalloc(64, 8);
    if z.is_null() {
        kernel_panic(b"heap_self_test: kcalloc returned NULL\0".as_ptr() as *const c_char);
    }
    let zp = z as *const u8;
    let mut i = 0usize;
    while i < 64 * 8 {
        if ptr::read_volatile(zp.add(i)) != 0 {
            kernel_panic(b"heap_self_test: kcalloc not zero-initialized\0".as_ptr() as *const c_char);
        }
        i += 1;
    }
    kfree(z);
    if !kcalloc(usize::MAX, 8).is_null() {
        kernel_panic(b"heap_self_test: kcalloc overflow guard failed\0".as_ptr() as *const c_char);
    }

    let r = kmalloc(16);
    if r.is_null() {
        kernel_panic(b"heap_self_test: krealloc source failed\0".as_ptr() as *const c_char);
    }
    heap_fill_pattern(r, 16, 0x70);
    let g = krealloc(r, 4096);
    if g.is_null() {
        kernel_panic(b"heap_self_test: krealloc(grow) returned NULL\0".as_ptr() as *const c_char);
    }
    if !heap_verify_pattern(g, 16, 0x70) {
        kernel_panic(b"heap_self_test: krealloc lost existing data\0".as_ptr() as *const c_char);
    }
    let s = krealloc(g, 8);
    if s.is_null() || !heap_verify_pattern(s, 8, 0x70) {
        kernel_panic(b"heap_self_test: krealloc(shrink) failed\0".as_ptr() as *const c_char);
    }
    kfree(s);
    if krealloc(ptr::null_mut(), 32).is_null() {
        kernel_panic(b"heap_self_test: krealloc(NULL) failed\0".as_ptr() as *const c_char);
    }

    heap_validate(b"selftest:after-krealloc\0".as_ptr() as *const c_char);

    const N_BLOCKS: usize = 64;
    let mut slots: [*mut c_void; N_BLOCKS] = [ptr::null_mut(); N_BLOCKS];
    let mut slots_size: [usize; N_BLOCKS] = [0; N_BLOCKS];
    let mut lcg: u64 = 0x1111_2222_3333_4444;

    let mut round = 0;
    while round < 6 {
        let mut i = 0usize;
        while i < N_BLOCKS {
            lcg = lcg
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let want = ((lcg >> 33) % 400) as usize + 8;
            if slots[i].is_null() {
                slots[i] = kmalloc(want);
                if slots[i].is_null() {
                    kernel_panic(b"heap_self_test: random alloc failed\0".as_ptr() as *const c_char);
                }
                if ((slots[i] as usize) & 15) != 0 {
                    kernel_panic(b"heap_self_test: random alloc misaligned\0".as_ptr() as *const c_char);
                }
                slots_size[i] = want;
                heap_fill_pattern(slots[i], want, i as u8);
            } else {
                if !heap_verify_pattern(slots[i], slots_size[i], i as u8) {
                    kernel_panic(b"heap_self_test: random block corrupted\0".as_ptr() as *const c_char);
                }
                kfree(slots[i]);
                slots[i] = ptr::null_mut();
            }
            i += 1;
        }
        round += 1;
    }
    let mut i = 0usize;
    while i < N_BLOCKS {
        if !slots[i].is_null() {
            kfree(slots[i]);
            slots[i] = ptr::null_mut();
        }
        i += 1;
    }

    heap_validate(b"selftest:after-random\0".as_ptr() as *const c_char);

    if !kmalloc(usize::MAX).is_null() {
        kernel_panic(b"heap_self_test: kmalloc(SIZE_MAX) not rejected\0".as_ptr() as *const c_char);
    }
    if !kmalloc((HEAP_ARENA_SIZE + 65536) as usize).is_null() {
        kernel_panic(b"heap_self_test: oversized arena request not rejected\0".as_ptr() as *const c_char);
    }

    heap_validate(b"selftest:after-oom\0".as_ptr() as *const c_char);

    kfree(big);
    heap_validate(b"selftest:end\0".as_ptr() as *const c_char);
}
