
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
RUSTC ?= $(shell if [ -x "$(CURDIR)/.toolchain/bin/rustc" ]; then echo "$(CURDIR)/.toolchain/bin/rustc"; else command -v rustc 2>/dev/null || echo rustc; fi)
RUST_TARGET = x86_64-unknown-none
RUST_LIB = $(BUILD_DIR)/rust/libclonk_rust.a
RUST_SOURCES = $(shell find arch drivers mm task io support fs shell net -name '*.rs' 2>/dev/null) lib.rs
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
         -mno-mmx -mno-sse -mno-sse2 -mno-80387 -msoft-float \
         -ffunction-sections -fdata-sections -I user
USER_CFLAGS = -Wall -Wextra -std=gnu11 -ffreestanding -fno-stack-protector \
              -fno-pie -m64 -march=x86-64 -mno-red-zone -mcmodel=small \
              -mno-mmx -mno-sse -mno-sse2 -mno-80387 -msoft-float -I user

ifneq ($(findstring clang,$(CC)),)
CFLAGS += --target=$(TARGET_TRIPLE)
endif

USER_RUSTFLAGS = --target $(RUST_TARGET) --edition 2021 --crate-type lib \
                -C panic=abort -C opt-level=2 -C code-model=small \
                -C relocation-model=static -C target-feature=-sse,-sse2 -C debuginfo=0

USER_CORE_LIB ?= $(firstword $(wildcard $(CURDIR)/.toolchain/lib/rustlib/$(RUST_TARGET)/lib/libcore-*.rlib))
ifeq ($(strip $(USER_CORE_LIB)),)
RUST_SYSROOT := $(shell $(RUSTC) --print sysroot 2>/dev/null | sed 's|\\\\|/|g')
USER_CORE_LIB := $(firstword $(wildcard $(RUST_SYSROOT)/lib/rustlib/$(RUST_TARGET)/lib/libcore-*.rlib))
endif

LDFLAGS = -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T linker.lds

C_SOURCES = \

ASM_SOURCES = arch/isr.s arch/usermode.s

EMBED_OBJS = $(OBJ_DIR)/init_embed.o
OBJS = $(patsubst c/%.c,$(OBJ_DIR)/%.o,$(C_SOURCES)) \
       $(patsubst %.s,$(OBJ_DIR)/%.o,$(ASM_SOURCES)) \
       $(EMBED_OBJS)
DEPS = $(filter-out $(EMBED_OBJS),$(OBJS:.o=.d))

ISO_CONFIG = $(ISO_BOOT_DIR)/boot.conf
ISO_KERNEL = $(ISO_BOOT_DIR)/clonk.elf
ISO_FATIMG = $(ISO_BOOT_DIR)/fat32.img
ISO_CLONKFS_ROOT = $(ISO_BOOT_DIR)/clonkfs-root.img
ISO_INIT = $(ISO_BOOT_DIR)/init.elf
AHCI_TEST_IMG = $(BUILD_DIR)/ahci-test.img
AHCI_ISO = $(BUILD_DIR)/clonk-ahci.iso
CLONKFS_AHCI_ISO = $(BUILD_DIR)/clonk-clonkfs-ahci.iso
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
                  --bad-elf user/sched-invalid.img
FATIMG_PROGRAM_FILES = $(USER_EXEC_HELLO) $(USER_EXEC_EXIT) \
                       $(USER_SCHED_A) $(USER_SCHED_B) $(USER_SCHED_FAULT) \
                       $(USER_INPUT_TEST) $(USER_CWD_TEST) $(USER_ARGV_TEST) \
                       $(USER_IDLE_TEST) user/sched-invalid.img

.PHONY: all run clean clonkfs-image run-clonkfs run-ahci run-clonkfs-ahci

all: $(ISO)

# Default boot uses ClonkFS root; FAT32 remains available as recovery.

$(OBJ_DIR)/%.o: %.s
	mkdir -p $(dir $@)
	$(CC) $(CFLAGS) -c $< -o $@

$(RUST_LIB): $(RUST_SOURCES)
	@if [ ! -x "$(RUSTC)" ]; then \
	    echo "error: Rust toolchain not found at $(RUSTC)" >&2; \
	    echo "       run tools/setup-rust-toolchain.sh first" >&2; \
	    exit 1; \
	fi
	mkdir -p $(dir $@)
	$(RUSTC) $(RUSTFLAGS) -o $@ lib.rs

.PHONY: rust-toolchain
rust-toolchain:
	tools/setup-rust-toolchain.sh

$(BUILD_DIR)/userspace/init.o: user/init.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) -C opt-level=z --emit obj -o $@ user/init.rs

$(USER_INIT): $(BUILD_DIR)/userspace/init.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds \
	    $(BUILD_DIR)/userspace/init.o $(USER_CORE_LIB) -o $@
	strip $@

$(BUILD_DIR)/userspace/exec-hello.o: user/exec_hello.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/exec_hello.rs

$(BUILD_DIR)/userspace/exec-exit.o: user/exec_exit.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/exec_exit.rs

