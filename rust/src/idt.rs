//! Interrupt Descriptor Table, PIC remap, and exception dispatch.
//!
//! Rust port of `src/arch/x86_64/idt.c`.  The interrupt stubs stay in
//! `src/arch/x86_64/isr.s`; their stack layout is:
//!
//!   [0..14]  r15..rax (pushed by the stub)
//!   [15]     vector (no-error) or error code (error frame)
//!   [16]     RIP
//!   [17]     CS
//!   [18]     RFLAGS
//!   [19]     RSP (if privilege change)
//!   [20]     SS  (if privilege change)
//!
//! This must be kept in sync with the assembly.

use core::ffi::c_char;
use core::ptr;

use crate::kpanic::{CpuRegFrame, kernel_panic_exception, kernel_panic_page_fault};
use crate::time::time_tick;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct IdtEntry {
    pub offset_low: u16,
    pub selector: u16,
    pub ist: u8,
    pub attributes: u8,
    pub offset_mid: u16,
    pub offset_high: u32,
    pub zero: u32,
}

impl IdtEntry {
    const ZERO: IdtEntry = IdtEntry {
        offset_low: 0,
        selector: 0,
        ist: 0,
        attributes: 0,
        offset_mid: 0,
        offset_high: 0,
        zero: 0,
    };
}

#[repr(C, packed)]
pub struct IdtPtr {
    pub limit: u16,
    pub base: u64,
}

static mut IDT: [IdtEntry; 256] = [IdtEntry::ZERO; 256];
static mut IDTR: IdtPtr = IdtPtr { limit: 0, base: 0 };

extern "C" {
    fn isr0();
    fn isr1();
    fn isr2();
    fn isr3();
    fn isr4();
    fn isr5();
    fn isr6();
    fn isr7();
    fn isr8();
    fn isr10();
    fn isr11();
    fn isr12();
    fn isr13();
    fn isr14();
    fn isr16();
    fn isr17();
    fn isr18();
    fn isr19();
    fn isr20();
    fn isr21();
    fn isr28();
    fn isr29();
    fn isr30();
    fn isr31();

    fn keyboard_isr_stub();
    fn timer_isr_stub();
    fn syscall_isr_stub();
    fn keyboard_init();

    fn process_timer_interrupt(frame: *mut u64) -> *mut u64;
    fn user_process_fault(saved_registers: *mut u64, vector: u64, rip: u64,
                          error_code: u64) -> *mut u64;
}

static EXCEPTION_NAMES: [&[u8]; 32] = [
    b"Divide Error\0",
    b"Debug\0",
    b"Non-Maskable Interrupt\0",
    b"Breakpoint\0",
    b"Overflow\0",
    b"Bound Range Exceeded\0",
    b"Invalid Opcode\0",
    b"Device Not Available\0",
    b"Double Fault\0",
    b"Coprocessor Segment Overrun\0",
    b"Invalid TSS\0",
    b"Segment Not Present\0",
    b"Stack-Segment Fault\0",
    b"General Protection Fault\0",
    b"Page Fault\0",
    b"Reserved\0",
    b"x87 Floating-Point Exception\0",
    b"Alignment Check\0",
    b"Machine Check\0",
    b"SIMD Floating-Point Exception\0",
    b"Virtualization Exception\0",
    b"Control Protection Exception\0",
    b"Reserved\0",
    b"Reserved\0",
    b"Reserved\0",
    b"Reserved\0",
    b"Reserved\0",
    b"Reserved\0",
    b"Reserved\0",
    b"Hypervisor Injection Exception\0",
    b"VMM Communication Exception\0",
    b"Security Exception\0",
];

const UNKNOWN: &[u8] = b"Unknown Exception\0";

#[inline]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                     options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn io_wait() {
    outb(0x80, 0);
}

unsafe fn pic_remap() {
    outb(0x20, 0x11);
    io_wait();
    outb(0xA0, 0x11);
    io_wait();

    outb(0x21, 0x20);
    io_wait();
    outb(0xA1, 0x28);
    io_wait();

    outb(0x21, 0x04);
    io_wait();
    outb(0xA1, 0x02);
    io_wait();

    outb(0x21, 0x01);
    io_wait();
    outb(0xA1, 0x01);
    io_wait();

    outb(0x21, 0xFC);
    outb(0xA1, 0xFF);
}

#[no_mangle]
pub unsafe extern "C" fn idt_set_gate(num: u8, base: u64, sel: u16, flags: u8) {
    let entry = ptr::addr_of_mut!(IDT).cast::<IdtEntry>().add(num as usize);
    (*entry).offset_low = (base & 0xFFFF) as u16;
    (*entry).selector = sel;
    (*entry).ist = 0;
    (*entry).attributes = flags;
    (*entry).offset_mid = ((base >> 16) & 0xFFFF) as u16;
    (*entry).offset_high = ((base >> 32) & 0xFFFF_FFFF) as u32;
    (*entry).zero = 0;
}

#[no_mangle]
pub unsafe extern "C" fn timer_interrupt_handler(stack: *mut u64) -> *mut u64 {
    outb(0x20, 0x20);
    time_tick();
    process_timer_interrupt(stack)
}

