// Consume the entire operand before resuming the scan. The signed 25-bit
// window and instruction lengths match x86_call in image/blocks.rs.
#ifdef PACKLD_STUB_SINGLE
.Lbcj:
#else
.intel_syntax noprefix
.text
.globl pk_unbcj
#ifdef __ELF__
.hidden pk_unbcj
#endif
pk_unbcj:
#ifdef PACKLD_PLZ_LAZY
    xor edx, edx
.globl pk_unbcj_at
.hidden pk_unbcj_at
pk_unbcj_at:
    mov r8d, edx
#endif
    mov ecx, esi
#endif
    xor edx, edx
.Lscan:
    lea eax, [rdx+5]
    cmp eax, ecx
    ja .Ldone
    mov al, [rdi+rdx]
    inc edx
    cmp al, 0xe8
    je .Loperand
    cmp al, 0xff
    jne .Lrex
    mov al, [rdi+rdx]
    cmp al, 0x15
    je .Lindirect
    cmp al, 0x25
    jne .Lscan
.Lindirect:
    inc edx
    jmp .Loperand
.Lrex:
    and al, 0xf0
    cmp al, 0x40
    jne .Lscan
    mov al, [rdi+rdx+1]
    and al, 0xc7
    cmp al, 5
    jne .Lscan
    mov al, [rdi+rdx]
    cmp al, 0x8d
    je .Lrip
    and al, 0xfd
    cmp al, 0x89
    je .Lrip
    cmp al, 0x39
    jne .Lscan
.Lrip:
    lea eax, [rdx+6]
    cmp eax, ecx
    ja .Lscan
    add edx, 2
.Loperand:
    add edx, 4
    cmp edx, ecx
    ja .Ldone
    mov eax, [rdi+rdx-4]
    add eax, 0x1000000
    cmp eax, 0x2000000
    jae .Lscan
    sub eax, edx
#ifdef PACKLD_PLZ_LAZY
    sub eax, r8d
#endif
    shl eax, 7
    btc eax, 31
    sar eax, 7
    mov [rdi+rdx-4], eax
    jmp .Lscan
.Ldone:
    ret
