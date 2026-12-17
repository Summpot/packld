// The single-worker PE subset has its own header parser. Both decoders
// enter the same sequence loop with three rANS states in r8d..r10d.
.intel_syntax noprefix
.text
#ifdef PACKLD_STUB_SINGLE
// SysV arguments are destination, raw size, source and stored size.
// The scratch frame starts with the Ans layout consumed by the SIMD loop.
.globl pk_plz_compact
#ifdef __ELF__
.hidden pk_plz_compact
#endif
pk_plz_compact:
    lea rax, [rsi-1]
    cmp rax, 0xfffff
    ja .Lreject
    cmp rcx, 2
    jne .Lheader
    cmp byte ptr [rdx], 0x52
    jne .Lreject
    mov al, [rdx+1]
    mov ecx, esi
    rep stosb
    push 1
    pop rax
    ret
.Lreject:
    xor eax, eax
    ret
.Lheader:
    cmp ecx, 32
    jb .Lreject
    cmp rcx, 0x100000
    ja .Lreject
    movzx eax, byte ptr [rdx]
    cmp al, 0x50
    je .Lframe
    sub al, 0x53
    cmp al, 2
    ja .Lreject
.Lframe:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    // Probe every guard page even when the first model is small.
    push 6
    pop rbx
.Lmodel_page:
    sub rsp, 4096
    mov [rsp], eax
    dec ebx
    jne .Lmodel_page
    sub rsp, 3464
    lea rbp, [rsp+128]
    mov [rsp+40], rdx
    mov [rsp+48], rdi
    lea r12, [rdi+rsi]
    mov eax, [rdx+5]
    cmp eax, esi
    ja .Lbad_header
    mov r15, r12
    sub r15, rax
    mov eax, [rdx+8]
    shr eax, 8
    jz .Lbad_header
    cmp eax, esi
    ja .Lbad_header
    mov [rsp+88], eax
    lea r14, [rdx+rcx-16]
    movups xmm0, [r14]
    movaps [rsp], xmm0
    psrld xmm0, 16
    packssdw xmm0, xmm0
    pxor xmm1, xmm1
    pcmpeqw xmm0, xmm1
    pmovmskb eax, xmm0
    test eax, eax
    jnz .Lbad_header
    xor eax, eax
    movaps [rsp+16], xmm1
    mov [rsp+32], eax
    mov [rsp+64], rax
    lea rsi, [rdx+12]
    mov rdi, rbp
    push 11
    pop r8
    cmp byte ptr [rdx], 0x50
    je .Ltable
    cmp byte ptr [rdx], 0x55
    jne .Lcontexts
    mov [rsp+64], rsi
    add rsi, 256
    mov r8b, 27
    jmp .Ltable
.Lcontexts:
    mov r8b, 14
    cmp byte ptr [rdx], 0x53
    jne .Lprevious
    mov byte ptr [rsp+21], 2
    mov byte ptr [rsp+25], 4
    mov byte ptr [rsp+29], 6
    jmp .Ltable
.Lprevious:
    mov byte ptr [rsp+33], 6
    jmp .Ltable
.Lbad_header:
    jmp .Lfail
.Ltable:
    xor ebx, ebx
    mov r9d, 256
    mov edx, r9d
    cmp eax, 9
    ja .Lliteral_table
    lea rdx, [rip+.Lalphabets]
    movzx edx, byte ptr [rdx+rax]
    jne .Lsequence_table
    shr r9d, 2
    jmp .Lsequence_table
.Lliteral_table:
    cmp r8d, 27
    jne .Llarge
    cmp eax, 26
    jne .Lsequence_table
.Llarge:
    add r9d, r9d
.Lsequence_table:
    lea r10d, [rax+1]
.Lfrequency:
    cmp rsi, r14
    jae .Lbad_header
    cmp ebx, edx
    jae .Lbad_header
    movzx ecx, byte ptr [rsi]
    inc rsi
    test cl, cl
    jns .Lfill
    cmp cl, 130
    jbe .Lwide
    cmp cl, 192
    jb .Lzeros
    mov eax, ecx
    and eax, 15
    lea ebx, [rbx+rax+1]
    cmp ebx, edx
    jae .Lbad_header
    shr ecx, 4
    sub ecx, 11
    jmp .Lfill
