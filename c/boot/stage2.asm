; Clonk stage2 loader (loaded at 0x7E00 by stage1)
[BITS 16]
[ORG 0x7E00]

%define STAGE2_SECTORS  16
%define KERNEL_LBA      17
%define KERNEL_SECTORS  720
%define KERNEL_DST      0x200000
%define CLONKFS_LBA     737
%define CLONKFS_SECTORS 1024
%define CLONKFS_DST     0x300000
%define BOOTINFO_PHYS   0x6000
%define BOOTINFO_MAGIC  0x434C4E4B

start2:
    cli
    xor ax,ax
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov sp,0x7C00
    mov [boot_drive], dl
    sti

    mov ax,0x0003
    int 0x10
    mov si,msg_title
    call print
    mov si,msg_1
    call print
    mov si,msg_2
    call print
    mov si,msg_prompt
    call print

    mov byte [boot_mode], 0
    mov eax,[0x046C]
    add eax, 91
    mov [boot_deadline], eax
.wait_key:
    mov ah,0x01
    int 0x16
    jnz .got_key
    mov eax,[0x046C]
    cmp eax,[boot_deadline]
    jb .wait_key
    jmp .normal
.got_key:
    mov ah,0x00
    int 0x16
    cmp al,'2'
    je .recovery
    cmp al,'1'
    je .normal
    cmp al,13
    je .normal
    jmp .wait_key
.recovery:
    mov byte [boot_mode], 1
    mov si,msg_rec
    call print
    jmp .load
.normal:
    mov byte [boot_mode], 0
    mov si,msg_norm
    call print

.load:
    mov si,msg_load
    call print

    ; Try to set a VBE linear framebuffer mode for the GUI.
    ; If this fails, kernel falls back to VGA text-memory framebuffer.
    mov byte [fb_ok], 0
    mov ax, 0x4F01
    mov cx, 0x4112          ; 640x480x32, linear FB requested
    mov di, 0x7200
    int 0x10
    cmp ax, 0x004F
    jne .no_vbe
    test word [0x7200], 0x0080  ; linear framebuffer supported
    jz .no_vbe
    cmp byte [0x7200+25], 24    ; need >=24bpp
    jb .no_vbe
    mov ax, 0x4F02
    mov bx, 0x4112
    int 0x10
    cmp ax, 0x004F
    jne .no_vbe
    mov byte [fb_ok], 1
.no_vbe:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00

    in al,0x92
    or al,2
    out 0x92,al

    lgdt [gd]
    mov eax,cr0
    or al,1
    mov cr0,eax
    jmp 0x08:pm32_copy

[BITS 32]
pm32_copy:
    mov ax,0x10
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov fs,ax
    mov gs,ax
    mov esp,0x90000

    ; copy kernel from BIOS-loaded image to 0x200000
    mov esi, 0x7C00 + KERNEL_LBA*512
    mov edi, KERNEL_DST
    mov ecx, KERNEL_SECTORS*512/4
    rep movsd

    ; copy clonkfs from BIOS-loaded image to 0x300000
    mov esi, 0x7C00 + CLONKFS_LBA*512
    mov edi, CLONKFS_DST
    mov ecx, CLONKFS_SECTORS*512/4
    rep movsd

    ; write boot info
    mov dword [BOOTINFO_PHYS], BOOTINFO_MAGIC
    movzx eax, byte [boot_mode]
    mov [BOOTINFO_PHYS+4], eax
    mov dword [BOOTINFO_PHYS+8], CLONKFS_DST
    mov dword [BOOTINFO_PHYS+12], 0
    mov dword [BOOTINFO_PHYS+16], CLONKFS_SECTORS*512
    mov dword [BOOTINFO_PHYS+20], 0
    ; framebuffer info
    mov dword [BOOTINFO_PHYS+24], 0
    mov dword [BOOTINFO_PHYS+28], 0
    mov dword [BOOTINFO_PHYS+32], 0
    mov dword [BOOTINFO_PHYS+36], 0
    mov dword [BOOTINFO_PHYS+40], 0
    mov dword [BOOTINFO_PHYS+44], 0
    cmp byte [fb_ok], 1
    jne .nofb
    mov eax, [0x7200+40]
    mov [BOOTINFO_PHYS+24], eax
    movzx eax, word [0x7200+18]
    mov [BOOTINFO_PHYS+32], eax
    movzx eax, word [0x7200+20]
    mov [BOOTINFO_PHYS+36], eax
    movzx eax, word [0x7200+16]
    mov [BOOTINFO_PHYS+40], eax
    movzx eax, byte [0x7200+25]
    mov [BOOTINFO_PHYS+44], eax
.nofb:

    jmp pm32


pm32:
    mov ax,0x10
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov fs,ax
    mov gs,ax
    mov esp,0x90000

    ; zero BSS
    mov edi,0x247B20
    xor eax,eax
    mov ecx,0x10270
    rep stosd

    ; clear page tables
    mov edi,0x1000
    xor eax,eax
    mov ecx,4096
    rep stosd

    mov dword [0x1000], 0x2003
    mov dword [0x1800], 0x2003
    mov dword [0x1FF8], 0x2003
    mov dword [0x2000], 0x3003
    mov dword [0x2FF0], 0x4003

    mov edi,0x3000
    mov eax,0x83
    mov ecx,512
.idmap:
    mov [edi],eax
    add eax,0x200000
    add edi,8
    loop .idmap

    mov edi,0x4000
    mov eax,0x200083
    mov ecx,512
.hmap:
    mov [edi],eax
    add eax,0x200000
    add edi,8
    loop .hmap

    mov eax,cr4
    or eax,(1<<5)
    mov cr4,eax
    mov eax,0x1000
    mov cr3,eax
    mov ecx,0xC0000080
    rdmsr
    or eax,(1<<8)
    wrmsr
    mov eax,cr0
    or eax,(1<<31)
    mov cr0,eax
    jmp 0x18:lm64

[BITS 64]
lm64:
    mov ax,0x20
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov fs,ax
    mov gs,ax
    mov rsp,0xFFFFFFFF800A0000
    mov rax,0xFFFFFFFF80001DB2
    jmp rax

[BITS 16]
boot_drive: db 0
boot_mode:  db 0
fb_ok:      db 0
boot_deadline: dd 0

msg_title:  db 13,10,"=== CLONK BOOT ===",13,10,0
msg_1:      db "1) Clonk",13,10,0
msg_2:      db "2) Clonk Recovery",13,10,0
msg_prompt: db "Select: ",0
msg_norm:   db "Clonk",13,10,0
msg_rec:    db "Recovery",13,10,0
msg_load:   db "Loading kernel...",13,10,0

print:
    lodsb
    test al,al
    jz .done
    push ax
    mov ah,0x0E
    mov bx,0x0007
    int 0x10
    pop ax
    mov dx,0x3F8
    out dx,al
    jmp print
.done:
    ret

align 4
gdt:
    dq 0
    dq 0x00CF9A000000FFFF
    dq 0x00CF92000000FFFF
    dq 0x00AF9A000000FFFF
    dq 0x00CF92000000FFFF
gd:
    dw gd-gdt-1
    dd gdt
