#!/usr/bin/env python3
import subprocess, re, sys

kernel, src, dst = sys.argv[1], sys.argv[2], sys.argv[3]
h = subprocess.check_output(['readelf', '-h', kernel], text=True)
s = subprocess.check_output(['readelf', '-S', kernel], text=True)
entry = re.search(r'Entry point address:\s+(0x[0-9a-f]+)', h).group(1)
m = re.search(r'\.bss\s+NOBITS\s+([0-9a-f]+)\s+([0-9a-f]+)\s*\n\s*([0-9a-f]+)', s)
addr = int(m.group(1), 16)
size = int(m.group(3), 16)
phys = 0x200000 + (addr - 0xFFFFFFFF80000000)
dwords = (size + 3) // 4
src_text = open(src).read()
src_text = re.sub(r'mov rax,0xFFFFFFFF[0-9A-Fa-f]+', 'mov rax,' + entry, src_text)
src_text = re.sub(r'(; zero BSS\n\s*mov edi,)0x[0-9A-Fa-f]+', lambda m: m.group(1) + hex(phys), src_text)
src_text = re.sub(r'(; zero BSS\n\s*mov edi,0x[0-9A-Fa-f]+\n\s*xor eax,eax\n\s*mov ecx,)0x[0-9A-Fa-f]+', lambda m: m.group(1) + hex(dwords), src_text)
open(dst, 'w').write(src_text)
print(f'patched {dst}: entry={entry} bss_phys={hex(phys)} bss_dwords={hex(dwords)}')