#[no_mangle]
pub unsafe extern "C" fn exception_handler_noerr(stack: *mut u64, vector: u64) -> *mut u64 {
    let mut name: *const u8 = UNKNOWN.as_ptr();
    let cpu_frame = stack.add(15);
    let rip = *cpu_frame;
    let cs = *cpu_frame.add(1);
    let rflags = *cpu_frame.add(2);

    if (cs & 3) == 3 {
        return user_process_fault(stack, vector, rip, 0);
    }
    if vector < 32 {
        name = EXCEPTION_NAMES[vector as usize].as_ptr();
    }

    kernel_panic_exception(name as *const c_char, vector as u8, name as *const c_char,
                           0, rip, cs, rflags, 0, 0);
    ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn exception_handler_err(stack: *mut u64, vector: u64) -> *mut u64 {
    let mut name: *const u8 = UNKNOWN.as_ptr();
    let cpu_frame = stack.add(15);
    let error_code = *cpu_frame;
    let rip = *cpu_frame.add(1);
    let cs = *cpu_frame.add(2);
    let rflags = *cpu_frame.add(3);

    if (cs & 3) == 3 {
        return user_process_fault(stack, vector, rip, error_code);
    }
    if vector < 32 {
        name = EXCEPTION_NAMES[vector as usize].as_ptr();
    }

    if vector == 14 {
        let fault_address: u64;
        core::arch::asm!("mov {}, cr2", out(reg) fault_address,
                         options(nomem, nostack, preserves_flags));

        let frame = CpuRegFrame {
            rax: *stack.add(14),
            rbx: *stack.add(13),
            rcx: *stack.add(12),
            rdx: *stack.add(11),
            rsi: *stack.add(10),
            rdi: *stack.add(9),
            rbp: *stack.add(8),
            r8: *stack.add(7),
            r9: *stack.add(6),
            r10: *stack.add(5),
            r11: *stack.add(4),
            r12: *stack.add(3),
            r13: *stack.add(2),
            r14: *stack.add(1),
            r15: *stack.add(0),
            rip,
            cs,
            rflags,
        };

        kernel_panic_page_fault(b"Page Fault\0".as_ptr() as *const c_char, vector as u8,
                                name as *const c_char, error_code, fault_address,
                                rip, cs, rflags, 0, 0, &frame);
        return ptr::null_mut();
    }

    kernel_panic_exception(name as *const c_char, vector as u8, name as *const c_char,
                           error_code, rip, cs, rflags, 0, 0);
    ptr::null_mut()
}

#[inline]
fn gate_addr(f: unsafe extern "C" fn()) -> u64 {
    f as *const () as u64
}

#[no_mangle]
pub unsafe extern "C" fn idt_init() {
    let idt = ptr::addr_of_mut!(IDT).cast::<IdtEntry>();
    let idtr = ptr::addr_of_mut!(IDTR);
    (*idtr).limit = (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16;
    (*idtr).base = idt as u64;

    pic_remap();

    let mut cs: u16;
    core::arch::asm!("mov {0:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags));

    idt_set_gate(0, gate_addr(isr0), cs, 0x8E);
    idt_set_gate(1, gate_addr(isr1), cs, 0x8E);
    idt_set_gate(2, gate_addr(isr2), cs, 0x8E);
    idt_set_gate(3, gate_addr(isr3), cs, 0x8E);
    idt_set_gate(4, gate_addr(isr4), cs, 0x8E);
    idt_set_gate(5, gate_addr(isr5), cs, 0x8E);
    idt_set_gate(6, gate_addr(isr6), cs, 0x8E);
    idt_set_gate(7, gate_addr(isr7), cs, 0x8E);
    idt_set_gate(8, gate_addr(isr8), cs, 0x8E);
    idt_set_gate(10, gate_addr(isr10), cs, 0x8E);
    idt_set_gate(11, gate_addr(isr11), cs, 0x8E);
    idt_set_gate(12, gate_addr(isr12), cs, 0x8E);
    idt_set_gate(13, gate_addr(isr13), cs, 0x8E);
    idt_set_gate(14, gate_addr(isr14), cs, 0x8E);
    idt_set_gate(16, gate_addr(isr16), cs, 0x8E);
    idt_set_gate(17, gate_addr(isr17), cs, 0x8E);
    idt_set_gate(18, gate_addr(isr18), cs, 0x8E);
    idt_set_gate(19, gate_addr(isr19), cs, 0x8E);
    idt_set_gate(20, gate_addr(isr20), cs, 0x8E);
    idt_set_gate(21, gate_addr(isr21), cs, 0x8E);
    idt_set_gate(28, gate_addr(isr28), cs, 0x8E);
    idt_set_gate(29, gate_addr(isr29), cs, 0x8E);
    idt_set_gate(30, gate_addr(isr30), cs, 0x8E);
    idt_set_gate(31, gate_addr(isr31), cs, 0x8E);
    idt_set_gate(0x21, gate_addr(keyboard_isr_stub), cs, 0x8E);
    idt_set_gate(0x20, gate_addr(timer_isr_stub), cs, 0x8E);
    idt_set_gate(0x80, gate_addr(syscall_isr_stub), cs, 0xEE);

    core::arch::asm!("lidt [{}]", in(reg) idtr, options(readonly, nostack, preserves_flags));

    let divisor: u16 = (1_193_182u32 / 100u32) as u16;
    outb(0x43, 0x36);
    outb(0x40, (divisor & 0xFF) as u8);
    outb(0x40, (divisor >> 8) as u8);
    keyboard_init();

    core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
}
