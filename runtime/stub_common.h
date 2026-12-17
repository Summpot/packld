#pragma once
#include <stddef.h>
#include <stdint.h>
#include "memory.h"

#ifdef PACKLD_PLZ_PE
// All PE stubs share the first 36 bytes. The compact x64 image ends
// here, with relocation gaps immediately after the section descriptors.
typedef struct __attribute__((packed)) {
    uint32_t self_rva, entry_rva, meta_rva, payload_rva;
    uint32_t payload_size, section_count, reloc_count;
    uint64_t preferred_base;
    uint32_t reloc_rva, decode_jobs;
    uint32_t assets_rva, assets_len, assets_output_rva, assets_output_len;
} PackldStubConfig;
_Static_assert(sizeof(PackldStubConfig) == 60, "PE stub configuration");

static inline uint8_t *pk_base(const PackldStubConfig *cfg) {
    return (uint8_t *)cfg - cfg->self_rva;
}
#else
typedef struct {
    uint64_t magic;
    uint64_t stub_size;
    int64_t payload_delta;
    uint64_t payload_size;
    int64_t target_delta;
    uint64_t target_raw_size;
    uint64_t target_map_size;
    int64_t entry_delta;
    uint64_t page_size;
    int64_t ro_delta;
    uint64_t ro_raw_size;
    uint64_t ro_map_size;
    uint64_t ro_payload_size;
} PackldStubConfig;

_Static_assert(sizeof(PackldStubConfig) == 104, "ELF stub configuration");
#endif

typedef struct {
    uint32_t target_rva, native_prefix, raw_size, map_size;
    uint32_t payload_off, payload_size, final_protect, filter_kind;
} PkRestoreSection;

_Static_assert(sizeof(PkRestoreSection) == 32, "keep in sync with RestoreSection");
#define PDATA_DELTA 1u

__attribute__((section(".rodata.pkcfg"), used, aligned(8)))
const PackldStubConfig packld_stub_cfg = {0};

static inline const PackldStubConfig *pk_cfg(void) {
    const PackldStubConfig *p = &packld_stub_cfg;
    __asm__ volatile("" : "+r"(p));
    return p;
}

void *memcpy(void *restrict dst, const void *restrict src, size_t n) {
#ifdef __x86_64__
    void *p = dst;
    __asm__ volatile("rep movsb" : "+D"(p), "+S"(src), "+c"(n) :: "memory");
    return dst;
#else
    return pk_memcpy(dst, src, n);
#endif
}

void *memmove(void *dst, const void *src, size_t n) {
    return pk_memmove(dst, src, n);
}

void *memset(void *dst, int c, size_t n) {
#ifdef __x86_64__
    void *p = dst;
    __asm__ volatile("rep stosb" : "+D"(p), "+c"(n) : "a"(c) : "memory");
    return dst;
#else
    return pk_memset(dst, c, n);
#endif
}

int memcmp(const void *a, const void *b, size_t n) {
    const uint8_t *pa = (const uint8_t *)a;
    const uint8_t *pb = (const uint8_t *)b;
    for (size_t i = 0; i < n; i++) {
        if (pa[i] != pb[i]) {
            return pa[i] < pb[i] ? -1 : 1;
        }
    }
    return 0;
}

#include "blocks.h"
__attribute__((visibility("hidden"))) void pk_unbcj(uint8_t *p, size_t len);

#ifdef PACKLD_PLZ_LAZY
#include "lazy.h"
#endif
