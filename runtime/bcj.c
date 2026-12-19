// Inverse of src/image/blocks.rs.
#include <stdint.h>
#include <stddef.h>
#include "blocks.h"

#if (defined(__aarch64__) && !defined(PACKLD_TEST_X86_BCJ)) || defined(PACKLD_TEST_ARM_BCJ)
PK_ABI void pk_unbcj(uint8_t *p, size_t len, const uint8_t *src, size_t stored, void *ctx) {
    (void)ctx;
    if (src && !packld_decode_v1(p, len, src, stored)) {
        __builtin_trap();
    }
    for (size_t i = 0; i < len / 4; ++i) {
        uint32_t pos = (uint32_t)i;
        uint32_t v;
        __builtin_memcpy_inline(&v, p + 4 * i, 4);
        if ((v >> 26) == 0x25u || (v >> 26) == 0x05u) {
            v = (v & 0xfc000000u) | ((v - pos) & 0x03ffffffu);
        } else if ((v & 0x9f000000u) == 0x90000000u) {
            uint32_t page = ((v >> 29) & 3) | ((v >> 3) & 0x1ffffcu);
            page -= pos >> 10;
            v = (v & 0x9f00001fu) | ((page & 3) << 29) | ((page & 0x1ffffcu) << 3);
        } else {
            continue;
        }
        __builtin_memcpy_inline(p + 4 * i, &v, 4);
    }
}
#else
#ifdef __x86_64__
#include <emmintrin.h>

static inline unsigned candidates_vec(__m128i b) {
    __m128i rex = _mm_cmpeq_epi8(_mm_and_si128(b, _mm_set1_epi8((char)0xf0)), _mm_set1_epi8(0x40));
    __m128i jmp = _mm_cmpeq_epi8(_mm_and_si128(b, _mm_set1_epi8((char)0xfe)), _mm_set1_epi8((char)0xe8));
    __m128i jcc = _mm_cmpeq_epi8(b, _mm_set1_epi8(0x0f));
    __m128i ind = _mm_cmpeq_epi8(b, _mm_set1_epi8((char)0xff));
    return (unsigned)_mm_movemask_epi8(
        _mm_or_si128(_mm_or_si128(rex, jmp), _mm_or_si128(jcc, ind)));
}
#endif

static inline uint32_t pk_u32(const uint8_t *p) {
    uint32_t v;
    __builtin_memcpy_inline(&v, p, 4);
    return v;
}

static inline void pk_unpack_sub(uint8_t *dst, size_t raw, const uint8_t *src, size_t stored) {
    if (!raw) {
        if (stored) __builtin_trap();
        return;
    }
    if (stored == raw) {
        PACKLD_COPY(dst, src, raw);
    } else if (!stored || stored > raw || !packld_decode_v1(dst, raw, src, stored)) {
        __builtin_trap();
    }
}

// Prefix-free match for x86-64 stream separation:
// 1 = BCJ target (E8, FF 15/25, REX + op + RIP-relative ModRM)
// 2 = raw disp32 (E9, 0F 80..8F, REX + op + [reg+disp32] ModRM)
static inline int match_x64(const uint8_t *out, size_t mpos, size_t opos, size_t raw, size_t *plen) {
    uint8_t b0 = out[mpos];
    size_t left = raw - opos;
    if ((b0 & 0xf0u) == 0x40u) {
        if (left >= 7 && mpos + 2 < raw) {
            uint8_t op = out[mpos + 1];
            if (op == 0x8d || op == 0x8b || op == 0x89 || op == 0x3b || op == 0x39) {
                uint8_t m = out[mpos + 2];
                if ((m & 0xc7u) == 5u) { *plen = 3; return 1; }
                if ((m & 0xc0u) == 0x80u && (m & 7u) != 4u) { *plen = 3; return 2; }
            }
        }
    } else if (b0 == 0xe8) {
        if (left >= 5) { *plen = 1; return 1; }
    } else if (b0 == 0xe9) {
        if (left >= 5) { *plen = 1; return 2; }
    } else if (b0 == 0x0f) {
        if (left >= 6 && mpos + 1 < raw && (uint8_t)(out[mpos + 1] - 0x80u) < 16u) {
            *plen = 2;
            return 2;
        }
    } else if (b0 == 0xff) {
        if (left >= 6 && mpos + 1 < raw && (out[mpos + 1] == 0x15 || out[mpos + 1] == 0x25)) {
            *plen = 2;
            return 1;
        }
    }
    return 0;
}