$(BUILD_DIR)/userspace/cwd-test.o: user/cwd_test.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/cwd_test.rs

$(BUILD_DIR)/userspace/argv-test.o: user/argv_test.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/argv_test.rs

$(BUILD_DIR)/userspace/idle-test.o: user/idle_test.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/idle_test.rs

$(BUILD_DIR)/userspace/input-test.o: user/input_test.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/input_test.rs

$(USER_EXEC_HELLO): $(BUILD_DIR)/userspace/exec-hello.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_EXEC_EXIT): $(BUILD_DIR)/userspace/exec-exit.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_CWD_TEST): $(BUILD_DIR)/userspace/cwd-test.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_ARGV_TEST): $(BUILD_DIR)/userspace/argv-test.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_IDLE_TEST): $(BUILD_DIR)/userspace/idle-test.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_INPUT_TEST): $(BUILD_DIR)/userspace/input-test.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@

$(BUILD_DIR)/userspace/sched-a.o: user/sched_test.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --cfg 'sched_label="65"' --emit obj -o $@ user/sched_test.rs

$(BUILD_DIR)/userspace/sched-b.o: user/sched_test.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --cfg 'sched_label="66"' --emit obj -o $@ user/sched_test.rs

$(BUILD_DIR)/userspace/sched-fault.o: user/sched_fault.rs user/sys.rs
	mkdir -p $(dir $@)
	$(RUSTC) $(USER_RUSTFLAGS) --emit obj -o $@ user/sched_fault.rs

$(USER_SCHED_A): $(BUILD_DIR)/userspace/sched-a.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_SCHED_B): $(BUILD_DIR)/userspace/sched-b.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@
	strip $@

$(USER_SCHED_FAULT): $(BUILD_DIR)/userspace/sched-fault.o user/linker.lds
	mkdir -p $(dir $@)
	$(LD) -m elf_x86_64 -nostdlib -static -no-pie --gc-sections -T user/linker.lds $< $(USER_CORE_LIB) -o $@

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
	$(PYTHON) $(FATIMG_SRC) --sectors 8192 $(FATIMG_PROGRAMS)

$(CLONKFS_IMG): $(CLONKFS_IMG_SRC) $(USER_EXEC_HELLO) $(USER_EXEC_EXIT) $(USER_SCHED_A) $(USER_SCHED_B) $(USER_SCHED_FAULT) user/sched-invalid.img
	@mkdir -p $(BUILD_DIR)
	$(PYTHON) $(CLONKFS_IMG_SRC) --output $@ --sectors 1024 --hello-elf $(USER_EXEC_HELLO) --exit-elf $(USER_EXEC_EXIT) \
	    --sched-a-elf $(USER_SCHED_A) --sched-b-elf $(USER_SCHED_B) \
	    --fault-elf $(USER_SCHED_FAULT) --bad-elf user/sched-invalid.img

clonkfs-image: $(CLONKFS_IMG)

run: $(ISO)
	qemu-system-x86_64 -cdrom $(ISO) -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

run-clonkfs: $(CLONKFS_IMG)
	qemu-system-x86_64 -drive file=$(CLONKFS_IMG),format=raw,if=virtio -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

$(AHCI_TEST_IMG):
	@mkdir -p $(dir $@)
	$(PYTHON) $(FATIMG_SRC) --output $@ --sectors 131072 --ahci-test $(FATIMG_PROGRAMS)

define BUILD_BOOT_ISO
	mkdir -p $(BUILD_DIR)/$(1)_root/boot
	objcopy -O binary $(KERNEL) $(BUILD_DIR)/clonk.bin
	/tmp/nasm-profile/bin/nasm -f bin boot/stage1.asm -o $(BUILD_DIR)/stage1.bin 2>/dev/null || nasm -f bin boot/stage1.asm -o $(BUILD_DIR)/stage1.bin
	python3 tools/patch_boot_asm.py $(KERNEL) boot/stage2.asm $(BUILD_DIR)/stage2_$(1).asm --kernel-bin $(BUILD_DIR)/clonk.bin --clonkfs $(CLONKFS_IMG) --layout $(BUILD_DIR)/boot_layout_$(1).sh --default-mode $(2)
	/tmp/nasm-profile/bin/nasm -f bin $(BUILD_DIR)/stage2_$(1).asm -o $(BUILD_DIR)/stage2_$(1).bin 2>/dev/null || nasm -f bin $(BUILD_DIR)/stage2_$(1).asm -o $(BUILD_DIR)/stage2_$(1).bin
	. $(BUILD_DIR)/boot_layout_$(1).sh; \
	dd if=/dev/zero bs=512 count=$$BOOT_IMG_SECTORS status=none > $(BUILD_DIR)/boot_$(1).img; \
	dd if=$(BUILD_DIR)/stage1.bin of=$(BUILD_DIR)/boot_$(1).img conv=notrunc bs=512 count=1 seek=0 status=none; \
	dd if=$(BUILD_DIR)/stage2_$(1).bin of=$(BUILD_DIR)/boot_$(1).img conv=notrunc bs=512 seek=1 status=none; \
	dd if=$(BUILD_DIR)/clonk.bin of=$(BUILD_DIR)/boot_$(1).img conv=notrunc bs=512 seek=$$KERNEL_LBA status=none; \
	dd if=$(CLONKFS_IMG) of=$(BUILD_DIR)/boot_$(1).img conv=notrunc bs=512 seek=$$CLONKFS_LBA status=none
	cp $(BUILD_DIR)/boot_$(1).img $(BUILD_DIR)/$(1)_root/boot/boot.img
	xorriso -as mkisofs -b boot/boot.img -no-emul-boot -boot-load-size 32 -boot-info-table $(BUILD_DIR)/$(1)_root -o $(3)
