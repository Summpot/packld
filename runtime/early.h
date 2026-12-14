#pragma once
#include <string.h>

// Clang 18 and earlier ignore -fno-plt on AArch64. LLD can place the PLT
// after .text, so the preinitializer and both decoders must be able to call
// libc without going through it. Keep small constant copies inline.
#if defined(__linux__) && defined(__aarch64__) && __clang_major__ < 19 && !defined(PACKLD_STUB_BUILD)
#define PACKLD_FORCE_GOT 1
#define PACKLD_IMPORT(fn) __extension__ ({ \
    __typeof__(&(fn)) pk_fn = &(fn);       \
    __asm__("" : "+r"(pk_fn));             \
    pk_fn;                                \
})
#define PACKLD_MEMOP(fn, d, s, n) \
    (__builtin_constant_p(n) && (n) <= 32 ? __builtin_##fn((d), (s), (n)) \
                                          : PACKLD_IMPORT(fn)((d), (s), (n)))
#define memcpy(d, s, n) PACKLD_MEMOP(memcpy, d, s, n)
#define memmove(d, s, n) PACKLD_MEMOP(memmove, d, s, n)
#define memset(d, c, n) PACKLD_MEMOP(memset, d, c, n)
#define PACKLD_COPY memcpy
#else
#define PACKLD_IMPORT(fn) (fn)
#define PACKLD_COPY __builtin_memcpy
#endif
