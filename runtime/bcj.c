// Inverse of src/image/blocks.rs. Lazy code shares a section-relative origin.
#include <stdint.h>
#include <stddef.h>

#if (defined(__aarch64__) && !defined(PACKLD_TEST_X86_BCJ)) || defined(PACKLD_TEST_ARM_BCJ)
#ifdef PACKLD_PLZ_LAZY
void pk_unbcj_at(uint8_t *p, size_t len, uint32_t bias) {
#else
void pk_unbcj(uint8_t *p, size_t len) {
    const uint32_t bias = 0;
#endif
    for (size_t i = 0; i < len / 4; ++i) {
        uint32_t pos = bias / 4 + (uint32_t)i;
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
#ifdef PACKLD_PLZ_LAZY
void pk_unbcj(uint8_t *p, size_t len) { pk_unbcj_at(p, len, 0); }
#endif
#else
#ifdef __x86_64__
#include <emmintrin.h>

static inline unsigned candidates(const uint8_t *p) {
    __m128i b = _mm_loadu_si128((const __m128i *)p);
    __m128i rex = _mm_cmpeq_epi8(_mm_and_si128(b, _mm_set1_epi8(-16)), _mm_set1_epi8(0x40));
    __m128i call = _mm_cmpeq_epi8(b, _mm_set1_epi8((char)0xe8));
    __m128i indirect = _mm_cmpeq_epi8(b, _mm_set1_epi8(-1));
    return (unsigned)_mm_movemask_epi8(_mm_or_si128(rex, _mm_or_si128(call, indirect)));
}
#endif

static inline size_t restore(uint8_t *p, size_t i, size_t left) {
    size_t next;
    if (p[i] == 0xe8) {
        next = i + 5;
    } else if (p[i] == 0xff && left >= 6 && (p[i+1] == 0x15 || p[i+1] == 0x25)) {
        next = i + 6;
    } else if ((p[i] & 0xf0) == 0x40 && left >= 7 && (p[i+2] & 0xc7) == 5) {
        uint8_t op = p[i+1];
        if (op != 0x8d && op != 0x8b && op != 0x89 && op != 0x3b && op != 0x39)
            return i + 1;
        next = i + 7;
    } else {
        return i + 1;
    }
    uint32_t v;
    __builtin_memcpy_inline(&v, p + next - 4, 4);
    if (v + 0x01000000u < 0x02000000u) {
        v = (uint32_t)((int32_t)((v - (uint32_t)next) << 7) >> 7);
        __builtin_memcpy_inline(p + next - 4, &v, 4);
    }
    return next;
}

void pk_unbcj(uint8_t *p, size_t len) {
    size_t i = 0;
#ifdef __x86_64__
    // Leave six bytes for a RIP-relative operand at the last lane. Discard
    // all hits within a consumed instruction, even across a vector boundary.
    while (len - i >= 22) {
        size_t base = i;
        unsigned hits = candidates(p + base);
        while (hits) {
            i = restore(p, base + __builtin_ctz(hits), 7);
            hits &= ~0u << (i - base);
        }
        if (i < base + 16) i = base + 16;
    }
#endif
    while (len - i >= 5) i = restore(p, i, len - i);
}
#endif
