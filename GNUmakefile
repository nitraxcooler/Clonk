
TARGET_TRIPLE = x86_64-elf

ifeq ($(OS),Windows_NT)
CC = C:/msys64/clang64/bin/clang
LD = C:/msys64/clang64/bin/ld.lld
else
CC = cc
LD = ld
endif
PYTHON ?= python3

BUILD_DIR = build
OBJ_DIR = $(BUILD_DIR)/obj
ISO_STAGE_DIR = $(BUILD_DIR)/iso_root
ISO_BOOT_DIR = $(ISO_STAGE_DIR)/boot
KERNEL = $(BUILD_DIR)/clonk.elf
ISO = $(BUILD_DIR)/clonk.iso
LIMINE_DIR = third_party/limine
ifeq ($(OS),Windows_NT)
LIMINE_TOOL = $(LIMINE_DIR)/limine.exe
else
LIMINE_TOOL = $(LIMINE_DIR)/limine
endif

ifneq ($(DISPLAY)$(WAYLAND_DISPLAY),)
QEMU_DISPLAY ?= gtk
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
    src/kernel/panic.c \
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
    src/lib/string.c \
    src/lib/mem.c \
    src/shell/shell.c

ASM_SOURCES = src/arch/x86_64/isr.s src/arch/x86_64/usermode.s

OBJS = $(patsubst src/%.c,$(OBJ_DIR)/%.o,$(C_SOURCES)) \
       $(patsubst src/%.s,$(OBJ_DIR)/%.o,$(ASM_SOURCES))
DEPS = $(OBJS:.o=.d)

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
AHCI_TEST_IMAGE = $(BUILD_DIR)/ahci-test.img
AHCI_TEST_SECTORS = 131072
AHCI_ISO = $(BUILD_DIR)/clonk-ahci.iso
AHCI_ISO_STAGE_DIR = $(BUILD_DIR)/ahci_iso_root
AHCI_ISO_CONFIG = $(AHCI_ISO_STAGE_DIR)/boot/limine.conf
CLONKFS_AHCI_ISO = $(BUILD_DIR)/clonkfs-ahci.iso
CLONKFS_AHCI_STAGE_DIR = $(BUILD_DIR)/clonkfs_ahci_iso_root
CLONKFS_AHCI_CONFIG = $(CLONKFS_AHCI_STAGE_DIR)/boot/limine.conf
CLONKFS_AHCI_FLAG = iso_root/boot/clonkfs-ahci-root.flag
ISO_LIMINE_FILES = \
    $(ISO_BOOT_DIR)/limine-bios-cd.bin \
    $(ISO_BOOT_DIR)/limine-bios.sys \
    $(ISO_BOOT_DIR)/limine-uefi-cd.bin

.PHONY: all run run-ahci clean clonkfs-image run-clonkfs run-clonkfs-ahci

all: $(ISO)

# Default boot uses ClonkFS root; FAT32 remains available as recovery.

$(OBJ_DIR)/%.o: src/%.c
	mkdir -p $(dir $@)
	$(CC) $(CFLAGS) -MMD -MP -c $< -o $@

$(OBJ_DIR)/%.o: src/%.s
	mkdir -p $(dir $@)
	$(CC) $(CFLAGS) -c $< -o $@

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

$(KERNEL): $(OBJS) linker.lds
	mkdir -p $(dir $@)
	$(LD) $(LDFLAGS) $(OBJS) -o $@

$(ISO_CONFIG): iso_root/boot/boot.conf
	mkdir -p $(dir $@)
	cp $< $@
	cp $< $(ISO_BOOT_DIR)/limine.conf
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
	$(PYTHON) $(CLONKFS_IMG_SRC) --output $@

clonkfs-image: $(CLONKFS_IMG)

run-clonkfs: $(CLONKFS_IMG)
	qemu-system-x86_64 -drive file=$(CLONKFS_IMG),format=raw,if=virtio -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

$(ISO_CLONKFS_ROOT): $(CLONKFS_IMG)
	@mkdir -p $(dir $@)
	cp $< $@

$(AHCI_TEST_IMAGE): $(FATIMG_SRC) $(FATIMG_PROGRAM_FILES)
	@mkdir -p $(BUILD_DIR)
	@if [ ! -f "$@" ]; then \
	    $(PYTHON) $(FATIMG_SRC) --output "$@" --sectors $(AHCI_TEST_SECTORS) \
	        --ahci-test $(FATIMG_PROGRAMS); \
	else \
	    echo "Preserving existing AHCI test disk: $@"; \
	fi

$(ISO_FATIMG): $(FATIMG)
	@mkdir -p $(dir $@)
	cp $< $@

$(ISO_INIT): $(USER_INIT)
	mkdir -p $(dir $@)
	cp $< $@

$(ISO_BOOT_DIR)/limine-bios-cd.bin: $(LIMINE_DIR)/limine-bios-cd.bin
	mkdir -p $(dir $@)
	cp $< $@