PK_ABI void pk_unsplit_x64(
    uint8_t *out, size_t raw, size_t m_raw,
    const uint8_t *t_buf, size_t t_raw,
    const uint8_t *d_buf, size_t d_raw
) {
    size_t opos = 0, mpos = raw - m_raw;
    const uint8_t *tp = t_buf, *t_end = t_buf + t_raw;
    const uint8_t *dp = d_buf, *d_end = d_buf + d_raw;
    while (mpos < raw) {
#ifdef __x86_64__
        if (mpos + 16 <= raw && mpos - opos >= 16) {
            __m128i v = _mm_loadu_si128((const __m128i *)(out + mpos));
            _mm_storeu_si128((__m128i *)(out + opos), v);
            unsigned hits = candidates_vec(v);
            while (hits) {
                unsigned skip = (unsigned)__builtin_ctz(hits);
                size_t plen = 0;
                int kind = match_x64(out, mpos + skip, opos + skip, raw, &plen);
                if (kind) {
                    if (skip + plen > 16) {
                        for (size_t k = 0; k < plen; ++k)
                            out[opos + skip + k] = out[mpos + skip + k];
                    }
                    mpos += skip + plen;
                    opos += skip + plen + 4;
                    uint32_t w;
                    if (kind == 1) {
                        if ((size_t)(t_end - tp) < 4) __builtin_trap();
                        w = pk_u32(tp);
                        tp += 4;
                        if (w + 0x01000000u < 0x02000000u) {
                            w = (uint32_t)((int32_t)((w - (uint32_t)opos) << 7) >> 7);
                        }
                    } else {
                        if ((size_t)(d_end - dp) < 4) __builtin_trap();
                        w = pk_u32(dp);
                        dp += 4;
                    }
                    __builtin_memcpy_inline(out + opos - 4, &w, 4);
                    goto next_iter;
                }
                hits &= hits - 1;
            }
            opos += 16;
            mpos += 16;
            continue;
        }
#endif
        size_t plen = 0;
        int kind = match_x64(out, mpos, opos, raw, &plen);
        if (!kind) {
            out[opos++] = out[mpos++];
            continue;
        }
        for (size_t k = 0; k < plen; ++k) out[opos + k] = out[mpos + k];
        mpos += plen;
        opos += plen + 4;
        uint32_t v;
        if (kind == 1) {
            if ((size_t)(t_end - tp) < 4) __builtin_trap();
            v = pk_u32(tp);
            tp += 4;
            if (v + 0x01000000u < 0x02000000u) {
                v = (uint32_t)((int32_t)((v - (uint32_t)opos) << 7) >> 7);
            }
        } else {
            if ((size_t)(d_end - dp) < 4) __builtin_trap();
            v = pk_u32(dp);
            dp += 4;
        }
        __builtin_memcpy_inline(out + opos - 4, &v, 4);
#ifdef __x86_64__
    next_iter:;
#endif
    }
    if (opos != raw || mpos != raw || tp != t_end || dp != d_end) {
        __builtin_trap();
    }
}

#ifndef PACKLD_AOT_LIBRARY
__attribute__((visibility("hidden"))) PK_ABI uint8_t *pk_scratch_buf(void *ctx, size_t len);
#endif

PK_ABI void pk_unbcj(uint8_t *out, size_t raw, const uint8_t *src, size_t stored, void *ctx) {
    if (stored < 24) __builtin_trap();
    uint32_t m_raw = pk_u32(src + 0), m_stored = pk_u32(src + 4);
    uint32_t t_raw = pk_u32(src + 8), t_stored = pk_u32(src + 12);
    uint32_t d_raw = pk_u32(src + 16), d_stored = pk_u32(src + 20);
    if ((t_raw & 3u) || (d_raw & 3u) || t_raw > raw || d_raw > raw - t_raw ||
        m_raw != raw - t_raw - d_raw ||
        m_stored > stored - 24 || t_stored > stored - 24 - m_stored ||
        d_stored != stored - 24 - m_stored - t_stored) {
        __builtin_trap();
    }
    const uint8_t *p = src + 24;
    pk_unpack_sub(out + (raw - m_raw), m_raw, p, m_stored);
    p += m_stored;
    size_t td_raw = (size_t)t_raw + (size_t)d_raw;
    uint8_t *scratch = NULL;
    if (td_raw) {
        scratch = pk_scratch_buf(ctx, td_raw);
        if (!scratch) __builtin_trap();
        pk_unpack_sub(scratch, t_raw, p, t_stored);
        pk_unpack_sub(scratch + t_raw, d_raw, p + t_stored, d_stored);
    }
    pk_unsplit_x64(out, raw, m_raw, scratch, t_raw, scratch ? scratch + t_raw : NULL, d_raw);
}
#endif
