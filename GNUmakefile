
TARGET_TRIPLE = x86_64-elf

ifeq ($(OS),Windows_NT)
CC = C:/msys64/clang64/bin/clang
LD = C:/msys64/clang64/bin/ld.lld
else
CC = cc
LD = ld
endif
PYTHON ?= python3

# Rust freestanding toolchain (see tools/setup-rust-toolchain.sh).
RUSTC ?= $(CURDIR)/.toolchain/bin/rustc
RUST_TARGET = x86_64-unknown-none
RUST_LIB = $(BUILD_DIR)/rust/libclonk_rust.a
RUST_SOURCES = $(shell find rust/src -name '*.rs' 2>/dev/null)
RUSTFLAGS = --target $(RUST_TARGET) --crate-type staticlib --edition 2021 \
            -C panic=abort -C opt-level=2 -C code-model=large \
            -C relocation-model=static -C target-feature=-sse,-sse2 \
            -C debuginfo=0

BUILD_DIR = build
OBJ_DIR = $(BUILD_DIR)/obj
ISO_STAGE_DIR = $(BUILD_DIR)/iso_root
ISO_BOOT_DIR = $(ISO_STAGE_DIR)/boot
KERNEL = $(BUILD_DIR)/clonk.elf
ISO = $(BUILD_DIR)/clonk.iso

ifneq ($(DISPLAY)$(WAYLAND_DISPLAY),)
QEMU_DISPLAY ?= sdl
else
QEMU_DISPLAY ?= none
endif
QEMU_SERIAL ?= stdio
QEMU_MONITOR ?= none

CFLAGS = -Wall -Wextra -std=gnu11 -ffreestanding -fno-stack-protector \
         -fno-pie -fno-PIC -m64 -march=x86-64 -mno-red-zone -mcmodel=large \
         -mno-mmx -mno-sse -mno-sse2 -mno-80387 -msoft-float -I src
USER_CFLAGS = -Wall -Wextra -std=gnu11 -ffreestanding -fno-stack-protector \
              -fno-pie -m64 -march=x86-64 -mno-red-zone -mcmodel=small \
              -mno-mmx -mno-sse -mno-sse2 -mno-80387 -msoft-float -I src

ifneq ($(findstring clang,$(CC)),)
CFLAGS += --target=$(TARGET_TRIPLE)
endif

LDFLAGS = -m elf_x86_64 -nostdlib -static -no-pie -T linker.lds

C_SOURCES = \
    src/kernel/main.c \
    src/kernel/pmm.c \
    src/kernel/vmm.c \
    src/kernel/elf.c \
    src/kernel/process.c \
    src/kernel/time.c \
    src/kernel/usermode.c \
    src/kernel/tty.c \
    src/kernel/vt.c \
    src/kernel/userfs.c \
    src/kernel/usercopy.c \
    src/kernel/heap.c \
    src/kernel/blockdev.c \
    src/fs/vfs.c \
    src/fs/fat32.c \
    src/fs/clonkfs.c \
    src/graphics/font.c \
    src/arch/x86_64/idt.c \
    src/arch/x86_64/gdt.c \
    src/drivers/keyboard/keyboard.c \
    src/drivers/storage/ramdisk.c \
    src/drivers/storage/ahci.c \
    src/drivers/pci/pci.c \
    src/shell/shell.c

ASM_SOURCES = src/arch/x86_64/isr.s src/arch/x86_64/usermode.s

EMBED_OBJS = $(OBJ_DIR)/init_embed.o
OBJS = $(patsubst src/%.c,$(OBJ_DIR)/%.o,$(C_SOURCES)) \
       $(patsubst src/%.s,$(OBJ_DIR)/%.o,$(ASM_SOURCES)) \
       $(EMBED_OBJS)
DEPS = $(filter-out $(EMBED_OBJS),$(OBJS:.o=.d))

