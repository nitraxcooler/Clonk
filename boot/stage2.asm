; Clonk stage2 loader (loaded at 0x7E00 by stage1)
; The first 32 sectors of boot.img contain stage1 + stage2.
; The kernel and ClonkFS image are read from the ISO through BIOS INT 13h
; in low-memory bounce-buffer chunks, then copied above 1 MiB in protected
; mode.  This avoids both the legacy VGA memory hole and low-memory limits.
[BITS 16]
[ORG 0x7E00]

%define KERNEL_LBA      32
%define KERNEL_SECTORS  720
%define KERNEL_DST      0x200000
%define CLONKFS_LBA     737
%define CLONKFS_SECTORS 1024
%define CLONKFS_DST     0x300000
%define DEFAULT_MODE    0
%define BOOTINFO_PHYS   0x6000
%define BOOTINFO_MAGIC  0x434C4E4B

%define DAP_PHYS        0x7400
%define DPARAMS_PHYS    0x7420
%define BOUNCE_SEG      0x1000
%define BOUNCE_PHYS     0x10000
%define MAX_CHUNK       0x8000
%define CD_SECTOR_SIZE  0x7440
%define CD_BASE_LBA     0x7444
%define CD_CUR_LBA      0x7448
%define BYTES_LEFT      0x744C
%define CHUNK_BYTES     0x7450
%define CUR_DEST        0x7454
%define COPY_RET        0x7458
%define COPY_DWORDS     0x745C
%define COPY_SP         0x7460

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
    mov al, DEFAULT_MODE
    mov [boot_mode], al
    cmp al, 0
    jne .selected

    mov si,msg_title
    call print
    mov si,msg_1
    call print
    mov si,msg_2
    call print
    mov si,msg_3
    call print
    mov si,msg_4
    call print
    mov si,msg_prompt
    call print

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
    cmp al,'3'
    je .ahci_fat32
    cmp al,'4'
    je .ahci_clonkfs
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
.ahci_fat32:
    mov byte [boot_mode], 2
    mov si,msg_ahci
    call print
    jmp .load
.ahci_clonkfs:
    mov byte [boot_mode], 3
    mov si,msg_ahci_fs
    call print
    jmp .load
.normal:
    mov byte [boot_mode], 0
    mov si,msg_norm
    call print
    jmp .load
.selected:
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

    sti
    call get_cd_sector_size

    ; Read the El Torito boot image LBA from the boot info table at 0x7C08.
    mov eax, [0x7C0C]
    mov [CD_BASE_LBA], eax

    ; Load the kernel image to KERNEL_DST.
    mov eax, [CD_BASE_LBA]
    mov [CD_CUR_LBA], eax
    mov eax, KERNEL_LBA*512
    call advance_lba
    mov ecx, KERNEL_SECTORS*512
    mov edi, KERNEL_DST
    call load_from_cd

    ; Load the ClonkFS image to CLONKFS_DST.
    mov eax, [CD_BASE_LBA]
    mov [CD_CUR_LBA], eax
    mov eax, CLONKFS_LBA*512
    call advance_lba
    mov ecx, CLONKFS_SECTORS*512
    mov edi, CLONKFS_DST
    call load_from_cd

    cli
    lgdt [gd]
    mov eax,cr0
    or al,1
    mov cr0,eax
    jmp 0x08:pm32_copy

; ---- CD loader helpers -------------------------------------------------

; Query INT 13h drive parameters to get the CD sector size.
get_cd_sector_size:
    mov word [DPARAMS_PHYS], 0x1A
    mov ah, 0x48
    mov dl, [boot_drive]
    mov si, DPARAMS_PHYS
    int 0x13
    jc .default
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov eax, [DPARAMS_PHYS+16]
    cmp eax, 512
    je .store
    cmp eax, 2048
    je .store
.default:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov eax, 2048
.store:
    mov [CD_SECTOR_SIZE], eax
    ret