.Lzeros:
    lea ebx, [rbx+rcx-129]
    jmp .Lfrequency
.Lwide:
    cmp rsi, r14
    jae .Lbad_header
    and cl, 3
    shl ecx, 8
    lodsb
    mov cl, al
    cmp cx, 128
    jb .Lbad_header
.Lfill:
    sub r9d, ecx
    jb .Lbad_header
    mov eax, ecx
    shl eax, 17
    or eax, ebx
    inc ebx
    jecxz .Lfrequency
.Lslot:
    stosd
    add eax, 256
    dec ecx
    jne .Lslot
    test r9d, r9d
    jnz .Lfrequency
    mov eax, r10d
    cmp eax, r8d
    jne .Ltable
    mov [rsp+80], rsi
    mov rdx, [rsp+40]
    mov ecx, [rdx+1]
    mov [rsp+92], ecx
    mov eax, ecx
    add rax, 7
    shr rax, 3
    lea r13, [rsi+rax]
    cmp r13, r14
    ja .Lbad_stream
    mov rax, r14
    sub rax, r13
    test al, 1
    jnz .Lbad_stream
    and ecx, 7
    jz .Lgroups
    mov al, [r13-1]
    shr al, cl
    jnz .Lbad_stream
.Lgroups:
    cmp r8d, 27
    je .Ltriples
    mov r9d, [rdx+5]
    shr r9d, 2
    jz .Ltail
    push 1
    pop rax
    cpuid
    and ecx, 0x880200
    cmp ecx, 0x880200
    jne .Ltail
    mov rdi, rsp
    lea rsi, [rbp+9472]
    mov rdx, r13
    mov rcx, r14
    mov r8, r15
    call pk_plz_literals
    test rax, rax
    jz .Lbad_stream
    mov r13, rax
    mov rdx, [rsp+40]
    mov eax, [rdx+5]
    and eax, -4
    jmp .Lpartial
.Lbad_stream:
    jmp .Lfail
.Ltail:
    xor eax, eax
.Lpartial:
    lea rdi, [r15+rax]
    mov r11, rsp
.Lone:
    cmp rdi, r12
    je .Ltriples
    cmp r13, r14
    ja .Lbad_stream
    mov ebx, [r11+16]
    lea rdx, [r15+4]
    cmp rdi, rdx
    jb .Lindex
    movzx edx, byte ptr [rdi-4]
    shl edx, 3
    and edx, [rsp+32]
    or ebx, edx
.Lindex:
    mov eax, [r11]
    mov edx, eax
    and edx, 511
    add edx, ebx
    mov edx, [rbp+rdx*4+9472]
    shr eax, 9
    call .Lstep
    mov [r11], eax
    mov [rdi], dl
    inc rdi
    add r11, 4
    lea rax, [rsp+16]
    cmp r11, rax
    cmove r11, rsp
    jmp .Lone
.Ltriples:
    mov rdi, [rsp+48]
    mov rsi, r15
    mov r8d, [rsp]
    mov r9d, [rsp+4]
    mov r10d, [rsp+8]
#else
// SysV arguments: Ans, tables, Words, output, literals, output limit.
// Frame slots: inline state +12, header +40, history +48, phrase +56,
// alignment +60, context map +64, distance +72, first context +76, extras +80,
// tokens +88, bit limit +92, cursor +96, match length +100, offsets +104.
.globl pk_plz_run
#ifdef __ELF__
.hidden pk_plz_run
#endif
pk_plz_run:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    sub rsp, 120
    mov rbp, rsi
    mov r12, r9
    mov rsi, r8
    mov r13, [rdx]
    mov r14, [rdx+8]
    mov r8d, [rdi]
    mov r9d, [rdi+4]
    mov r10d, [rdi+8]
    mov eax, [rdi+12]
    mov [rsp+12], eax
    mov eax, [rdi+36]
    mov [rsp+88], eax
    mov rax, [rdi+40]
    mov [rsp+80], rax
    mov rax, [rdi+48]
    mov [rsp+40], rax
