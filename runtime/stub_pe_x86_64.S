// Single-worker PLZ image. The header uses image-relative offsets,
// PkRestoreSection and PkMeta. The entry and TLS callback use Win64.
.intel_syntax noprefix
.section .text.entry,"ax",@progbits
.hidden packld_pe_entry, packld_pe_tls, packld_stub_cfg
.globl packld_pe_entry
packld_pe_entry:
    push rcx
    push rdx
    push r8
    push r9
    sub rsp, 40
    call packld_pe_tls
    add rsp, 40
    pop r9
    pop r8
    pop rdx
    pop rcx
    jmp rax
.globl packld_pe_tls
packld_pe_tls:
    lea rax, [rip+packld_stub_cfg]
    mov r10d, [rax]
    mov r11, rax
    sub r11, r10
    mov r10d, [rax+8]
    add r10, r11
    cmp dword ptr [r10], 2
    jne .Lclaim
.Lentry:
    mov eax, [rax+4]
    add rax, r11
    ret
.Lclaim:
    push rbx
    push rbp
    push rdi
    push rsi
    push r12
    push r13
    push r14
    push r15
    sub rsp, 56
    mov rbp, rax
    mov r12, r11
    mov rbx, r10
    xor eax, eax
    push 1
    pop rdx
    lock cmpxchg [rbx], edx
    jne .Lwait
    mov r13d, [rbp+12]
    add r13, r12
    mov r14d, [rbp+16]
    add r14, r13
    mov r15d, [rbp+20]
.Lsection:
    mov edi, [r14]
    add edi, [r14+4]
    add rdi, r12
    cmp byte ptr [r14+24], 2
    jne .Lblocks
    mov rcx, rdi
    mov edx, [r14+12]
    sub edx, [r14+4]
    push 4
    pop r8
    call .Lprotect
.Lblocks:
    mov esi, [r14+16]
    add rsi, r13
    mov eax, [r14+20]
    add rax, rsi
    mov [rsp+32], rax
    mov eax, [r14+8]
    mov [rsp+40], eax
.Lblock:
    mov rcx, [rsp+32]
    sub rcx, rsi
    cmp rcx, 8
    jb .Ltrap
    mov eax, [rsi]
    and eax, 0x7fffffff
    jz .Ltrap
    mov edx, [rsi+4]
    cmp edx, 0x100000
    ja .Ltrap
    sub [rsp+40], edx
    jb .Ltrap
    lea r8, [rax+15]
    and r8, -8
    cmp r8, rcx
    ja .Ltrap
    add r8, rsi
    mov [rsp+48], r8
    cmp edx, eax
    jb .Ltrap
    ja .Lpacked
    cmp eax, [rsi]
    jne .Ltrap
    lea rsi, [rsi+8]
    mov ecx, eax
    rep movsb
    jmp .Lmore
.Ltrap:
    ud2
.Lpacked:
    // Preserve both block cursors across the SysV decoder call.
    push rdi
    push rsi
    mov ecx, eax
    lea rdx, [rsi+8]
    mov esi, [rsi+4]
    call pk_plz_compact
    pop rsi
    pop rdi
    test eax, eax
    jz .Ltrap
    mov ecx, [rsi+4]
    test byte ptr [rsi+3], 128
    jz .Ladvance
    call .Lbcj
.Ladvance:
    add rdi, rcx
.Lmore:
    mov rsi, [rsp+48]
    cmp rsi, [rsp+32]
    jb .Lblock
    cmp dword ptr [rsp+40], 0
    jne .Ltrap
    cmp dword ptr [r14+28], 1
    jne .Lnext
    mov ecx, [r14+8]
    sub rdi, rcx
    xor eax, eax
    xor edx, edx
.Lpdata:
    add eax, [rdi]
    mov [rdi], eax
    add [rdi+4], eax
    add edx, [rdi+8]
    mov [rdi+8], edx
    add rdi, 12
    sub ecx, 12
    jne .Lpdata
.Lnext:
    add r14, 32
    dec r15d
    jne .Lsection
    mov r15, r12
    sub r15, [rbp+28]
    jz .Lseal
    mov rsi, r14
    mov edi, [rbp+24]
    test edi, edi
    jz .Lseal
    xor r8d, r8d
.Lfixup:
    xor ecx, ecx
.Luleb:
    lodsb
    movzx eax, al
    btr eax, 7
    setc dl
    shl eax, cl
    add r8d, eax
    add cl, 7
    test dl, dl
    jnz .Luleb
    add [r12+r8], r15
    dec edi
    jnz .Lfixup
.Lseal:
    sub r14, 32
    mov r8d, [r14+24]
    cmp r8d, 4
    je .Lsealed
    mov ecx, [r14]
    mov edx, [r14+12]
    cmp r8d, 32
    je .Lpublish
    add ecx, [r14+4]
    sub edx, [r14+4]
.Lpublish:
    add rcx, r12
    call .Lprotect
.Lsealed:
    cmp byte ptr [r14+24], 32
    jne .Lseal
    or rcx, -1
    mov edx, [r14]
    add rdx, r12
    mov r8d, [r14+12]
    call [rbx+16]
    // PkMeta.trim_len stops at the page containing the import directory.
    mov rcx, r13
    mov edx, [rbx+4]
    call [rbx+24]
    mov byte ptr [rbx], 2
.Lwait:
    cmp dword ptr [rbx], 2
    jne .Lwait
    mov rax, rbp
    mov r11, r12
    add rsp, 56
    pop r15
    pop r14
    pop r13
    pop r12
    pop rsi
    pop rdi
    pop rbp
    pop rbx
    jmp .Lentry
.Lprotect:
    sub rsp, 40
    lea r9, [rsp+32]
    call [rbx+8]
    add rsp, 40
    test eax, eax
    jnz .Lprotected
    ud2
.Lprotected:
    ret

#include "bcj_x86_64.S"
.balign 4
.globl packld_stub_cfg
packld_stub_cfg:
    // self, entry, metadata, payload, payload length, section count,
    // relocation count and the 64-bit preferred image base.
    .zero 36
