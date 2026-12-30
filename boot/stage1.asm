; Clonk stage1 boot sector (512B) - stage2 is already BIOS-loaded
; Bytes 8..63 are reserved for the El Torito boot info table written by xorriso.
[BITS 16]
[ORG 0x7C00]
start:
    jmp short real_start
    nop
times 0x40-($-$$) db 0
real_start:
    cli
    xor ax,ax
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov sp,0x7C00
    jmp 0x0000:0x7E00
times 510-($-$$) db 0
dw 0xAA55
