// Interleave relocations more frequently than a 4 KiB literal gap. Keep the
// referenced bytes in a separate section so the assembler emits PC fixups.
.data
.globl marker
marker:
.byte 23, 71, 98, 121

#ifdef _WIN32
.section .rdata$fields,"dr"
#else
.hidden marker
.section .data.rel.ro.fields,"aw",%progbits
#endif
.p2align 3
#ifdef LARGE_FIRST_GAP
// One outlier would otherwise widen all 6144 (ELF) or 8192 (COFF) gaps.
.globl fields_start
fields_start:
.fill 65536,1,0x52
#endif
.globl fields
fields:
.rept 2048
.quad marker + 1
.long marker + 2 - .
#ifdef _WIN32
.rva marker + 3
#else
.long 0x12345678
#endif
#ifndef _WIN32
.quad marker + 3 - .
#else
.quad marker + 3
#endif
.fill 104,1,0x52
.endr

// A second section needs two-byte gaps while the dense rows need one.
// Its first slot must not alias the first table's slot array.
#ifdef _WIN32
.section .rdata$other,"dr"
#else
.section .data.rel.ro.other,"aw",%progbits
#endif
.p2align 3
.globl other
other:
.quad marker + 2
.fill 49152,1,0x43
.long marker + 1 - .
.long 0x12345678
.fill 49144,1,0x43
.quad marker
#ifndef _WIN32
.section .note.GNU-stack,"",%progbits
#endif
