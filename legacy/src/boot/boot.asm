; Clonk Bootloader 512B - no Limine
[BITS 16]
[ORG 0x7C00]
start:
    cli
    xor ax,ax
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov sp,0x7C00
    in al,0x92
    or al,2
    out 0x92,al
    lgdt [gd]
    mov eax,cr0
    or al,1
    mov cr0,eax
    jmp 0x08:pm32

[BITS 32]
pm32:
    mov ax,0x10
    mov ds,ax
    mov es,ax
    mov ss,ax
    mov fs,ax
    mov gs,ax
    mov esp,0x90000

    ; copy kernel (loaded by BIOS at 0x7E00) to 0x200000
    mov esi,0x7E00
    mov edi,0x200000
    mov ecx,81920
    rep movsd

    ; zero BSS
    mov edi,0x247B20
    xor eax,eax
    mov ecx,0x10270
    rep stosd

    ; clear page tables 0x1000-0x5FFF
    mov edi,0x1000
    xor eax,eax
    mov ecx,4096
    rep stosd

    ; PML4
    mov dword [0x1000], 0x2003      ; PML4[0]   -> PDPT
    mov dword [0x1800], 0x2003      ; PML4[256] -> PDPT (HHDM)
    mov dword [0x1FF8], 0x2003      ; PML4[511] -> PDPT (higher half)

    ; PDPT
    mov dword [0x2000], 0x3003      ; PDPT[0]   -> PD (identity 0-1G)
    mov dword [0x2FF0], 0x4003      ; PDPT[510] -> PD (kernel 0xFFFFFFFF80000000)

    ; PD identity map 0-1GB (2MB pages)
    mov edi,0x3000
    mov eax,0x83
    mov ecx,512
.idmap:
    mov [edi],eax
    add eax,0x200000
    add edi,8
    loop .idmap

    ; PD higher-half map phys 0x200000 -> virt 0xFFFFFFFF80000000
    mov edi,0x4000
    mov eax,0x200083
    mov ecx,512
.hmap:
    mov [edi],eax
    add eax,0x200000
    add edi,8
    loop .hmap

    ; enable PAE
    mov eax,cr4
    or eax,(1<<5)
    mov cr4,eax

    ; load CR3
    mov eax,0x1000
    mov cr3,eax

    ; enable long mode (EFER.LME)
    mov ecx,0xC0000080
    rdmsr
    or eax,(1<<8)
    wrmsr

    ; enable paging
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

times 0x1A0-($-$$) db 0
gdt:
    dq 0
    dq 0x00CF9A000000FFFF  ; 0x08 32-bit code
    dq 0x00CF92000000FFFF  ; 0x10 32-bit data
    dq 0x00AF9A000000FFFF  ; 0x18 64-bit code
    dq 0x00CF92000000FFFF  ; 0x20 64-bit data
gd:
    dw gd-gdt-1
    dd gdt

times 510-($-$$) db 0
dw 0xAA55