endef

$(AHCI_ISO): $(KERNEL) $(CLONKFS_IMG) boot/stage1.asm boot/stage2.asm
	$(call BUILD_BOOT_ISO,ahci,2,$@)

$(CLONKFS_AHCI_ISO): $(KERNEL) $(CLONKFS_IMG) boot/stage1.asm boot/stage2.asm
	$(call BUILD_BOOT_ISO,clonkfs_ahci,3,$@)

run-ahci: $(AHCI_ISO) $(AHCI_TEST_IMG)
	qemu-system-x86_64 -M q35 -boot order=d -cdrom $(AHCI_ISO) \
	    -drive id=ahci0,file=$(AHCI_TEST_IMG),format=raw,if=none \
	    -device ide-hd,drive=ahci0,bus=ide.0 \
	    -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

run-clonkfs-ahci: $(CLONKFS_AHCI_ISO) $(CLONKFS_IMG)
	qemu-system-x86_64 -M q35 -boot order=d -cdrom $(CLONKFS_AHCI_ISO) \
	    -drive id=ahci1,file=$(CLONKFS_IMG),format=raw,if=none \
	    -device ide-hd,drive=ahci1,bus=ide.0 \
	    -display $(QEMU_DISPLAY) -serial $(QEMU_SERIAL) -monitor $(QEMU_MONITOR) -no-reboot

$(ISO_CLONKFS_ROOT): $(CLONKFS_IMG)
	@mkdir -p $(dir $@)
	cp $< $@

$(ISO_FATIMG): $(FATIMG)
	@mkdir -p $(dir $@)
	cp $< $@

$(ISO_INIT): $(USER_INIT)
	mkdir -p $(dir $@)
	cp $< $@

$(ISO): $(ISO_KERNEL) $(ISO_CONFIG) $(ISO_FATIMG) $(ISO_CLONKFS_ROOT) $(ISO_INIT) boot/stage1.asm boot/stage2.asm
	mkdir -p $(dir $@)
	cp $(CLONKFS_IMG) $(ISO_BOOT_DIR)/clonkfs.img
	cp $(CLONKFS_IMG) $(ISO_BOOT_DIR)/clonkfs-root.img
	: > $(ISO_BOOT_DIR)/clonkfs-root.flag
	: > $(ISO_BOOT_DIR)/fat32-root.flag
	objcopy -O binary $(KERNEL) $(BUILD_DIR)/clonk.bin
	/tmp/nasm-profile/bin/nasm -f bin boot/stage1.asm -o $(BUILD_DIR)/stage1.bin 2>/dev/null || nasm -f bin boot/stage1.asm -o $(BUILD_DIR)/stage1.bin
	python3 tools/patch_boot_asm.py $(KERNEL) boot/stage2.asm $(BUILD_DIR)/stage2.patched.asm --kernel-bin $(BUILD_DIR)/clonk.bin --clonkfs $(CLONKFS_IMG) --layout $(BUILD_DIR)/boot_layout.sh
	/tmp/nasm-profile/bin/nasm -f bin $(BUILD_DIR)/stage2.patched.asm -o $(BUILD_DIR)/stage2.bin 2>/dev/null || nasm -f bin $(BUILD_DIR)/stage2.patched.asm -o $(BUILD_DIR)/stage2.bin
	. $(BUILD_DIR)/boot_layout.sh; \
	dd if=/dev/zero bs=512 count=$$BOOT_IMG_SECTORS status=none > $(BUILD_DIR)/boot.img; \
	dd if=$(BUILD_DIR)/stage1.bin of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 count=1 seek=0 status=none; \
	dd if=$(BUILD_DIR)/stage2.bin of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 seek=1 status=none; \
	dd if=$(BUILD_DIR)/clonk.bin  of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 seek=$$KERNEL_LBA status=none; \
	dd if=$(CLONKFS_IMG)          of=$(BUILD_DIR)/boot.img conv=notrunc bs=512 seek=$$CLONKFS_LBA status=none
	cp $(BUILD_DIR)/boot.img $(ISO_BOOT_DIR)/boot.img
	xorriso -as mkisofs -b boot/boot.img \
	    -no-emul-boot -boot-load-size 32 -boot-info-table \
	    $(ISO_STAGE_DIR) -o $@


clean:
	rm -rf $(BUILD_DIR)

-include $(DEPS)
