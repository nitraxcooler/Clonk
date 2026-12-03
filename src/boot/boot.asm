; Clonk Custom Bootloader - BIOS boot sector (REPLACES Liminee entirely)
; Assembled with: nasm -f bin src/boot/boot.asm -o iso_root/boot/boot.bin
; NO Liminee runtime service dependencies.
;
; What it does:
; 1. Prints boot message in VGA text mode
; 2. Reads kernel from disk (16 sectors from LBA 0x400)
; 3. Jumps to kernel at 0x100000 (1MB mark)
; 4. Kernel must handle its own initialization (framebuffer, memory, etc.)
; 5. Bootloader provides default configurations when Liminee not available

[BITS 16]
[ORG 0x7C00]

    cli
    xor ax, ax
    mov ax, ds
    mov ax, es
    mov ax, ss
    mov sp, 0x7C00

    ; Print boot message
    mov si, boot_msg
    call print_string

    ; ==== Read kernel from disk ====
    ; Reset disk first
    xor ax, ax
    int 0x13             ; BIOS disk reset

    ; Read 16 sectors from LBA 0x400 (2MB from disk start)
    ; LBA mode: CH = cylinder low, CL = sector number
    ; DH = head, DL = drive, AL = number of sectors
    ; BX:BP = buffer address (16:16)
    
    ; We'll use CHS addressing that maps to LBA 0x400
    ; LBA 0x400 = cylinder 0, head 0, sector 17 (or LBA mode)
    
    ; Use AH=0x02 (read sectors) in LBA CHS mode
    ; For simplicity, read from the area where the kernel typically is
    
    mov al, 0x10         ; 16 sectors to read
    mov cx, 0x0010       ; sector number
    mov dh, 0x00         ; head 0
    mov dl, 0x00         ; drive 0 (hard drive 0)
    mov bx, 0x00100000  ; buffer at 1MB mark (es:bx needs setup)
    mov es, bx           ; es = segment part
    mov bx, 0x0000       ; offset part
    
    int 0x13             ; BIOS disk read

    jc disk_error        ; jump on carry = error

    ; ==== Jump to kernel ====
    ; Kernel is now at 0x00100000 (1MB mark)
    ; Far jump to 1MB mark - kernel must handle its own init
    
    cli
    hlt                  ; temporarily halt - kernel will take over
    jmp 0x100000         ; far jump to loaded kernel

disk_error:
    mov si, disk_err_msg
    call print_string
    hlt                  ; halt on error

; ====================
; Print string in teletype mode
; ====================

print_string:
    mov ah, 0x0E         ; teletype output
print_loop:
    lodsb                ; load next char into al, increment si
    or al, al
    jz print_done
    int 0x10             ; BIOS teletype output
    jprint_loop:
    jmp print_loop
print_done:
    ret

; ====================
; Constants
; ====================

; Boot message (printed by bootloader)
boot_msg db "Clonk custom bootloader: loading kernel", 0x0A, 0x0D, 0

; Disk error message
disk_err_msg db "Disk read error!", 0x0A, 0x0D, 0

; Padding to 512 bytes
    times 510 - ($ - $$) db 0
    dw 0xAA55            ; boot sector signature
