// x0 states, x1 slots, x2 refill cursor, x3 end, x4 output, w5 count.
.text
#ifdef PACKLD_PLZ_PE
// Probe each 4 KiB guard page before using the 27,904-byte model area.
// The freestanding PE decoder cannot depend on compiler-rt stack probes.
#ifdef __ELF__
.hidden pk_plz_history
.hidden pk_plz_decode
#endif
.globl pk_plz_history
pk_plz_history:
    stp     x29, x30, [sp, #-16]!
    mov     w6, #6
.Lprobe:
    sub     sp, sp, #1, lsl #12
    str     xzr, [sp]
    subs    w6, w6, #1
    b.ne    .Lprobe
    sub     sp, sp, #3328
    str     xzr, [sp]
    mov     x5, x4
    mov     x4, sp
    bl      pk_plz_decode
    add     sp, sp, #6, lsl #12
    add     sp, sp, #3328
    ldp     x29, x30, [sp], #16
    ret
#endif
#ifdef __ELF__
.hidden pk_plz_literals
.hidden pk_plz_sequences
#endif
.globl pk_plz_literals
.p2align 4
pk_plz_literals:
    ldp     q0, q16, [x0]
    add     x6, x0, #32
    ld1r    {v17.4s}, [x6]
    mov     v18.16b, v16.16b
    movi    v19.4s, #1, msl #8
    adr     x6, .Lweights
    ldp     q20, q21, [x6]
    add     x6, x6, #32
.Lliteral:
    cmp     x2, x3
    b.hi    .Lbad
    and     v1.16b, v0.16b, v19.16b
    orr     v1.16b, v1.16b, v18.16b
    ushr    v0.4s, v0.4s, #9
    umov    w7, v1.s[0]
    umov    w8, v1.s[1]
    umov    w9, v1.s[2]
    umov    w10, v1.s[3]
    ldr     s2, [x1, x7, lsl #2]
    ldr     w8, [x1, x8, lsl #2]
    ldr     w9, [x1, x9, lsl #2]
    ldr     w10, [x1, x10, lsl #2]
    mov     v2.s[1], w8
    mov     v2.s[2], w9
    mov     v2.s[3], w10
    ushr    v3.4s, v2.4s, #17
    ushr    v4.4s, v2.4s, #8
    and     v4.16b, v4.16b, v19.16b
    mla     v4.4s, v0.4s, v3.4s
    ushr    v5.4s, v4.4s, #16
    cmeq    v5.4s, v5.4s, #0
    and     v6.16b, v5.16b, v20.16b
    addv    s6, v6.4s
    fmov    w7, s6
    ldr     d7, [x2]
    ldr     d1, [x6, x7, lsl #3]
    cnt     v6.8b, v6.8b
    umov    w7, v6.b[0]
    add     x2, x2, x7, lsl #1
    shl     v0.4s, v4.4s, #16
    bif     v0.16b, v4.16b, v5.16b
    tbl     v7.8b, {v7.16b}, v1.8b
    uxtl    v7.4s, v7.4h
    orr     v0.16b, v0.16b, v7.16b
    shl     v18.4s, v2.4s, #3
    and     v18.16b, v18.16b, v17.16b
    orr     v18.16b, v18.16b, v16.16b
    tbl     v2.8b, {v2.16b}, v21.8b
    str     s2, [x4], #4
    subs    w5, w5, #1
    b.ne    .Lliteral
    str     q0, [x0]
    mov     x0, x2
    ret
.Lbad:
    mov     x0, xzr
    ret

.macro step state, slot, log=8
    ubfx    w15, \slot, #8, #8
    lsr     \slot, \slot, #17
    lsr     \state, \state, #\log
    madd    \state, \slot, \state, w15
.endm
.macro normalize state
    ldrh    w15, [x2]
    cmp     \state, #16, lsl #12
    orr     w15, w15, \state, lsl #16
    csel    \state, w15, \state, lo
    add     x15, x2, #2
    csel    x2, x15, x2, lo
.endm
.globl pk_plz_sequences
.p2align 4
pk_plz_sequences:
    // x6 selects the literal-length table. Inline decoding requests a
    // single tuple, since its next row depends on the actual match bytes.
    add     x17, x1, x6, lsl #10
    ldp     w6, w7, [x0]
    ldr     w8, [x0, #8]
    add     x9, x1, #4096
    add     x10, x9, #1024
.Ltriple:
    cmp     x2, x3
    b.hi    .Lbad
    and     w11, w6, #255
    and     w12, w7, #255
    ldr     w11, [x17, x11, lsl #2]
    ldr     w12, [x9, x12, lsl #2]
    str     wzr, [x4]
    strb    w11, [x4]
    and     w14, w11, #255
    step    w6, w11
    normalize w6
#ifndef PACKLD_PLZ_DIRECT
    cmp     w14, #33
    b.hs    .Ladvance
#endif
    strb    w12, [x4, #1]
    cmp     w14, #0
    cset    w14, eq
    and     w13, w12, #255
    cmp     w13, #2
    cset    w13, lo
    add     w14, w14, w13, lsl #1
    and     w13, w8, #255
    orr     w13, w13, w14, lsl #8
    ldr     w13, [x10, x13, lsl #2]
    step    w7, w12
    strb    w13, [x4, #2]
    and     w14, w13, #255
    step    w8, w13
    normalize w7
    normalize w8
    cmp     w14, #11
    b.lo    .Ladvance
    and     w13, w7, #63
    add     w13, w13, #1024
    ldr     w13, [x10, x13, lsl #2]
    strb    w13, [x4, #3]
    step    w7, w13, 6
    normalize w7
.Ladvance:
    add     x4, x4, #4
    subs    w5, w5, #1
    b.ne    .Ltriple
    stp     w6, w7, [x0]
    str     w8, [x0, #8]
    mov     x0, x2
    ret
.p2align 4
.Lweights:
    .long 1, 2, 4, 8
    .byte 0,4,8,12,128,128,128,128,128,128,128,128,128,128,128,128
.Lrefill:
#define PLZ_ROW(...) .byte __VA_ARGS__
#include "plz_refill.h"
#ifdef __ELF__
.section .note.GNU-stack,"",%progbits
#endif
