#pragma once
#include <stdint.h>
#include "early.h"

#if defined(__x86_64__) && defined(PACKLD_PLZ_PE)
#define PK_ABI __attribute__((ms_abi))
#else
#define PK_ABI
#endif

PK_ABI int packld_decode_v1(uint8_t *, size_t, const uint8_t *, size_t);

static inline uint64_t pk_u64(const uint8_t *p) {
    uint64_t v;
    __builtin_memcpy_inline(&v, p, sizeof(v));
    return v;
}

typedef struct {
    uint32_t stored, raw, span, filtered;
} PkBlock;

typedef struct {
    void *ctx;
    uint8_t *buf;
    size_t cap;
} PkScratch;

typedef void (PK_ABI *PkFiltered)(uint8_t *out, size_t raw, const uint8_t *src, size_t stored, void *ctx);

static inline PkBlock pk_read_block(const uint8_t *src, size_t src_left, size_t out_left) {
    if (src_left < 8) {
        __builtin_trap();
    }
    uint64_t hdr = pk_u64(src);
    unsigned filtered = (uint32_t)hdr >> 31;
    uint32_t stored = (uint32_t)hdr & 0x7fffffffu;
    uint32_t raw = hdr >> 32;
    uint32_t span = 8 + ((stored + 7) & ~7u);
    if (!stored || span > src_left || stored > raw || raw > out_left || (filtered && stored == raw)) {
        __builtin_trap();
    }
    return (PkBlock){ stored, raw, span, filtered };
}

static inline __attribute__((always_inline)) void pk_unpack_block(
    uint8_t *out, const uint8_t *src, PkBlock block, PkFiltered filtered, void *ctx
) {
    if (block.stored == block.raw) {
        PACKLD_COPY(out, src + 8, block.raw);
    } else if (block.filtered) {
        filtered(out, block.raw, src + 8, block.stored, ctx);
    } else if (!packld_decode_v1(out, block.raw, src + 8, block.stored)) {
        __builtin_trap();
    }
}

static void pk_unpack_blocks(
    uint8_t *out,
    size_t out_size,
    const uint8_t *src,
    size_t src_len,
    PkFiltered filtered,
    void *ctx
) {
    while (src_len) {
        PkBlock block = pk_read_block(src, src_len, out_size);
        pk_unpack_block(out, src, block, filtered, ctx);
        src += block.span;
        src_len -= block.span;
        out += block.raw;
        out_size -= block.raw;
    }
    if (out_size) {
        __builtin_trap();
    }
}