$(ISO_BOOT_DIR)/limine-bios.sys: $(LIMINE_DIR)/limine-bios.sys
	mkdir -p $(dir $@)
	cp $< $@

$(ISO_BOOT_DIR)/limine-uefi-cd.bin: $(LIMINE_DIR)/limine-uefi-cd.bin
	mkdir -p $(dir $@)
	cp $< $@

$(LIMINE_TOOL):
	$(MAKE) -C $(LIMINE_DIR)

$(ISO): $(ISO_KERNEL) $(ISO_CONFIG) $(ISO_FATIMG) $(ISO_CLONKFS_ROOT) $(ISO_INIT) \
        $(ISO_LIMINE_FILES) $(LIMINE_TOOL)
	mkdir -p $(dir $@)
	cp $(CLONKFS_IMG) $(ISO_BOOT_DIR)/clonkfs.img
	cp $(CLONKFS_IMG) $(ISO_BOOT_DIR)/clonkfs-root.img
	: > $(ISO_BOOT_DIR)/clonkfs-root.flag
	: > $(ISO_BOOT_DIR)/fat32-root.flag
	xorriso -as mkisofs -b boot/limine-bios-cd.bin \
	    -no-emul-boot -boot-load-size 4 -boot-info-table \
	    --efi-boot boot/limine-uefi-cd.bin \
	    -efi-boot-part --efi-boot-image --protective-msdos-label \
	    $(ISO_STAGE_DIR) -o $@
	$(LIMINE_TOOL) bios-install $@

$(AHCI_ISO_CONFIG): $(ISO) iso_root/boot/limine-ahci.conf iso_root/boot/ahci-root.flag
	mkdir -p $(AHCI_ISO_STAGE_DIR)/boot
	cp -r $(ISO_STAGE_DIR)/. $(AHCI_ISO_STAGE_DIR)/
	cp iso_root/boot/limine-ahci.conf $@
	cp iso_root/boot/ahci-root.flag $(AHCI_ISO_STAGE_DIR)/boot/ahci-root.flag

$(AHCI_ISO): $(AHCI_ISO_CONFIG) $(LIMINE_TOOL)
	mkdir -p $(dir $@)
	xorriso -as mkisofs -b boot/limine-bios-cd.bin \
	    -no-emul-boot -boot-load-size 4 -boot-info-table \
	    --efi-boot boot/limine-uefi-cd.bin \
	    -efi-boot-part --efi-boot-image --protective-msdos-label \
	    $(AHCI_ISO_STAGE_DIR) -o $@
	$(LIMINE_TOOL) bios-install $@

run: $(ISO)
	qemu-system-x86_64 -cdrom $(ISO) -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

run-ahci: $(AHCI_ISO) $(AHCI_TEST_IMAGE)
	qemu-system-x86_64 -machine pc -cdrom $(AHCI_ISO) -boot order=d -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot \
	    -drive file=$(AHCI_TEST_IMAGE),format=raw,if=none,id=ahci-test-disk,cache=writeback \
	    -device ich9-ahci,id=ahci-test-controller \
	    -device ide-hd,drive=ahci-test-disk,bus=ahci-test-controller.0

$(CLONKFS_AHCI_CONFIG): $(ISO) iso_root/boot/limine-clonkfs-ahci.conf $(CLONKFS_AHCI_FLAG)
	mkdir -p $(CLONKFS_AHCI_STAGE_DIR)/boot
	cp -r $(ISO_STAGE_DIR)/. $(CLONKFS_AHCI_STAGE_DIR)/
	cp iso_root/boot/limine-clonkfs-ahci.conf $@
	cp $(CLONKFS_AHCI_FLAG) $(CLONKFS_AHCI_STAGE_DIR)/boot/clonkfs-ahci-root.flag

$(CLONKFS_AHCI_ISO): $(CLONKFS_AHCI_CONFIG) $(LIMINE_TOOL)
	mkdir -p $(dir $@)
	xorriso -as mkisofs -b boot/limine-bios-cd.bin \
	    -no-emul-boot -boot-load-size 4 -boot-info-table \
	    --efi-boot boot/limine-uefi-cd.bin \
	    -efi-boot-part --efi-boot-image --protective-msdos-label \
	    $(CLONKFS_AHCI_STAGE_DIR) -o $@
	$(LIMINE_TOOL) bios-install $@

run-clonkfs-ahci: $(CLONKFS_AHCI_ISO) $(CLONKFS_IMG)
	qemu-system-x86_64 -machine pc -cdrom $(CLONKFS_AHCI_ISO) -boot order=d -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot \
	    -drive file=$(CLONKFS_IMG),format=raw,if=none,id=clonkfs-disk,cache=writeback \
	    -device ich9-ahci,id=clonkfs-ahci-controller \
	    -device ide-hd,drive=clonkfs-disk,bus=clonkfs-ahci-controller.0

clean:
	rm -rf $(BUILD_DIR)

-include $(DEPS)
