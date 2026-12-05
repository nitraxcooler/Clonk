; Clonk stage1 boot sector (512B) - stage2 is already BIOS-loaded
[BITS 16]
[ORG 0x7C00]
start:
    cli
    xor ax,ax
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov sp,0x7C00
    jmp 0x0000:0x7E00
times 510-($-$$) db 0
dw 0xAA55
