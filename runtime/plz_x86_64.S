// The internal kernels use the SysV register convention, including in COFF.
.text
#include "plz_compact_x86_64.S"
#if defined(PACKLD_PLZ_PE) && !defined(PACKLD_STUB_SINGLE)
// Probe each 4 KiB guard page before using the 27,904-byte model area.
// The freestanding PE decoder cannot depend on compiler-rt stack probes.
#ifdef __ELF__
.hidden pk_plz_history
.hidden pk_plz_decode
#endif
.globl pk_plz_history
pk_plz_history:
    movl    $6, %eax
.Lprobe:
    subq    $4096, %rsp
    movb    $0, (%rsp)
    decl    %eax
    jne     .Lprobe
    subq    $3336, %rsp
    movb    $0, (%rsp)
    movq    %r8, %r9
    movq    %rsp, %r8
    call    pk_plz_decode
    addq    $27912, %rsp
    ret
#endif
#ifdef __ELF__
.hidden pk_plz_literals
#endif
// Arguments are state, slots, cursor, logical end, destination and group count.
.globl pk_plz_literals
pk_plz_literals:
    movdqu  (%rdi), %xmm1
    movdqu  16(%rdi), %xmm5
    leaq    .Lrefill(%rip), %r10
.Lliteral:
    cmpq    %rcx, %rdx
    ja      .Lbad
    pcmpeqd %xmm0, %xmm0
    psrld   $23, %xmm0
    movdqa  %xmm1, %xmm2
    pand    %xmm0, %xmm2
    por     %xmm5, %xmm2
    psrld   $9, %xmm1
    pextrw  $0, %xmm2, %eax
    pextrw  $2, %xmm2, %r11d
    movd    (%rsi,%rax,4), %xmm3
    pinsrd  $1, (%rsi,%r11,4), %xmm3
    pextrw  $4, %xmm2, %eax
    pextrw  $6, %xmm2, %r11d
    movd    (%rsi,%rax,4), %xmm4
    pinsrd  $1, (%rsi,%r11,4), %xmm4
    punpcklqdq %xmm4, %xmm3
    movdqa  %xmm3, %xmm4
    psrld   $17, %xmm4
    pmulld  %xmm4, %xmm1
    movdqa  %xmm3, %xmm2
    psrld   $8, %xmm2
    pand    %xmm0, %xmm2
    paddd   %xmm2, %xmm1
    // Each all-ones lane selects a left shift and a new low word.
    movdqa  %xmm1, %xmm0
    psrld   $16, %xmm0
    pxor    %xmm2, %xmm2
    pcmpeqd %xmm2, %xmm0
    movmskps %xmm0, %eax
    movq    (%rdx), %xmm5
    movd    (%r10,%rax,4), %xmm2
    punpcklbw %xmm2, %xmm2
    paddw   .Lpairs(%rip), %xmm2
    popcntl %eax, %eax
    leaq    (%rdx,%rax,2), %rdx
    movdqa  %xmm1, %xmm4
    pslld   $16, %xmm4
    pblendvb %xmm0, %xmm4, %xmm1
    pshufb  %xmm2, %xmm5
    pmovzxwd %xmm5, %xmm5
    por     %xmm5, %xmm1
    // Position contexts are invariant. Previous-byte mode replaces the
    // two context bits from the most recent symbol of the same lane.
    movd    32(%rdi), %xmm5
    pshufd  $0, %xmm5, %xmm5
    movdqa  %xmm3, %xmm4
    pslld   $3, %xmm4
    pand    %xmm4, %xmm5
    movdqu  16(%rdi), %xmm4
    por     %xmm4, %xmm5
    pshufb  .Lpairs(%rip), %xmm3
    pextrd  $2, %xmm3, (%r8)
    addq    $4, %r8
    decl    %r9d
    jne     .Lliteral
    movdqu  %xmm1, (%rdi)
    movq    %rdx, %rax
    ret
.Lbad:
    xorl    %eax, %eax
    ret

.p2align 4
// The refill uses the low eight controls. Symbol extraction uses bytes 8..11.
.Lpairs:
    .short 256,256,256,256
    .byte 0,4,8,12,0,0,0,0
.Lrefill:
#define PLZ_ROW(a,b,c,d,e,f,g,h) .byte a,c,e,g
#include "plz_refill.h"
#ifdef __ELF__
.section .note.GNU-stack,"",@progbits
#endif
