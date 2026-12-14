// Inverse of src/image/blocks.rs. All positions are local to this block.
#include <stdint.h>
#include <stddef.h>

#ifdef __x86_64__
#include <emmintrin.h>

static inline uint64_t calls(const uint8_t *p) {
    __m128i bytes = _mm_loadu_si128((const __m128i *)p);
    return (unsigned)_mm_movemask_epi8(_mm_cmpeq_epi8(bytes, _mm_set1_epi8((char)0xe8)));
}

static inline void restore_call(uint8_t *p, size_t next) {
    uint32_t v;
    __builtin_memcpy_inline(&v, p + next - 4, 4);
    uint32_t rel = v - (uint32_t)next;
    uint32_t signed25 = (uint32_t)((int32_t)(rel << 7) >> 7);
    v = v + 0x01000000u < 0x02000000u ? signed25 : v;
    __builtin_memcpy_inline(p + next - 4, &v, 4);
}

void pk_unbcj(uint8_t *p, size_t len) {
    size_t i = 0;
    // SSE2 is baseline on x86-64. Leave room for a complete operand even
    // when the last byte of the 64-byte group is a candidate.
    while (len - i >= 68) {
        uint64_t hits = calls(p + i) | (calls(p + i + 16) << 16)
                      | (calls(p + i + 32) << 32) | (calls(p + i + 48) << 48);
        size_t end = i + 64;
        while (hits) {
            unsigned bit = (unsigned)__builtin_ctzll(hits);
            // Operands may contain E8. Skip the entire window, including
            // any bytes that fall in the next group, even on a non-match.
            hits &= ~(UINT64_C(31) << bit);
            size_t next = i + bit + 5;
            restore_call(p, next);
            if (next > end) end = next;
        }
        i = end;
    }
    while (len - i >= 5) {
        if (p[i] == 0xe8) {
            i += 5;
            restore_call(p, i);
        } else {
            ++i;
        }
    }
}
#elif defined(__aarch64__)
void pk_unbcj(uint8_t *p, size_t len) {
    for (size_t i = 0; i < len / 4; ++i) {
        uint32_t v;
        __builtin_memcpy_inline(&v, p + 4 * i, 4);
        if ((v >> 26) == 0x25u) {
            v = 0x94000000u | ((v - (uint32_t)i) & 0x03ffffffu);
            __builtin_memcpy_inline(p + 4 * i, &v, 4);
        }
    }
}
#endif