ISO_CONFIG = $(ISO_BOOT_DIR)/boot.conf
ISO_KERNEL = $(ISO_BOOT_DIR)/clonk.elf
ISO_FATIMG = $(ISO_BOOT_DIR)/fat32.img
ISO_CLONKFS_ROOT = $(ISO_BOOT_DIR)/clonkfs-root.img
ISO_INIT = $(ISO_BOOT_DIR)/init.elf
USER_INIT = $(BUILD_DIR)/userspace/init.elf
USER_INPUT_TEST = $(BUILD_DIR)/userspace/input-test.elf
USER_SCHED_A = $(BUILD_DIR)/userspace/sched-a.elf
USER_SCHED_B = $(BUILD_DIR)/userspace/sched-b.elf
USER_SCHED_FAULT = $(BUILD_DIR)/userspace/sched-fault.elf
USER_EXEC_HELLO = $(BUILD_DIR)/userspace/exec-hello.elf
USER_EXEC_EXIT = $(BUILD_DIR)/userspace/exec-exit.elf
USER_CWD_TEST = $(BUILD_DIR)/userspace/cwd-test.elf
USER_ARGV_TEST = $(BUILD_DIR)/userspace/argv-test.elf
USER_IDLE_TEST = $(BUILD_DIR)/userspace/idle-test.elf
FATIMG_SRC = tools/make_fat32_img.py
FATIMG = $(BUILD_DIR)/fat32.img
CLONKFS_IMG_SRC = tools/make_clonkfs_img.py
CLONKFS_IMG = $(BUILD_DIR)/clonkfs.img
FATIMG_PROGRAMS = --hello-elf $(USER_EXEC_HELLO) --exit-elf $(USER_EXEC_EXIT) \
                  --sched-a-elf $(USER_SCHED_A) --sched-b-elf $(USER_SCHED_B) \
                  --fault-elf $(USER_SCHED_FAULT) --input-test-elf $(USER_INPUT_TEST) \
                  --cwd-elf $(USER_CWD_TEST) --argv-elf $(USER_ARGV_TEST) \
                  --idle-elf $(USER_IDLE_TEST) \
                  --bad-elf src/userspace/sched-invalid.img
FATIMG_PROGRAM_FILES = $(USER_EXEC_HELLO) $(USER_EXEC_EXIT) \
                       $(USER_SCHED_A) $(USER_SCHED_B) $(USER_SCHED_FAULT) \
                       $(USER_INPUT_TEST) $(USER_CWD_TEST) $(USER_ARGV_TEST) \
                       $(USER_IDLE_TEST) src/userspace/sched-invalid.img

.PHONY: all run clean clonkfs-image run-clonkfs

all: $(ISO)

# Default boot uses ClonkFS root; FAT32 remains available as recovery.

$(OBJ_DIR)/%.o: src/%.c
	mkdir -p $(dir $@)
	$(CC) $(CFLAGS) -MMD -MP -c $< -o $@

$(OBJ_DIR)/%.o: src/%.s
	mkdir -p $(dir $@)
	$(CC) $(CFLAGS) -c $< -o $@

$(RUST_LIB): $(RUST_SOURCES)
	@if [ ! -x "$(RUSTC)" ]; then \
	    echo "error: Rust toolchain not found at $(RUSTC)" >&2; \
	    echo "       run tools/setup-rust-toolchain.sh first" >&2; \
	    exit 1; \
	fi
	mkdir -p $(dir $@)
	$(RUSTC) $(RUSTFLAGS) -o $@ rust/src/lib.rs

.PHONY: rust-toolchain
rust-toolchain:
	tools/setup-rust-toolchain.sh

$(BUILD_DIR)/userspace/init.o: src/userspace/init.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(USER_INIT): $(BUILD_DIR)/userspace/init.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds \
	    $(BUILD_DIR)/userspace/init.o -o $@

$(BUILD_DIR)/userspace/exec-hello.o: src/userspace/exec_hello.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(BUILD_DIR)/userspace/exec-exit.o: src/userspace/exec_exit.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(BUILD_DIR)/userspace/cwd-test.o: src/userspace/cwd_test.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(BUILD_DIR)/userspace/argv-test.o: src/userspace/argv_test.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(BUILD_DIR)/userspace/idle-test.o: src/userspace/idle_test.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(BUILD_DIR)/userspace/input-test.o: src/userspace/input_test.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) -c $< -o $@

$(USER_EXEC_HELLO): $(BUILD_DIR)/userspace/exec-hello.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_EXEC_EXIT): $(BUILD_DIR)/userspace/exec-exit.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_CWD_TEST): $(BUILD_DIR)/userspace/cwd-test.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_ARGV_TEST): $(BUILD_DIR)/userspace/argv-test.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_IDLE_TEST): $(BUILD_DIR)/userspace/idle-test.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_INPUT_TEST): $(BUILD_DIR)/userspace/input-test.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(BUILD_DIR)/userspace/sched-a.o: src/userspace/sched_test.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) \
	    -DSCHED_LABEL=65 -c $< -o $@

$(BUILD_DIR)/userspace/sched-b.o: src/userspace/sched_test.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) \
	    -DSCHED_LABEL=66 -c $< -o $@

$(BUILD_DIR)/userspace/sched-fault.o: src/userspace/sched_fault.c src/abi/syscall.h
	mkdir -p $(dir $@)
	$(CC) $(USER_CFLAGS) $(if $(findstring clang,$(CC)),--target=$(TARGET_TRIPLE)) \
	    -c $< -o $@

