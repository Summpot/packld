#pragma once
#include <stddef.h>
#include <stdint.h>

#define PACKLD_STUB_MAGIC UINT64_C(0x504B4C4453545542)

typedef struct {
    uint64_t magic;
    uint64_t stub_size;
    int64_t payload_delta;
    uint64_t payload_size;
    int64_t target_delta;
    uint64_t target_raw_size;
    uint64_t target_map_size;
    int64_t entry_delta;
    int64_t meta_delta;
    int64_t reloc_delta;
    uint64_t reloc_count;
    int64_t image_base_delta;
    uint64_t preferred_base;
    uint64_t page_size;
    uint32_t decode_jobs;
    uint32_t native_prefix;
    uint32_t assets_rva;
    uint32_t assets_len;
    uint32_t assets_output_rva;
    uint32_t assets_output_len;
} PackldStubConfig;

_Static_assert(sizeof(PackldStubConfig) == 136, "keep in sync with StubConfig::encode");

__attribute__((section(".rodata.pkcfg"), used, aligned(8)))
const PackldStubConfig packld_stub_cfg = {
    .magic = PACKLD_STUB_MAGIC,
};

static inline const PackldStubConfig *pk_cfg(void) {
    const PackldStubConfig *p = &packld_stub_cfg;
    __asm__ volatile("" : "+r"(p));
    return p;
}

// Each stub links exactly one decoder. Keep private workspaces on separate
// pages and avoid allocating any scratch memory for misa77.
static inline size_t pk_workspace_size(void) {
#ifdef PACKLD_STUB_ZSTD
    extern size_t packld_zstd_ws_size(void);
    return (packld_zstd_ws_size() + 4095u) & ~(size_t)4095u;
#else
    return 0;
#endif
}

int packld_decode_ws(
    unsigned char *out,
    size_t size,
    const unsigned char *src,
    size_t len,
    void *ws,
    size_t ws_len
);

void *memcpy(void *restrict dst, const void *restrict src, size_t n) {
    uint8_t *d = (uint8_t *)dst;
    const uint8_t *s = (const uint8_t *)src;
    // Copy full words for large payloads, including the compressed ELF
    // segment that must be staged before its original mapping is replaced.
    while (n >= 32) {
        __builtin_memcpy_inline(d, s, 32);
        d += 32;
        s += 32;
        n -= 32;
    }
    for (size_t i = 0; i < n; i++) {
        d[i] = s[i];
    }
    return dst;
}

void *memmove(void *dst, const void *src, size_t n) {
    uint8_t *d = (uint8_t *)dst;
    const uint8_t *s = (const uint8_t *)src;
    if (d < s) {
        for (size_t i = 0; i < n; i++) {
            d[i] = s[i];
        }
    } else if (d > s) {
        for (size_t i = n; i != 0; i--) {
            d[i - 1] = s[i - 1];
        }
    }
    return dst;
}

void *memset(void *dst, int c, size_t n) {
    uint8_t *d = (uint8_t *)dst;
    uint8_t v = (uint8_t)c;
    for (size_t i = 0; i < n; i++) {
        d[i] = v;
    }
    return dst;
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

static inline uint64_t pk_u64(const uint8_t *p) {
    uint64_t v;
    __builtin_memcpy_inline(&v, p, sizeof(v));
    return v;
}

typedef struct {
    size_t stored;
    size_t raw;
    size_t span;
    unsigned filtered;
} PkBlock;

void pk_unbcj(uint8_t *p, size_t len);
typedef void (*PkInverse)(uint8_t *, size_t);

static inline PkBlock pk_read_block(const uint8_t *src, size_t src_left, size_t out_left) {
    if (src_left < 8) {
        __builtin_trap();
    }
    uint64_t hdr = pk_u64(src);
    unsigned filtered = (uint32_t)hdr >> 31;
    size_t stored = (uint32_t)hdr & 0x7fffffffu;
    size_t raw = (size_t)(hdr >> 32);
    size_t span = 8 + ((stored + 7) & ~(size_t)7);
    if (!stored || span > src_left || stored > raw || raw > out_left || (filtered && stored == raw)) {
        __builtin_trap();
    }
    return (PkBlock){ stored, raw, span, filtered };
}

// Specialize for each stream. Taking the address of an out-of-line
// inverse would introduce a GOT reference into the freestanding image.
static inline __attribute__((always_inline)) void pk_unpack_block(
    uint8_t *out, const uint8_t *src, PkBlock block, void *ws, size_t ws_len, PkInverse inverse
) {
    if (block.stored == block.raw) {
        memcpy(out, src + 8, block.raw);
    } else if (!packld_decode_ws(out, block.raw, src + 8, block.stored, ws, ws_len)) {
        __builtin_trap();
    } else if (block.filtered) {
        inverse(out, block.raw);
    }
}

static inline __attribute__((always_inline)) void pk_unpack_blocks(
    uint8_t *out,
    size_t out_size,
    const uint8_t *src,
    size_t src_len,
    void *ws,
    size_t ws_len,
    PkInverse inverse
) {
    size_t pos = 0;
    size_t written = 0;
    while (pos < src_len) {
        PkBlock block = pk_read_block(src + pos, src_len - pos, out_size - written);
        pk_unpack_block(out + written, src + pos, block, ws, ws_len, inverse);
        pos += block.span;
        written += block.raw;
    }
    if (written != out_size) {
        __builtin_trap();
    }
}