#ifdef PACKLD_PLZ_LAZY
    mov rbx, [rdi+64]
#else
    xor ebx, ebx
    cmp byte ptr [rax], 0x55
    lea r11, [rax+12]
    cmove rbx, r11
#endif
    mov [rsp+64], rbx
    mov eax, [rax+1]
    mov [rsp+92], eax
    mov rax, [rdi+56]
    mov [rsp+48], rax
    mov rdi, rcx
    xor eax, eax
    mov [rsp+56], eax
#endif
    xor eax, eax
    mov [rsp+96], eax
    inc eax
    mov [rsp+104], eax
    shl eax, 2
    mov [rsp+108], eax
    add eax, eax
    mov [rsp+112], eax
    add eax, eax
    mov [rsp+116], eax
    jmp .Lrun

// The full decoder keeps the independent states in registers. Compact
// stubs call a shared step that also handles the nine-bit scalar tail.
.macro advance lane, wide=0, align=0
    mov ebx, edx
    shr ebx, 17
    imul \lane, ebx
    .if \wide
    mov ecx, edx
    shl ecx, 15
    shr ecx, 23
    .else
    movzx ecx, dh
    .endif
    add \lane, ecx
    mov ebx, \lane
    shl ebx, 16
    mov bx, [r13]
    lea rcx, [r13+2]
    cmp \lane, 65536
    cmovb \lane, ebx
    .if \align
    cmovae rcx, r13
    cmp r11d, 11
    cmovae r13, rcx
    cmovae r9d, \lane
    .else
    cmovb r13, rcx
    .endif
    movzx edx, dl
.endm
.macro sequence lane, low
#ifdef PACKLD_STUB_SINGLE
    mov eax, \lane
    call .Lcode
    mov \lane, eax
#else
    movzx edx, \low
    mov edx, [r11+rdx*4]
    shr \lane, 8
    advance \lane
#endif
.endm
.macro literal wide=0
#ifdef PACKLD_STUB_SINGLE
    call .Lstep
#else
    advance eax,\wide
#endif
.endm

#ifdef PACKLD_STUB_SINGLE
.Lstep:
    advance eax, 1
    ret
.Lcode:
    movzx edx, al
    mov edx, [r11+rdx*4]
    shr eax, 8
    jmp .Lstep
// The first output byte has no predecessor unless history is present.
.Lprevious_byte:
    xor edx, edx
    cmp rdi, [rsp+56]
    je .Lzero
    mov dl, [rdi-1]
.Lzero:
    ret
#endif
// Extract a width in edx, with its implicit leading bit.
.Lbits:
    mov ecx, [rsp+104]
    mov eax, ecx
    add [rsp+104], edx
    shr eax, 3
    add rax, [rsp+88]
    mov eax, [rax]
    and ecx, 7
    shr eax, cl
    mov ecx, edx
    xor edx, edx
    bts edx, ecx
    lea ebx, [rdx-1]
    and eax, ebx
    or edx, eax
    ret
.Lrun:
    cmp rdi, r12
    jae .Lbad_sequence
#ifndef PACKLD_PLZ_DIRECT
    mov edx, [rsp+56]
    test edx, edx
    jnz .Lphrase
#endif
    mov r11, [rsp+64]
    test r11, r11
    jz .Lfirst
#ifdef PACKLD_STUB_SINGLE
    call .Lprevious_byte
#else
    xor edx, edx
    cmp rdi, [rsp+48]
    je .Lno_prior
    mov dl, [rdi-1]
.Lno_prior:
#endif
    movzx r11d, byte ptr [r11+rdx]
#ifndef PACKLD_STUB_SINGLE
    mov [rsp+76], r11d
#endif
    and r11d, 48
    shl r11d, 6
.Lfirst:
    add r11, rbp
    sequence r8d, r8b