$(USER_SCHED_A): $(BUILD_DIR)/userspace/sched-a.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_SCHED_B): $(BUILD_DIR)/userspace/sched-b.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(USER_SCHED_FAULT): $(BUILD_DIR)/userspace/sched-fault.o src/userspace/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie -T src/userspace/linker.lds $< -o $@

$(OBJ_DIR)/init_embed.o: $(USER_INIT)
	@mkdir -p $(dir $@)
	objcopy -I binary -O elf64-x86-64 -B i386:x86-64 $< $@

$(KERNEL): $(OBJS) $(RUST_LIB) linker.lds
	mkdir -p $(dir $@)
	$(LD) $(LDFLAGS) $(OBJS) $(RUST_LIB) -o $@

$(ISO_CONFIG): iso_root/boot/boot.conf
	mkdir -p $(dir $@)
	cp $< $@
	@touch $(ISO_STAGE_DIR)/boot/clonkfs-root.flag
	@touch $(ISO_STAGE_DIR)/boot/fat32-root.flag

$(ISO_KERNEL): $(KERNEL)
	mkdir -p $(dir $@)
	cp $< $@

$(FATIMG): $(FATIMG_SRC) $(FATIMG_PROGRAM_FILES)
	@mkdir -p $(BUILD_DIR)
	$(PYTHON) $(FATIMG_SRC) $(FATIMG_PROGRAMS)

$(CLONKFS_IMG): $(CLONKFS_IMG_SRC)
	@mkdir -p $(BUILD_DIR)
	$(PYTHON) $(CLONKFS_IMG_SRC) --output $@ --sectors 1024

clonkfs-image: $(CLONKFS_IMG)

run: $(ISO)
	qemu-system-x86_64 -cdrom $(ISO) -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

run-clonkfs: $(CLONKFS_IMG)
	qemu-system-x86_64 -drive file=$(CLONKFS_IMG),format=raw,if=virtio -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

$(ISO_CLONKFS_ROOT): $(CLONKFS_IMG)
	@mkdir -p $(dir $@)
	cp $< $@

$(ISO_FATIMG): $(FATIMG)
	@mkdir -p $(dir $@)
	cp $< $@

$(ISO_INIT): $(USER_INIT)
	mkdir -p $(dir $@)
	cp $< $@

$(ISO): $(ISO_KERNEL) $(ISO_CONFIG) $(ISO_FATIMG) $(ISO_CLONKFS_ROOT) $(ISO_INIT)
	mkdir -p $(dir $@)
	cp $(CLONKFS_IMG) $(ISO_BOOT_DIR)/clonkfs.img
	cp $(CLONKFS_IMG) $(ISO_BOOT_DIR)/clonkfs-root.img
	: > $(ISO_BOOT_DIR)/clonkfs-root.flag
	: > $(ISO_BOOT_DIR)/fat32-root.flag
	objcopy -O binary $(KERNEL) $(BUILD_DIR)/clonk.bin
	/tmp/nasm-profile/bin/nasm -f bin src/boot/stage1.asm -o $(BUILD_DIR)/stage1.bin 2>/dev/null || nasm -f bin src/boot/stage1.asm -o $(BUILD_DIR)/stage1.bin
	python3 tools/patch_boot_asm.py $(KERNEL) src/boot/stage2.asm $(BUILD_DIR)/stage2.patched.asm
	/tmp/nasm-profile/bin/nasm -f bin $(BUILD_DIR)/stage2.patched.asm -o $(BUILD_DIR)/stage2.bin 2>/dev/null || nasm -f bin $(BUILD_DIR)/stage2.patched.asm -o $(BUILD_DIR)/stage2.bin
	dd if=/dev/zero bs=512 count=1680 status=none > $(BUILD_DIR)/boot.img
	dd if=$(BUILD_DIR)/stage1.bin of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 count=1 seek=0 status=none
	dd if=$(BUILD_DIR)/stage2.bin of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 seek=1 status=none
	dd if=$(BUILD_DIR)/clonk.bin  of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 seek=17 status=none
	dd if=$(CLONKFS_IMG)          of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 seek=656 status=none
	cp $(BUILD_DIR)/boot.img $(ISO_BOOT_DIR)/boot.img
	xorriso -as mkisofs -b boot/boot.img \
	    -no-emul-boot -boot-load-size 1680  \
	    $(ISO_STAGE_DIR) -o $@


clean:
	rm -rf $(BUILD_DIR)

-include $(DEPS)
