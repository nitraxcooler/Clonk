# Clonk

> A hobby operating system built from scratch in Rust for x86-64, with a custom
> legacy BIOS bootloader and a small Ring 3 userspace.

Clonk is an actively developed learning project for operating-system
development. It is not a general-purpose or production-ready operating system.

The kernel boots into an interactive Ring 3 `/init` shell on virtual terminal
`tty2`. Pressing `F1` stops `/init` and shows the kernel shell on `tty1`.
Pressing `F2` from the kernel shell relaunches `/init` on `tty2`. The runtime
`version` command reports **v0.1.1**.

## Current features

- Custom two-stage x86-64 bootloader (`boot/stage1.asm`, `boot/stage2.asm`)
  with an El Torito boot menu and dynamic kernel/ClonkFS loading
- Higher-half kernel linked at `0xFFFFFFFF80000000`, loaded at physical
  `0x200000`
- GDT/TSS, IDT/ISR, CPU exception handling, and kernel panic diagnostics
- Physical memory manager, 4-level page tables, and kernel heap
- ACPI, local APIC, I/O APIC, and minimal SMP startup
- PCI enumeration and an AHCI SATA driver with bounded LBA48 DMA reads/writes
  and cache flushes
- PS/2 keyboard input, TTY line buffering, four framebuffer virtual terminals,
  and a custom 8x16 bitmap font
- Block-device registry, Limine/boot-info RAM disk support, VFS, ClonkFS, and
  FAT32
- Bounded static ELF64 loader, per-process address spaces, eight-slot process
  table, PIT-driven round-robin scheduling, and filesystem-backed `exec`
- `int 0x80` syscall ABI for console, keyboard, filesystem, pipe, descriptor,
  process, time, and panic operations
- e1000 network driver with ARP, IPv4, ICMP, UDP, DHCP, DNS, and basic
  TCP/HTTP client commands
- Interactive user shell with pipes, redirection, chained statements,
  conditionals, loops, variables, and many Unix-like utilities

## Project structure

```text
Clonk/
├── arch/        # x86-64 GDT/TSS, IDT/ISR, user mode, APIC, SMP
├── boot/        # Custom stage1/stage2 BIOS bootloader
├── drivers/     # PCI, ACPI, APIC, AHCI, RAM disk, e1000, block devices
├── fs/          # VFS, ClonkFS, FAT32
├── io/          # Keyboard, TTY, virtual terminals, bitmap font
├── iso_root/    # ISO staging files and legacy Limine configuration files
├── kernel/      # Kernel entry point, storage mount, shell startup
├── mm/          # PMM, VMM, heap, freestanding memory helpers
├── net/         # ARP, IPv4, ICMP, UDP, DHCP, DNS, TCP/HTTP
├── shell/       # Kernel shell
├── support/     # Panic screen, serial, strings, time
├── task/        # ELF loader, processes, syscalls, user memory/file handles
├── tools/       # Image generators and boot patch script
├── user/        # Ring 3 /init shell and bundled test ELF sources
├── GNUmakefile
└── linker.lds
```

Generated objects, disk images, and ISOs live under `build/` and are not
committed.

## Boot and disk layout

The ISO uses a custom El Torito boot image, not Limine. `iso_root/boot/limine*.conf`
files remain in the tree but are not used by the current boot path.

`tools/patch_boot_asm.py` patches the stage2 constants from the current build:

- kernel entry point and BSS clear range
- kernel size, ClonkFS size, ClonkFS boot-image LBA, and ClonkFS load address
- kernel boot stack address, placed after the kernel image/BSS and before the
  ClonkFS image so the stack cannot overlap kernel data
- optional default boot mode (normal, recovery, AHCI FAT32, AHCI ClonkFS)

Boot menu choices (and AHCI default ISO variants):

```text
1) Clonk                 ClonkFS RAM disk (default)
2) Clonk Recovery        Do not mount a root filesystem
3) Clonk AHCI FAT32      Use sata0 as a persistent FAT32 root
4) Clonk AHCI ClonkFS    Use sata0 as a persistent ClonkFS root
```

Stage2 reads the kernel and ClonkFS image from the ISO using BIOS `INT 13h`
through a low-memory bounce buffer, copying each chunk above 1 MiB in 32-bit
protected mode. This avoids the legacy VGA memory hole at `0xA0000` and allows
the kernel to grow past the low-memory limits.

## Building

Requirements:

- GNU Make
- Python 3
- NASM
- `xorriso`
- QEMU
- Clang and `ld.lld` (on Windows: MSYS2 `clang64` at `C:/msys64`; on other hosts:
  `cc` and `ld`)
- Rust compiler with the `x86_64-unknown-none` target

The Makefile uses `.toolchain/bin/rustc` when present. If it is absent, the
Makefile falls back to `rustc` from `PATH` and finds that toolchain's `libcore`
automatically:

```bash
rustup target add x86_64-unknown-none
make
```

Useful targets:

