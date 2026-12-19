#pragma once
#include "blocks.h"

// Inverse of delta_shuffle in src/codec/block.rs. Keep the scratch bound
// independent of block size. The tail after the final full tile is literal.
static PK_ABI void pk_unpack_shuffled(
    uint8_t *p, size_t size, const uint8_t *src, size_t stored, void *ctx
) {
    (void)ctx;
    if (!packld_decode_v1(p, size, src, stored)) {
        __builtin_trap();
    }
    for (; size >= 1024; p += 1024, size -= 1024) {
        uint32_t words[256], value = 0;
        for (unsigned i = 0; i < 256; ++i) {
            value += (uint32_t)p[i] | (uint32_t)p[256 + i] << 8
                   | (uint32_t)p[512 + i] << 16 | (uint32_t)p[768 + i] << 24;
            words[i] = value;
        }
        PACKLD_COPY(p, words, sizeof(words));
    }
}
