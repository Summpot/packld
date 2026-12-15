#pragma once
#include <stdint.h>
#include <stddef.h>

static inline void pk_flush_icache(uintptr_t start, size_t len) {
#ifdef __aarch64__
    uint64_t ctr;
    __asm__ volatile("mrs %0, ctr_el0" : "=r"(ctr));
    size_t dline = 4u << ((ctr >> 16) & 0xf);
    size_t iline = 4u << (ctr & 0xf);
    uintptr_t end = start + len;
    for (uintptr_t p = start & ~(dline - 1); p < end; p += dline) {
        __asm__ volatile("dc cvau, %0" :: "r"(p) : "memory");
    }
    __asm__ volatile("dsb ish" ::: "memory");
    for (uintptr_t p = start & ~(iline - 1); p < end; p += iline) {
        __asm__ volatile("ic ivau, %0" :: "r"(p) : "memory");
    }
    __asm__ volatile("dsb ish\nisb" ::: "memory");
#else
    (void)start;
    (void)len;
#endif
}
