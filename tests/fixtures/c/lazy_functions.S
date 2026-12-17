// Keep cold calls in disjoint chunks regardless of the linker's alignment.
#ifdef _WIN32
.section .text$pa,"xr"
#else
.text
#endif
.macro cold name, value
    .space 65536
    .globl \name
\name:
#ifdef __aarch64__
    add w0, w0, #\value
#elif defined(_WIN32)
    lea \value(%rcx), %eax
#else
    lea \value(%rdi), %eax
#endif
    ret
.endm
cold cold_same, 31
cold cold_a, 1
cold cold_b, 2
cold cold_c, 3
cold cold_d, 4
cold untouched, 99
.space 65536
#ifdef _WIN32
.p2align 3
.globl code_pointer
code_pointer:
    .quad __ImageBase
.space 65536
.section .text$pq,"xr"
.space 65536
#else
.section .note.GNU-stack,"",%progbits
#endif
