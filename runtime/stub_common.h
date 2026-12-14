#pragma once
#include <stddef.h>
#include <stdint.h>

#define PACKLD_STUB_MAGIC UINT64_C(0x504B4C4453545542)
#define PACKLD_FLAG_ZSTD UINT64_C(1)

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
    uint64_t flags;
} PackldStubConfig;

__attribute__((section(".rodata.pkcfg"), used, aligned(8)))
const PackldStubConfig packld_stub_cfg = {
    .magic = PACKLD_STUB_MAGIC,
};

static inline const PackldStubConfig *pk_cfg(void) {
    const PackldStubConfig *p = &packld_stub_cfg;
    __asm__ volatile("" : "+r"(p));
    return p;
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
    memcpy(&v, p, sizeof(v));
    return v;
}

static inline void pk_unpack_blocks(
    uint8_t *out,
    size_t out_size,
    const uint8_t *src,
    size_t src_len,
    void *ws,
    size_t ws_len
) {
    size_t pos = 0;
    size_t written = 0;
    while (pos < src_len) {
        if (src_len - pos < 8) {
            __builtin_trap();
        }
        uint64_t hdr = pk_u64(src + pos);
        size_t stored = (uint32_t)hdr;
        size_t raw = (size_t)(hdr >> 32);
        size_t padded = (stored + 7) & ~(size_t)7;
        if (!stored || padded > src_len - pos - 8 || stored > raw || raw > out_size - written) {
            __builtin_trap();
        }
        if (stored == raw) {
            memcpy(out + written, src + pos + 8, raw);
        } else if (!packld_decode_ws(out + written, raw, src + pos + 8, stored, ws, ws_len)) {
            __builtin_trap();
        }
        pos += 8 + padded;
        written += raw;
    }
    if (written != out_size) {
        __builtin_trap();
    }
}