#ifndef PACKLD_PLZ_DIRECT
    cmp edx, 33
    jb .Lordinary
.Lphrase:
    mov rbx, [rsp+40]
    sub edx, 33
    movzx ecx, byte ptr [rbx+8]
    cmp edx, ecx
    jae .Lbad_sequence
    movzx eax, word ptr [rbx+rdx*2+12]
    add edx, 34
    xor ecx, ecx
    test ax, ax
    cmovs edx, ecx
    mov [rsp+56], edx
    mov r15d, eax
    and r15d, 15
    shr eax, 4
    mov edx, eax
    and eax, 63
    mov [rsp+100], eax
    shr edx, 6
    and edx, 31
    cmp edx, 10
    ja .Lbad_sequence
    jmp .Lemit
.Lordinary:
#endif
    cmp edx, 16
    jb .Lll
    sub edx, 12
    call .Lbits
.Lll:
    mov r15d, edx
    lea r11, [rbp+4096]
    sequence r9d, r9b
    cmp edx, 64
    jb .Lml
    sub edx, 60
    call .Lbits
.Lml:
    mov [rsp+100], edx
    xor r11d, r11d
    cmp edx, 2
    adc r11d, r11d
    cmp r15d, 1
    adc r11d, r11d
    shl r11d, 10
    lea r11, [rbp+r11+5120]
    sequence r10d, r10b
#ifdef PACKLD_STUB_SINGLE
    cmp edx, 11
    jb .Lemit
#endif
    mov r11d, edx
    mov eax, r9d
    mov edx, eax
    and edx, 63
    mov edx, [rbp+rdx*4+9216]
    shr eax, 6
#ifdef PACKLD_STUB_SINGLE
    call .Lstep
    mov r9d, eax
#else
    // Compute the alignment transition alongside the distance. Only
    // codes 11..41 commit its lane and any consumed refill word.
    advance eax, 0, 1
#endif
    mov [rsp+60], edx
    mov edx, r11d
.Lemit:
    cmp r13, r14
    ja .Lbad_sequence
    mov eax, [rsp+96]
    cmp eax, [rsp+92]
    ja .Lbad_sequence
    lea rcx, [rsi+r15]
    cmp rcx, r12
    ja .Lbad_sequence
    test r15d, r15d
    jz .Lll_done
    mov r11, [rsp+64]
    test r11, r11
    jz .Lstaged
    mov [rsp+72], edx
    add rsi, r15
#ifdef PACKLD_STUB_SINGLE
    call .Lprevious_byte
#else
    mov edx, [rsp+76]
#endif
    mov eax, [rsp+12]
#ifndef PACKLD_STUB_SINGLE
    jmp .Lmap_ready
#endif
.Linline:
    // The preceding byte includes match output and any chunk history.
    movzx edx, byte ptr [r11+rdx]
.Lmap_ready:
    and edx, 15
    shl edx, 8
    mov dl, al
    mov edx, [rbp+rdx*4+9472]
    shr eax, 8
    literal 0
    cmp dl, 255
    jne .Lput
    mov edx, eax
    and edx, 511
    mov edx, [rbp+rdx*4+25856]
    shr eax, 9
    literal 1
.Lput:
    cmp r13, r14
    ja .Lbad_sequence
    mov [rdi], dl
    inc rdi
    dec r15d
    jne .Linline
    mov [rsp+12], eax
    mov edx, [rsp+72]
    jmp .Lll_done
.Lstaged:
    mov ecx, r15d
#ifndef PACKLD_PLZ_DIRECT
    mov rax, [rsp+40]
    cmp byte ptr [rax], 0x51
    jne .Lplain
    mov ebx, [rsp+104]
    neg rbx
.Lpredict:
    lodsb
    lea r11, [rdi+rbx]
    cmp r11, [rsp+48]
    jb .Lstore
    add al, [r11]
.Lstore:
    stosb
    dec ecx
    jne .Lpredict
    jmp .Lll_done