; Advance CD_CUR_LBA by EAX bytes from the start of the boot image.
advance_lba:
    xor edx, edx
    mov ecx, [CD_SECTOR_SIZE]
    div ecx
    add [CD_CUR_LBA], eax
    ret

; Load ECX bytes from the CD to physical destination EDI.
load_from_cd:
    mov [BYTES_LEFT], ecx
    mov [CUR_DEST], edi
.loop:
    mov eax, [BYTES_LEFT]
    test eax, eax
    jz .done
    cmp eax, MAX_CHUNK
    jbe .cap
    mov eax, MAX_CHUNK
.cap:
    mov [CHUNK_BYTES], eax
    mov ebx, [CD_SECTOR_SIZE]
    add eax, ebx
    dec eax
    xor edx, edx
    div ebx
    mov [DAP_PHYS+2], ax
    mov byte [DAP_PHYS], 0x10
    mov byte [DAP_PHYS+1], 0
    mov word [DAP_PHYS+4], 0
    mov word [DAP_PHYS+6], BOUNCE_SEG
    mov eax, [CD_CUR_LBA]
    mov [DAP_PHYS+8], eax
    mov dword [DAP_PHYS+12], 0
    mov ah, 0x42
    mov dl, [boot_drive]
    mov si, DAP_PHYS
    int 0x13
    jc disk_error
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov esi, BOUNCE_PHYS
    mov edi, [CUR_DEST]
    mov ecx, [CHUNK_BYTES]
    call copy_via_pm32
    movzx eax, word [DAP_PHYS+2]
    add [CD_CUR_LBA], eax
    mov eax, [CHUNK_BYTES]
    add [CUR_DEST], eax
    sub [BYTES_LEFT], eax
    jmp .loop
.done:
    ret

; Copy ECX bytes from ESI (low buffer) to EDI (physical) using 32-bit
; protected mode, then return to real mode for the next BIOS call.
copy_via_pm32:
    cli
    pop ax
    mov [COPY_RET], ax
    mov [COPY_SP], sp
    mov eax, ecx
    add eax, 3
    shr eax, 2
    mov [COPY_DWORDS], eax
    lgdt [gd]
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    jmp 0x08:pm_copy

[BITS 32]
pm_copy:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov esp, 0x7C00
    mov ecx, [COPY_DWORDS]
    rep movsd
    jmp 0x18:pm16_return

[BITS 16]
pm16_return:
    mov ax, 0x20
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, cr0
    and eax, 0xFFFFFFFE
    mov cr0, eax
    jmp 0x0000:rm_resume

rm_resume:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, [COPY_SP]
    sti
    mov ax, [COPY_RET]
    push ax
    ret

disk_error:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov si, msg_disk_error
    call print
.halt:
    cli
    hlt
    jmp .halt

[BITS 32]
pm32_copy:
    mov ax,0x10
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov fs,ax
    mov gs,ax
    mov esp,0x90000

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
    jmp 0x28:lm64

[BITS 64]
lm64:
    mov ax,0x30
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
msg_3:      db "3) Clonk AHCI FAT32",13,10,0
msg_4:      db "4) Clonk AHCI ClonkFS",13,10,0
msg_prompt: db "Select: ",0
msg_norm:   db "Clonk",13,10,0
msg_rec:    db "Recovery",13,10,0
msg_ahci:   db "AHCI FAT32",13,10,0
msg_ahci_fs: db "AHCI ClonkFS",13,10,0
msg_load:   db "Loading kernel...",13,10,0
msg_disk_error: db "Disk read error.",13,10,0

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
    dq 0x00CF9A000000FFFF  ; 0x08 32-bit code
    dq 0x00CF92000000FFFF  ; 0x10 32-bit data
    dq 0x00009A000000FFFF  ; 0x18 16-bit code
    dq 0x000092000000FFFF  ; 0x20 16-bit data
    dq 0x00AF9A000000FFFF  ; 0x28 64-bit code
    dq 0x00CF92000000FFFF  ; 0x30 64-bit data
gd:
    dw gd-gdt-1
    dd gdt
