#pragma once
#include <string.h>

// Clang 18 and earlier ignore -fno-plt on AArch64. LLD can place the PLT
// after .text, so early libc calls need to use the GOT.
#if defined(__linux__) && defined(__aarch64__) && __clang_major__ < 19 && !defined(PACKLD_STUB_BUILD)
#define PACKLD_IMPORT(fn) __extension__ ({ \
    __typeof__(&(fn)) pk_fn = &(fn);       \
    __asm__("" : "+r"(pk_fn));             \
    pk_fn;                                \
})
#else
#define PACKLD_IMPORT(fn) (fn)
#endif

// Zig can resolve these calls to compiler-rt at the end of .text. Keep
// the operations inside the initializer and decoder's native prefix.
#if defined(__linux__) && defined(__aarch64__) && !defined(PACKLD_STUB_BUILD)
#include "memory.h"
#define PACKLD_LOCAL_MEMOPS 1
#define PACKLD_MEMOP(fn, d, s, n) \
    (__builtin_constant_p(n) && (n) <= 32 ? __builtin_##fn((d), (s), (n)) \
                                          : pk_##fn((d), (s), (n)))
#define memcpy(d, s, n) PACKLD_MEMOP(memcpy, d, s, n)
#define memmove(d, s, n) PACKLD_MEMOP(memmove, d, s, n)
#define memset(d, c, n) PACKLD_MEMOP(memset, d, c, n)
#define PACKLD_COPY memcpy
#else
#define PACKLD_COPY __builtin_memcpy
#endif
