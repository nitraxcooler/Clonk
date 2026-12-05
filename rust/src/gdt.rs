//! Global Descriptor Table, TSS, and CPU feature setup.
//!
//! Rust port of `src/arch/x86_64/gdt.c`.  The GDT layout is kept identical:
//!
//!   0x00 null
//!   0x08 ring0 code
//!   0x10 ring0 data
//!   0x18 ring3 data
//!   0x20 ring3 code
//!   0x28 TSS (16-byte descriptor across entries 5 and 6)
//!
//! `arch_load_gdt` itself remains in assembly (`usermode.s`).

use core::mem::size_of;
use core::ptr;

#[repr(C, packed)]
pub struct GdtPointer {
    pub limit: u16,
    pub base: u64,
}

#[repr(C, packed)]
pub struct Tss64 {
    pub reserved0: u32,
    pub rsp0: u64,
    pub rsp1: u64,
    pub rsp2: u64,
    pub reserved1: u64,
    pub ist1: u64,
    pub ist2: u64,
    pub ist3: u64,
    pub ist4: u64,
    pub ist5: u64,
    pub ist6: u64,
    pub ist7: u64,
    pub reserved2: u64,
    pub reserved3: u16,
    pub iomap_base: u16,
}

impl Tss64 {
    const ZERO: Tss64 = Tss64 {
        reserved0: 0,
        rsp0: 0,
        rsp1: 0,
        rsp2: 0,
        reserved1: 0,
        ist1: 0,
        ist2: 0,
        ist3: 0,
        ist4: 0,
        ist5: 0,
        ist6: 0,
        ist7: 0,
        reserved2: 0,
        reserved3: 0,
        iomap_base: 0,
    };
}

#[repr(align(16))]
struct AlignedGdt([u64; 7]);

#[repr(align(16))]
struct AlignedTss(Tss64);

#[repr(align(16))]
struct AlignedStack([u8; 16384]);

static mut GDT: AlignedGdt = AlignedGdt([0; 7]);
static mut TSS: AlignedTss = AlignedTss(Tss64::ZERO);
static mut RING0_STACK: AlignedStack = AlignedStack([0; 16384]);
static mut NX_SUPPORTED: bool = false;
static mut NX_ENABLED: bool = false;

extern "C" {
    fn arch_load_gdt(pointer: *const GdtPointer);
}

fn tss_descriptor(base: u64, limit: u32) -> u64 {
    (limit as u64 & 0xFFFF)
        | ((base & 0xFF_FFFF) << 16)
        | (0x89u64 << 40)
        | (((limit as u64 >> 16) & 0x0F) << 48)
        | (((base >> 24) & 0xFF) << 56)
}

#[no_mangle]
pub unsafe extern "C" fn arch_set_kernel_stack(stack_top: u64) {
    let tss = ptr::addr_of_mut!(TSS.0);
    (*tss).rsp0 = stack_top;
}

#[no_mangle]
pub unsafe extern "C" fn arch_kernel_stack_top() -> u64 {
    let base = ptr::addr_of!(RING0_STACK.0) as *const u8;
    base.add(16384) as u64
}

#[no_mangle]
pub unsafe extern "C" fn arch_nx_enabled() -> i32 {
    NX_ENABLED as i32
}

#[no_mangle]
pub unsafe extern "C" fn arch_enable_nx() {
    if !NX_SUPPORTED || NX_ENABLED {
        return;
    }
    let mut low: u32;
    let mut high: u32;
    core::arch::asm!("rdmsr", in("ecx") 0xC000_0080u32,
                     out("eax") low, out("edx") high);
    low |= 1 << 11;
    core::arch::asm!("wrmsr", in("ecx") 0xC000_0080u32,
                     in("eax") low, in("edx") high);
    NX_ENABLED = true;
}

#[no_mangle]
pub unsafe extern "C" fn arch_cpu_init() {
    core::arch::asm!("cli");

    let gdt = ptr::addr_of_mut!(GDT.0) as *mut u64;
    *gdt.add(0) = 0;
    *gdt.add(1) = 0x00AF_9A00_0000_FFFF;
    *gdt.add(2) = 0x00CF_9200_0000_FFFF;
    *gdt.add(3) = 0x00CF_F200_0000_FFFF;
    *gdt.add(4) = 0x00AF_FA00_0000_FFFF;

    let tss = ptr::addr_of_mut!(TSS.0);
    let stack_top = ptr::addr_of!(RING0_STACK.0) as *const u8;
    (*tss).rsp0 = stack_top.add(16384) as u64;
    (*tss).iomap_base = size_of::<Tss64>() as u16;

    let tss_base = tss as u64;
    *gdt.add(5) = tss_descriptor(tss_base, (size_of::<Tss64>() - 1) as u32);
    *gdt.add(6) = tss_base >> 32;

    let pointer = GdtPointer {
        limit: (size_of::<[u64; 7]>() - 1) as u16,
        base: gdt as u64,
    };
    arch_load_gdt(&pointer);

    core::arch::asm!("ltr ax", in("ax") 0x28u16);

    let (max_leaf, _, _, _) = cpuid(0x8000_0000, 0);
    if max_leaf >= 0x8000_0001 {
        let (_, _, _, edx) = cpuid(0x8000_0001, 0);
        if (edx & (1 << 20)) != 0 {
            NX_SUPPORTED = true;
        }
    }
}

/// `cpuid` wrapper.
///
/// LLVM reserves `rbx`, so it cannot be an inline-asm operand.  Save it
/// explicitly around the instruction instead.
#[inline]
unsafe fn cpuid(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let mut eax = leaf;
    let mut ecx = subleaf;
    let ebx_out: u32;
    let edx: u32;
    core::arch::asm!(
        "push rbx",
        "cpuid",
        "mov {ebx_out:e}, ebx",
        "pop rbx",
        ebx_out = out(reg) ebx_out,
        inout("eax") eax,
        inout("ecx") ecx,
        out("edx") edx,
    );
    (eax, ebx_out, ecx, edx)
}
