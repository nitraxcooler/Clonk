//! ELF64 user-program loader.
//!
//! Rust port of `src/kernel/elf.c`.  Validates a static ELF64 image, builds a
//! fresh address space, maps every `PT_LOAD` segment and a fixed user stack,
//! and returns the entry point and stack top.  Also hosts the boot-time
//! self-test, which exercises both acceptance and rejection paths.
//!
//! The on-disk structures are read with `read_unaligned` into ordinary
//! `repr(C)` values, so an unaligned program-header table in the input image
//! cannot create misaligned references.

use core::ffi::c_char;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use crate::gdt::arch_nx_enabled;
use crate::kpanic::kernel_panic;
use crate::mem::memset;
use crate::pmm::{pmm_alloc_page, pmm_free_page, pmm_get_free_pages, pmm_is_initialized};
use crate::vmm::{
    vm_create_address_space, vm_destroy_address_space, vm_get_mapped_pages,
    vm_get_page_flags_in, vm_get_page_table_count, vm_get_physical_in, vm_is_initialized,
    vm_map_page_in, vm_phys_to_virt, vm_user_range_valid,
};

const VMM_PAGE_SIZE: u64 = 4096;

const ELF_PT_NULL: u32 = 0;
const ELF_PT_LOAD: u32 = 1;
const ELF_PT_NOTE: u32 = 4;
const ELF_PT_PHDR: u32 = 6;
const ELF_PT_GNU_EH_FRAME: u32 = 0x6474_E550;
const ELF_PT_GNU_STACK: u32 = 0x6474_E551;
const ELF_PF_X: u32 = 1;
const ELF_PF_W: u32 = 2;
const ELF_PF_R: u32 = 4;

const USER_MIN_ADDRESS: u64 = 0x0000_0000_0040_0000;
const USER_MAX_ADDRESS: u64 = 0x0000_8000_0000_0000;
const USER_STACK_TOP: u64 = 0x0000_7FFF_FFFF_E000;
const USER_STACK_PAGES: u64 = 16;
const USER_STACK_BOTTOM: u64 = USER_STACK_TOP - USER_STACK_PAGES * VMM_PAGE_SIZE;
const USER_STACK_GUARD_BOTTOM: u64 = USER_STACK_BOTTOM - VMM_PAGE_SIZE;

const ELF_MAX_PROGRAM_HEADERS: usize = 128;
const ELF_MAX_IMAGE_PAGES: u64 = 16384;
const ELF_TEST_IMAGE_SIZE: usize = 0x2001;

const PAGE_WRITABLE: u64 = 0x002;
const PAGE_USER: u64 = 0x004;
const PAGE_NX: u64 = 0x8000_0000_0000_0000;