.Lplain:
#endif
#ifndef PACKLD_STUB_SINGLE
    // Short literal runs need only one vector when the copy stays
    // entirely inside the staged suffix and clear of pending bytes.
    cmp ecx, 16
    ja .Lbytes
    lea rax, [rsi+16]
    cmp rax, r12
    ja .Lbytes
    lea rax, [rdi+16]
    cmp rax, rsi
    ja .Lbytes
    movdqu xmm0, [rsi]
    movdqu [rdi], xmm0
    add rdi, rcx
    add rsi, rcx
    jmp .Lll_done
.Lbytes:
#endif
    rep movsb
.Lll_done:
    mov r15d, [rsp+100]
    cmp rdi, r12
    jne .Ldistance
    or edx, r15d
    jnz .Lbad_sequence
    jmp .Lnext
.Lbad_sequence:
    jmp .Lfail
.Ldistance:
    cmp edx, 4
    jb .Lrecent
    mov r11d, edx
    sub edx, 3
    cmp edx, 8
    jb .Lslot_value
    sub edx, 7
.Lslot_value:
    cmp edx, 4
    jb .Lhigh
    mov [rsp+72], edx
    shr edx, 1
    dec edx
    call .Lbits
    mov eax, [rsp+72]
    and eax, 1
    inc eax
    shl eax, cl
    add edx, eax
    mov eax, [rsp+96]
    cmp eax, [rsp+92]
    ja .Lbad_sequence
.Lhigh:
    cmp r11d, 11
    jb .Lnew
    shl edx, 4
    or edx, [rsp+60]
    jmp .Lnew
.Lrecent:
    mov eax, edx
    mov edx, [rsp+rdx*4+104]
    test eax, eax
    jz .Lmatch
    cmp eax, 2
    jb .Lswap
    je .Lshift
.Lnew:
    mov eax, [rsp+112]
    mov [rsp+116], eax
.Lshift:
    mov eax, [rsp+108]
    mov [rsp+112], eax
.Lswap:
    mov eax, [rsp+104]
    mov [rsp+108], eax
    mov [rsp+104], edx
.Lmatch:
    mov rbx, rdi
    sub rbx, rdx
    cmp rbx, [rsp+48]
    jb .Lbad_sequence
    add r15d, 2
    lea r11, [rdi+r15]
    cmp r11, rsi
    ja .Lbad_sequence
.Lcopy:
    lea rax, [rdi+16]
    cmp rax, rsi
    ja .Lshort
    movdqu xmm0, [rbx]
    movdqu [rdi], xmm0
    push 16
    pop rcx
    cmp edx, ecx
    cmovb ecx, edx
    add rdi, rcx
    lea rax, [rdx+rdx]
    cmp edx, 16
    cmovb rdx, rax
    mov rbx, rdi
    sub rbx, rdx
    cmp rdi, r11
    jb .Lcopy
    mov rdi, r11
    jmp .Lnext
.Lshort:
    mov rcx, r11
    sub rcx, rdi
    xchg rbx, rsi
    rep movsb
    mov rsi, rbx
.Lnext:
#ifndef PACKLD_PLZ_DIRECT
    cmp dword ptr [rsp+56], 0
    jne .Lrun
#endif
    dec dword ptr [rsp+88]
    jnz .Lrun
    cmp rsi, r12
    jne .Lfail
    cmp rdi, r12
    jne .Lfail
    cmp r13, r14
    jne .Lfail
    mov eax, [rsp+96]
    cmp eax, [rsp+92]
    jne .Lfail
    mov eax, 65536
    xor eax, r8d
    xor [rsp+12], r8d
    or eax, [rsp+12]
    xor r9d, r8d
    xor r10d, r8d
    or eax, r9d
    or eax, r10d
    cmp eax, 1
    sbb eax, eax
    neg eax
    jmp .Lleave
.Lfail:
    xor eax, eax
.Lleave:
#ifdef PACKLD_STUB_SINGLE
    add rsp, 28040
#else
    add rsp, 120
#endif
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
#ifdef PACKLD_STUB_SINGLE
.Lalphabets:
    .byte 33,33,33,33,80,42,42,42,42,16
#endif
.att_syntax prefix
