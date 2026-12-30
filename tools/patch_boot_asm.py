#!/usr/bin/env python3
"""Patch stage2.asm constants and El Torito layout for the current build."""
import argparse
import os
import re
import subprocess


def align_up(value, alignment):
    return (value + alignment - 1) & ~(alignment - 1)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("kernel")
    parser.add_argument("src")
    parser.add_argument("dst")
    parser.add_argument("--kernel-bin", required=True)
    parser.add_argument("--clonkfs", required=True)
    parser.add_argument("--layout", required=True)
    parser.add_argument("--default-mode", type=int, default=0)
    args = parser.parse_args()

    header = subprocess.check_output(["readelf", "-h", args.kernel], text=True)
    sections = subprocess.check_output(["readelf", "-S", args.kernel], text=True)
    entry = re.search(r"Entry point address:\s+(0x[0-9a-f]+)", header).group(1)
    match = re.search(
        r"\.bss\s+NOBITS\s+([0-9a-f]+)\s+([0-9a-f]+)\s*\n\s*([0-9a-f]+)",
        sections,
    )
    bss_addr = int(match.group(1), 16)
    bss_size = int(match.group(3), 16)
    bss_phys = 0x200000 + (bss_addr - 0xFFFFFFFF80000000)
    bss_dwords = (bss_size + 3) // 4

    kernel_lba = 32
    kernel_bin_size = os.path.getsize(args.kernel_bin)
    clonkfs_size = os.path.getsize(args.clonkfs)
    kernel_sectors = (kernel_bin_size + 511) // 512
    clonkfs_sectors = (clonkfs_size + 511) // 512
    # Keep the ClonkFS file offset aligned to a 2048-byte CD sector.
    clonkfs_lba = kernel_lba + ((kernel_bin_size + 2047) // 2048) * 4
    boot_img_sectors = clonkfs_lba + clonkfs_sectors

    image_end = max(0x200000 + kernel_sectors * 512, bss_phys + bss_size)
    stack_base = align_up(image_end, 0x10000)
    stack_top = stack_base + 0x10000
    clonkfs_dst = align_up(stack_top, 0x10000)
    stack_virt = 0xFFFFFFFF80000000 + (stack_top - 0x200000)

    text = open(args.src).read()
    text = re.sub(r"(%define\s+KERNEL_SECTORS\s+)\d+", rf"\g<1>{kernel_sectors}", text)
    text = re.sub(r"(%define\s+CLONKFS_LBA\s+)\d+", rf"\g<1>{clonkfs_lba}", text)
    text = re.sub(r"(%define\s+CLONKFS_SECTORS\s+)\d+", rf"\g<1>{clonkfs_sectors}", text)
    text = re.sub(r"(%define\s+CLONKFS_DST\s+)0x[0-9A-Fa-f]+", rf"\g<1>{hex(clonkfs_dst)}", text)
    text = re.sub(r"(%define\s+DEFAULT_MODE\s+)\d+", rf"\g<1>{args.default_mode}", text)
    text = re.sub(r"mov rax,0xFFFFFFFF[0-9A-Fa-f]+", "mov rax," + entry, text)
    text = re.sub(r"mov rsp,0xFFFFFFFF[0-9A-Fa-f]+", "mov rsp," + hex(stack_virt), text)
    text = re.sub(
        r"(; zero BSS\n\s*mov edi,)0x[0-9A-Fa-f]+",
        lambda m: m.group(1) + hex(bss_phys),
        text,
    )
    text = re.sub(
        r"(; zero BSS\n\s*mov edi,0x[0-9A-Fa-f]+\n\s*xor eax,eax\n\s*mov ecx,)0x[0-9A-Fa-f]+",
        lambda m: m.group(1) + hex(bss_dwords),
        text,
    )
    open(args.dst, "w").write(text)

    with open(args.layout, "w") as layout:
        layout.write(f"KERNEL_LBA={kernel_lba}\n")
        layout.write(f"KERNEL_SECTORS={kernel_sectors}\n")
        layout.write(f"CLONKFS_LBA={clonkfs_lba}\n")
        layout.write(f"CLONKFS_SECTORS={clonkfs_sectors}\n")
        layout.write(f"BOOT_IMG_SECTORS={boot_img_sectors}\n")

    print(
        f"patched {args.dst}: entry={entry} bss_phys={hex(bss_phys)} "
        f"bss_dwords={hex(bss_dwords)} kernel_sectors={kernel_sectors} "
        f"clonkfs_lba={clonkfs_lba} clonkfs_sectors={clonkfs_sectors} "
        f"clonkfs_dst={hex(clonkfs_dst)} stack_top={hex(stack_virt)} "
        f"default_mode={args.default_mode}"
    )


if __name__ == "__main__":
    main()