```bash
make            # Build build/clonk.iso
make run        # Build and run the standard ClonkFS RAM-disk image
make run-clonkfs  # Run build/clonkfs.img as a virtio disk (no virtio driver yet)
make run-ahci   # Run AHCI persistent FAT32 test on QEMU q35
make run-clonkfs-ahci  # Run AHCI persistent ClonkFS test on QEMU q35
make clonkfs-image     # Rebuild build/clonkfs.img
make clean      # Remove build/
```

The Makefile selects a graphical display when `DISPLAY` or `WAYLAND_DISPLAY` is
set, otherwise QEMU uses `-display none`. Serial output defaults to stdio.

`run-ahci` creates `build/ahci-test.img` (64 MiB FAT32 with AHCI markers) only
when absent and attaches it as `sata0` on QEMU's ICH9 AHCI controller. Removing
that image or running `make clean` starts with a fresh disk. The standard and
recovery RAM-disk images are volatile; changes are lost on reboot.

## Shells and commands

### Kernel shell (`tty1`)

`help`, `clear`, `version`, `poweroff`, `reboot`, `echo`, `mem`, `vmem`,
`heap`, `selftest`, `panic`, `pfault`, `badalloc`, `blkinfo`, `lspci`, `fsck`,
`nettest`, `ip`, `arp`, `ping`, `dhcp`, `dns`, `http`, `wget`, `pwd`, `cd`,
`ls`, `cat`, `touch`, `write`, `rm`, `mkdir`, `rmdir`, `history`, `set`,
`unset`, `true`, `false`, `test`, `[`, `which`; plus shell control syntax
(`;`, `&&`, `||`, `if/elif/else/fi`, `while/do/done`, `for/in/do/done`, and
`$VAR` expansion).

### Ring 3 `/init` shell (`tty2`)

`help`, `panic`, `echo`, `printf`, `clear`, `version`, `uname`, `pwd`, `cd`,
`ls`, `cat`, `touch`, `write`, `cp`, `mv`, `mkdir`, `rm`, `unlink`, `rmdir`,
`seq`, `factor`, `expr`, `wc`, `head`, `tail`, `grep`, `sort`, `uniq`, `rev`,
`nl`, `strings`, `tr`, `cut`, `diff`, `basename`, `dirname`, `realpath`,
`history`, `ps`, `kill`, `wait`, `date`, `uptime`, `pid`, `sleep`, `tee`,
`hexdump`, `od`, `comm`, `join`, `fold`, `expand`, `tac`, `paste`, `unexpand`,
`true`, `false`, `test`, `[`, `set`, `unset`, `export`, `exec`, `spawn`, `run`,
`exit`; plus pipes, `<`, `>`, `>>`, `;`, `&&`, `||`, `if/while/for`.

The syscall ABI uses `RAX` for the call ID, `RDI`, `RSI`, `RDX` for arguments,
and `RAX` for the signed return value. IDs 1-26 cover console, keyboard,
filesystem, process, pipe, descriptor, time, and panic operations.

## Filesystems and storage

- **ClonkFS:** native filesystem, version 1, 512-byte blocks, inode and data
  bitmaps, metadata checksums, a minimal metadata journal, fsck health
  reporting, and a read/write VFS operation set. Files use direct blocks and
  support names up to 31 characters.
- **FAT32:** read/write and directory operations with 8.3 names, no long
  filenames, and no journal.
- **RAM disk:** the standard boot image carries `clonkfs.img`; its changes are
  volatile. `build/fat32.img` is generated for recovery and AHCI test images.
  The generated ClonkFS and FAT32 images bundle the test ELF programs used by
  the `/init` `run` command.
- **AHCI:** the driver discovers PCI AHCI controllers, identifies 512-byte ATA
  disks, and uses bounded LBA48 DMA with a single polling command slot. It does
  not support NCQ, ATAPI, hot-plug, or arbitrary controllers.

## Verification

Verified in QEMU with the standard and AHCI boot paths:

- Boot menu and CD chunk loader
- Kernel self-tests (PMM, VMM, ELF, userspace syscall validation)
- ClonkFS RAM-disk root mount and fsck (`checksum=ok repairs=0`)
- FAT32 AHCI persistent root and ClonkFS AHCI persistent root
- Ring 3 `/init` shell: full 166-command regression suite passed with no
  timeouts, including `run`, `spawn`, `kill`, `wait`, pipes, redirection,
  variables, and loops
- Kernel shell `help` and `panic`, plus `F1`/`F2` terminal switching
- Framebuffer display output via QEMU screen capture, including the red
  `KERNEL PANIC` screen for both the `/init` `panic` command and the kernel
  shell `panic` command

QEMU success does not guarantee compatibility with physical hardware. Physical
hardware, kernel-shell commands other than `help` and `panic`, and panic layout
fit for long page-fault diagnostics were not tested.

## License

Clonk is licensed under the MIT License; see `LICENSE`.