#[repr(C)]
#[derive(Clone, Copy)]
struct Elf64Header {
    ident: [u8; 16],
    type_: u16,
    machine: u16,
    version: u32,
    entry: u64,
    program_offset: u64,
    section_offset: u64,
    flags: u32,
    header_size: u16,
    program_entry_size: u16,
    program_count: u16,
    section_entry_size: u16,
    section_count: u16,
    section_names_index: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Elf64ProgramHeader {
    type_: u32,
    flags: u32,
    offset: u64,
    virtual_address: u64,
    physical_address: u64,
    file_size: u64,
    memory_size: u64,
    alignment: u64,
}

#[derive(Clone, Copy)]
struct ElfSegmentLayout {
    end: u64,
    page_start: u64,
    page_end: u64,
    load: bool,
}

// The C definitions are packed; these layouts happen to contain no padding,
// so `repr(C)` has the same size and field offsets.
const _: () = assert!(size_of::<Elf64Header>() == 64);
const _: () = assert!(size_of::<Elf64ProgramHeader>() == 56);

static mut ELF_TEST_IMAGE: [u8; ELF_TEST_IMAGE_SIZE] = [0; ELF_TEST_IMAGE_SIZE];

#[inline]
unsafe fn read_header(image: *const u8) -> Elf64Header {
    ptr::read_unaligned(image as *const Elf64Header)
}

#[inline]
unsafe fn read_program(base: *const Elf64ProgramHeader, index: usize) -> Elf64ProgramHeader {
    ptr::read_unaligned(base.add(index))
}

fn range_inside(offset: u64, length: u64, total: usize) -> bool {
    let total = total as u64;
    offset <= total && length <= total - offset
}

fn add_overflow(a: u64, b: u64, sum: &mut u64) -> bool {
    *sum = a.wrapping_add(b);
    *sum < a
}

fn validate_segment(segment: &Elf64ProgramHeader, image_size: usize,
                    layout: &mut ElfSegmentLayout) -> bool {
    let mut segment_end = 0u64;
    let loadable = segment.memory_size != 0;

    if segment.file_size > segment.memory_size
        || !range_inside(segment.offset, segment.file_size, image_size)
        || (segment.flags & !7) != 0
        || (segment.flags & (ELF_PF_W | ELF_PF_X)) == (ELF_PF_W | ELF_PF_X)
        // GNU ld can emit an empty PT_LOAD whose offset is not congruent with
        // its vaddr.  There are no bytes to map, so alignment does not matter.
        || (loadable
            && segment.alignment > 1
            && ((segment.alignment & (segment.alignment - 1)) != 0
                || (segment.virtual_address & (segment.alignment - 1))
                    != (segment.offset & (segment.alignment - 1))))
        || add_overflow(segment.virtual_address, segment.memory_size, &mut segment_end)
    {
        return false;
    }

    layout.end = segment_end;
    layout.load = loadable;
    if !layout.load {
        return true;
    }
    if segment.virtual_address < USER_MIN_ADDRESS
        || segment_end > USER_MAX_ADDRESS
        || segment_end > USER_STACK_GUARD_BOTTOM
    {
        return false;
    }
    layout.page_start = segment.virtual_address & !0xFFF;
    if add_overflow(segment_end, 0xFFF, &mut layout.page_end) {
        return false;
    }
    layout.page_end &= !0xFFF;
    layout.page_end > layout.page_start
}

unsafe fn map_segment(address_space: u64, image: *const u8,
                      segment: &Elf64ProgramHeader, layout: &ElfSegmentLayout) -> bool {
    let mut page_flags = PAGE_USER;
    if (segment.flags & ELF_PF_W) != 0 {
        page_flags |= PAGE_WRITABLE;
    }
    if (segment.flags & ELF_PF_X) == 0 && arch_nx_enabled() != 0 {
        page_flags |= PAGE_NX;
    }

    let mut address = layout.page_start;
    while address < layout.page_end {
        let physical = pmm_alloc_page();
        if physical == 0 {
            return false;
        }
        memset(vm_phys_to_virt(physical) as *mut c_void, 0, VMM_PAGE_SIZE as usize);
        if !vm_map_page_in(address_space, address, physical, page_flags) {
            pmm_free_page(physical);
            return false;
        }
        address += VMM_PAGE_SIZE;
    }

    let mut i = 0u64;
    while i < segment.file_size {
        let mut physical = 0u64;
        if !vm_get_physical_in(address_space, segment.virtual_address + i, &mut physical) {
            return false;
        }
        ptr::write(vm_phys_to_virt(physical) as *mut u8,
                   ptr::read(image.add((segment.offset + i) as usize)));
        i += 1;
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn elf_load_user(image_pointer: *const c_void, image_size: usize,
                                      address_space: *mut u64, entry_point: *mut u64,
                                      stack_pointer: *mut u64) -> bool {
    if image_pointer.is_null() || address_space.is_null() || entry_point.is_null()
        || stack_pointer.is_null() || image_size < size_of::<Elf64Header>()
    {
        return false;
    }

    let image = image_pointer as *const u8;
    let header = read_header(image);
    if header.ident[0] != 0x7F || header.ident[1] != b'E' || header.ident[2] != b'L'
        || header.ident[3] != b'F' || header.ident[4] != 2 || header.ident[5] != 1
        || header.ident[6] != 1 || header.type_ != 2 || header.machine != 62
        || header.version != 1 || header.header_size as usize != size_of::<Elf64Header>()
        || header.program_entry_size as usize != size_of::<Elf64ProgramHeader>()
        || header.program_count == 0 || header.program_count as usize > ELF_MAX_PROGRAM_HEADERS
        || !range_inside(header.program_offset,
                         header.program_count as u64 * header.program_entry_size as u64,
                         image_size)
    {
        return false;
    }

    let mut entry_executable = false;
    let mut loaded_segment = false;
    let mut image_pages = 0u64;
    let mut load_segment_count = 0u64;
    let mut layouts = [ElfSegmentLayout { end: 0, page_start: 0, page_end: 0, load: false };
        ELF_MAX_PROGRAM_HEADERS];
    let programs = image.add(header.program_offset as usize) as *const Elf64ProgramHeader;

    let program_count = header.program_count as usize;
    let mut i = 0usize;
    while i < program_count {
        let program = read_program(programs, i);
        if program.type_ != ELF_PT_LOAD {
            if program.type_ == ELF_PT_NULL || program.type_ == ELF_PT_NOTE
                || program.type_ == ELF_PT_PHDR || program.type_ == ELF_PT_GNU_EH_FRAME
            {
                i += 1;
                continue;
            }
            if program.type_ == ELF_PT_GNU_STACK && (program.flags & ELF_PF_X) == 0 {
                i += 1;
                continue;
            }
            return false;
        }
        if !validate_segment(&program, image_size, &mut layouts[i]) {
            return false;
        }
        if !layouts[i].load {
            i += 1;
            continue;
        }
        let segment_pages =
            (layouts[i].page_end - layouts[i].page_start) / VMM_PAGE_SIZE;
        if segment_pages > ELF_MAX_IMAGE_PAGES - image_pages {
            return false;
        }
        image_pages += segment_pages;
        load_segment_count += 1;
        let mut j = 0usize;
        while j < i {
            let other = read_program(programs, j);
            if other.type_ == ELF_PT_LOAD && layouts[j].load
                && layouts[i].page_start < layouts[j].page_end
                && layouts[j].page_start < layouts[i].page_end
            {
                return false;
            }
            j += 1;
        }
        loaded_segment = true;
        if (program.flags & ELF_PF_X) != 0 && header.entry >= program.virtual_address
            && header.entry < layouts[i].end
        {
            entry_executable = true;
        }
        i += 1;
    }

    if !loaded_segment || !entry_executable {
        return false;
    }

    let required_pages = image_pages + USER_STACK_PAGES + (load_segment_count + 1) * 3 + 1;
    if required_pages > pmm_get_free_pages() {
        return false;
    }

    let space = vm_create_address_space();
    if space == 0 {
        return false;
    }
    let mut i = 0usize;
    while i < program_count {
        let program = read_program(programs, i);
        if program.type_ != ELF_PT_LOAD || !layouts[i].load {
            i += 1;
            continue;
        }
        if !map_segment(space, image, &program, &layouts[i]) {
            let _ = vm_destroy_address_space(space);
            return false;
        }
        i += 1;
    }

    let mut i = 1u64;
    while i <= USER_STACK_PAGES {
        let address = USER_STACK_TOP - i * VMM_PAGE_SIZE;
        let physical = pmm_alloc_page();
        if physical == 0 {
            let _ = vm_destroy_address_space(space);
            return false;
        }
        memset(vm_phys_to_virt(physical) as *mut c_void, 0, VMM_PAGE_SIZE as usize);
        let mut flags = PAGE_USER | PAGE_WRITABLE;
        if arch_nx_enabled() != 0 {
            flags |= PAGE_NX;
        }
        if !vm_map_page_in(space, address, physical, flags) {
            pmm_free_page(physical);
            let _ = vm_destroy_address_space(space);
            return false;
        }
        i += 1;
    }

    *address_space = space;
    *entry_point = header.entry;
    *stack_pointer = USER_STACK_TOP;
    true
}

unsafe fn test_image() -> *mut u8 {
    ptr::addr_of_mut!(ELF_TEST_IMAGE) as *mut u8
}

unsafe fn test_read_header() -> Elf64Header {
    read_header(test_image())
}

unsafe fn test_write_header(header: &Elf64Header) {
    ptr::write_unaligned(test_image() as *mut Elf64Header, *header);
}

unsafe fn test_read_program(index: usize) -> Elf64ProgramHeader {
    let header = test_read_header();
    let base = test_image().add(header.program_offset as usize) as *const Elf64ProgramHeader;
    read_program(base, index)
}

unsafe fn test_write_program(index: usize, program: &Elf64ProgramHeader) {
    let header = test_read_header();
    let base = test_image().add(header.program_offset as usize) as *mut Elf64ProgramHeader;
    ptr::write_unaligned(base.add(index), *program);
}

unsafe fn test_build_image() {
    let image = test_image();
    memset(image as *mut c_void, 0, ELF_TEST_IMAGE_SIZE);

    let mut header: Elf64Header = core::mem::zeroed();
    header.ident[0] = 0x7F;
    header.ident[1] = b'E';
    header.ident[2] = b'L';
    header.ident[3] = b'F';
    header.ident[4] = 2;
    header.ident[5] = 1;
    header.ident[6] = 1;
    header.type_ = 2;
    header.machine = 62;
    header.version = 1;
    header.entry = USER_MIN_ADDRESS;
    header.program_offset = size_of::<Elf64Header>() as u64;
    header.header_size = size_of::<Elf64Header>() as u16;
    header.program_entry_size = size_of::<Elf64ProgramHeader>() as u16;
    header.program_count = 2;
    test_write_header(&header);

    let mut program: Elf64ProgramHeader = core::mem::zeroed();
    program.type_ = ELF_PT_LOAD;
    program.flags = ELF_PF_R | ELF_PF_X;
    program.offset = 0x1000;
    program.virtual_address = USER_MIN_ADDRESS;
    program.file_size = 1;
    program.memory_size = VMM_PAGE_SIZE;
    program.alignment = VMM_PAGE_SIZE;
    test_write_program(0, &program);

    program = core::mem::zeroed();
    program.type_ = ELF_PT_LOAD;
    program.flags = ELF_PF_R | ELF_PF_W;
    program.offset = 0x2000;
    program.virtual_address = USER_MIN_ADDRESS + 2 * VMM_PAGE_SIZE;
    program.file_size = 1;
    program.memory_size = 2 * VMM_PAGE_SIZE;
    program.alignment = VMM_PAGE_SIZE;
    test_write_program(1, &program);
}

unsafe fn test_expect_rejected(image: *const c_void, image_size: usize) {
    let free_before = pmm_get_free_pages();
    let mapped_before = vm_get_mapped_pages();
    let tables_before = vm_get_page_table_count();
    let mut address_space = 0u64;
    let mut entry_point = 0u64;
    let mut stack_pointer = 0u64;
    if elf_load_user(image, image_size, &mut address_space, &mut entry_point, &mut stack_pointer)
        || pmm_get_free_pages() != free_before
        || vm_get_mapped_pages() != mapped_before
        || vm_get_page_table_count() != tables_before
    {
        kernel_panic(b"ELF_SELF_TEST_REJECTION_FAILED\0".as_ptr() as *const c_char);
    }
}

#[no_mangle]
pub unsafe extern "C" fn elf_self_test() {
    if !pmm_is_initialized() || !vm_is_initialized() {
        kernel_panic(b"ELF_SELF_TEST_NOT_INITIALIZED\0".as_ptr() as *const c_char);
    }
    test_build_image();

    let free_before = pmm_get_free_pages();
    let mapped_before = vm_get_mapped_pages();
    let tables_before = vm_get_page_table_count();
    let mut address_space = 0u64;
    let mut entry_point = 0u64;
    let mut stack_pointer = 0u64;
    if !elf_load_user(test_image() as *const c_void, ELF_TEST_IMAGE_SIZE,
                      &mut address_space, &mut entry_point, &mut stack_pointer)
        || entry_point != USER_MIN_ADDRESS || stack_pointer != USER_STACK_TOP
        || !vm_user_range_valid(address_space, USER_MIN_ADDRESS, 1)
        || !vm_user_range_valid(address_space, USER_MIN_ADDRESS + 2 * VMM_PAGE_SIZE, 1)
        || !vm_user_range_valid(address_space, USER_STACK_BOTTOM, 1)
        || vm_user_range_valid(address_space, USER_STACK_GUARD_BOTTOM, 1)
    {
        if address_space != 0 {
            let _ = vm_destroy_address_space(address_space);
        }
        kernel_panic(b"ELF_SELF_TEST_LOAD_FAILED\0".as_ptr() as *const c_char);
    }

    let mut code_flags = 0u64;
    let mut data_flags = 0u64;
    let mut stack_flags = 0u64;
    if !vm_get_page_flags_in(address_space, USER_MIN_ADDRESS, &mut code_flags)
        || !vm_get_page_flags_in(address_space, USER_MIN_ADDRESS + 2 * VMM_PAGE_SIZE,
                                 &mut data_flags)
        || !vm_get_page_flags_in(address_space, USER_STACK_BOTTOM, &mut stack_flags)
    {
        let _ = vm_destroy_address_space(address_space);
        kernel_panic(b"ELF_SELF_TEST_PERMISSIONS_FAILED\0".as_ptr() as *const c_char);
    }
    let expected_nx = if arch_nx_enabled() != 0 { PAGE_NX } else { 0 };
    if (code_flags & (PAGE_USER | PAGE_WRITABLE | PAGE_NX)) != PAGE_USER {
        let _ = vm_destroy_address_space(address_space);
        kernel_panic(b"ELF_SELF_TEST_CODE_FLAGS_FAILED\0".as_ptr() as *const c_char);
    }
    if (data_flags & (PAGE_USER | PAGE_WRITABLE | PAGE_NX))
        != (PAGE_USER | PAGE_WRITABLE | expected_nx)
    {
        let _ = vm_destroy_address_space(address_space);
        kernel_panic(b"ELF_SELF_TEST_DATA_FLAGS_FAILED\0".as_ptr() as *const c_char);
    }
    if (stack_flags & (PAGE_USER | PAGE_WRITABLE | PAGE_NX))
        != (PAGE_USER | PAGE_WRITABLE | expected_nx)
    {
        let _ = vm_destroy_address_space(address_space);
        kernel_panic(b"ELF_SELF_TEST_STACK_FLAGS_FAILED\0".as_ptr() as *const c_char);
    }
    if !vm_destroy_address_space(address_space)
        || pmm_get_free_pages() != free_before
        || vm_get_mapped_pages() != mapped_before
        || vm_get_page_table_count() != tables_before
    {
        kernel_panic(b"ELF_SELF_TEST_RECLAIM_FAILED\0".as_ptr() as *const c_char);
    }

    let image = test_image();
    ptr::write(image, 0);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();
    test_expect_rejected(image as *const c_void, size_of::<Elf64Header>() - 1);
    test_build_image();

    let mut header = test_read_header();
    header.ident[4] = 1;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.ident[5] = 2;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.header_size = 0;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.program_entry_size = 0;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.program_count = ELF_MAX_PROGRAM_HEADERS as u16 + 1;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.program_offset = u64::MAX - 8;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    let mut program = test_read_program(0);
    program.type_ = 3;
    test_write_program(0, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(0);
    program.type_ = 2;
    test_write_program(0, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(0);
    program.type_ = 7;
    test_write_program(0, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(0);
    program.type_ = 0x6000_0000;
    test_write_program(0, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(0);
    program.flags |= ELF_PF_W;
    test_write_program(0, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    let first = test_read_program(0);
    program = test_read_program(1);
    program.virtual_address = first.virtual_address;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(1);
    program.file_size = program.memory_size + 1;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(1);
    program.offset = ELF_TEST_IMAGE_SIZE as u64;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(1);
    program.alignment = 3;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(1);
    program.virtual_address = u64::MAX - 0xFFF;
    program.memory_size = 0x2000;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(1);
    program.virtual_address = USER_MAX_ADDRESS;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    program = test_read_program(1);
    program.virtual_address = USER_STACK_GUARD_BOTTOM;
    program.memory_size = VMM_PAGE_SIZE;
    test_write_program(1, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.entry = USER_MIN_ADDRESS + 1;
    test_write_header(&header);
    program = test_read_program(0);
    program.flags = ELF_PF_R;
    test_write_program(0, &program);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);
    test_build_image();

    header = test_read_header();
    header.machine = 3;
    test_write_header(&header);
    test_expect_rejected(image as *const c_void, ELF_TEST_IMAGE_SIZE);

    memset(image as *mut c_void, 0, ELF_TEST_IMAGE_SIZE);
}
