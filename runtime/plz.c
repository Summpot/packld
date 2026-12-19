// PLZ v5 (4-lane SIMD staged literals, no Order-1).
#include <stddef.h>
#include <stdint.h>
#include "early.h"

#if defined(__x86_64__) && defined(PACKLD_PLZ_PE)
#define PK_ABI __attribute__((ms_abi))
#else
#define PK_ABI
#endif

#if defined(__x86_64__)
#include <nmmintrin.h>
#elif defined(__aarch64__)
#include <arm_neon.h>
#endif

typedef unsigned char byte;
typedef struct {
    const byte *next, *end;
} Words;

typedef struct {
    uint32_t x[4], base[4], previous;
} Ans;

enum { DIRECT = 0x50, DELTA, REPEAT, POSITION, PREVIOUS };
// 1 LL + 1 ML + 4 distance (6 * 256) + 1 align4 (64) + up to 4 literal tables (4 * 512)
enum { ALIGN_TABLE = 6 * 256, LITERAL_TABLE = ALIGN_TABLE + 64, TOTAL_SLOTS = LITERAL_TABLE + 4 * 512 };
_Static_assert(TOTAL_SLOTS * 4 == 14592, "PLZ stack frame");

static inline uint32_t load32(const byte *p) {
    uint32_t v;
    __builtin_memcpy_inline(&v, p, 4);
    return v;
}

// Every slot stores the symbol, nine bits of interval offset and the frequency.
static int read_table(Words *in, uint32_t *table, unsigned slots, unsigned alphabet) {
    for (unsigned sym = 0; sym < alphabet; ++sym) {
        if (in->next == in->end) return 0;
        unsigned freq = *in->next++;
        if (freq >= 192) {
            sym += 1 + (freq & 15);
            if (sym >= alphabet) return 0;
            freq = 1 + ((freq >> 4) & 3);
        } else if (freq > 130) {
            sym += freq - 130;
            continue;
        } else if (freq >= 128) {
            if (in->next == in->end) return 0;
            freq = ((freq & 127) << 8) | *in->next++;
            if (freq < 128) return 0;
        }
        if (freq > slots) return 0;
        slots -= freq;
        unsigned slot = (freq << 17) | sym;
        for (unsigned j = freq; j; --j, slot += 256) *table++ = slot;
        if (!slots) return 1;
    }
    return 0;
}

// The 16-byte state trailer is readable lookahead. The logical end is
// checked once per group, and again before consuming the next stream.
static inline byte symbol(Words *in, uint32_t *state, const uint32_t *table, unsigned log) {
    unsigned mask = (1u << log) - 1;
    uint32_t x = *state, slot = table[x & mask];
    x = (slot >> 17) * (x >> log) + ((slot >> 8) & mask);
    uint16_t low;
    __builtin_memcpy_inline(&low, in->next, 2);
    unsigned refill = x < 65536;
    in->next += 2 * refill;
    *state = refill ? (x << 16) | low : x;
    return (byte)slot;
}

#if defined(__x86_64__) || defined(__aarch64__)
static const uint8_t pk_refill[16][8] = {
#define PLZ_ROW(a, b, c, d, e, f, g, h) {a, b, c, d, e, f, g, h},
#include "plz_refill.h"
#undef PLZ_ROW
};
#endif

#if defined(__x86_64__)
static inline int fast_literals(void) {
    unsigned a, b, c, d;
    __asm__("cpuid" : "=a"(a), "=b"(b), "=c"(c), "=d"(d) : "a"(1), "c"(0));
    const unsigned required = (1u << 9) | (1u << 19) | (1u << 23);
    return (c & required) == required;
}

static __attribute__((noinline, target("ssse3,sse4.1,popcnt"))) PK_ABI const byte *
pk_plz_literals_simd(Ans *a, const uint32_t *table, const byte *next, const byte *end,
                     byte *out, unsigned groups) {
    __m128i v_x = _mm_loadu_si128((const __m128i *)a->x);
    __m128i v_base = _mm_loadu_si128((const __m128i *)a->base);
    __m128i v_ctx = v_base;
    __m128i v_prev = _mm_set1_epi32((int)a->previous);
    __m128i mask511 = _mm_set1_epi32(511);
    __m128i zero = _mm_setzero_si128();
    __m128i pack4 = _mm_setr_epi8(0, 4, 8, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);

    do {
        if (next > end) return NULL;
        __m128i v_idx = _mm_or_si128(_mm_and_si128(v_x, mask511), v_ctx);
        v_x = _mm_srli_epi32(v_x, 9);
        unsigned i0 = (unsigned)_mm_extract_epi16(v_idx, 0);
        unsigned i1 = (unsigned)_mm_extract_epi16(v_idx, 2);
        unsigned i2 = (unsigned)_mm_extract_epi16(v_idx, 4);
        unsigned i3 = (unsigned)_mm_extract_epi16(v_idx, 6);
        __m128i s01 = _mm_insert_epi32(_mm_cvtsi32_si128((int)table[i0]), (int)table[i1], 1);
        __m128i s23 = _mm_insert_epi32(_mm_cvtsi32_si128((int)table[i2]), (int)table[i3], 1);
        __m128i v_slot = _mm_unpacklo_epi64(s01, s23);
        __m128i v_freq = _mm_srli_epi32(v_slot, 17);
        __m128i v_off = _mm_and_si128(_mm_srli_epi32(v_slot, 8), mask511);
        v_x = _mm_add_epi32(_mm_mullo_epi32(v_freq, v_x), v_off);

        __m128i v_need = _mm_cmpeq_epi32(_mm_srli_epi32(v_x, 16), zero);
        unsigned m = (unsigned)_mm_movemask_ps(_mm_castsi128_ps(v_need));
        uint64_t raw8, shuf8;
        __builtin_memcpy_inline(&raw8, next, 8);
        __builtin_memcpy_inline(&shuf8, pk_refill[m], 8);
        next += 2u * (unsigned)__builtin_popcount(m);
        __m128i v_low = _mm_cvtepu16_epi32(
            _mm_shuffle_epi8(_mm_cvtsi64_si128((long long)raw8),
                             _mm_cvtsi64_si128((long long)shuf8)));
        v_x = _mm_or_si128(_mm_blendv_epi8(v_x, _mm_slli_epi32(v_x, 16), v_need), v_low);
        v_ctx = _mm_or_si128(_mm_and_si128(_mm_slli_epi32(v_slot, 3), v_prev), v_base);

        uint32_t four = (uint32_t)_mm_cvtsi128_si32(_mm_shuffle_epi8(v_slot, pack4));
        __builtin_memcpy_inline(out, &four, 4);
        out += 4;
    } while (--groups);

    _mm_storeu_si128((__m128i *)a->x, v_x);
    return next;
}
#elif defined(__aarch64__)
static inline int fast_literals(void) { return 1; }

static __attribute__((noinline)) const byte *
pk_plz_literals_simd(Ans *a, const uint32_t *table, const byte *next, const byte *end,
                     byte *out, unsigned groups) {
    uint32x4_t v_x = vld1q_u32(a->x);
    uint32x4_t v_base = vld1q_u32(a->base);
    uint32x4_t v_ctx = v_base;
    uint32x4_t v_prev = vdupq_n_u32(a->previous);
    uint32x4_t mask511 = vdupq_n_u32(511);
    const uint32_t w_init[4] = {1, 2, 4, 8};
    uint32x4_t weights = vld1q_u32(w_init);
    const uint8_t p_init[8] = {0, 4, 8, 12, 128, 128, 128, 128};
    uint8x8_t pack4 = vld1_u8(p_init);

    do {
        if (next > end) return NULL;
        uint32x4_t v_idx = vorrq_u32(vandq_u32(v_x, mask511), v_ctx);
        v_x = vshrq_n_u32(v_x, 9);
        uint32x4_t v_slot = vdupq_n_u32(table[vgetq_lane_u32(v_idx, 0)]);
        v_slot = vsetq_lane_u32(table[vgetq_lane_u32(v_idx, 1)], v_slot, 1);
        v_slot = vsetq_lane_u32(table[vgetq_lane_u32(v_idx, 2)], v_slot, 2);
        v_slot = vsetq_lane_u32(table[vgetq_lane_u32(v_idx, 3)], v_slot, 3);
        uint32x4_t v_freq = vshrq_n_u32(v_slot, 17);
        uint32x4_t v_off = vandq_u32(vshrq_n_u32(v_slot, 8), mask511);
        v_x = vmlaq_u32(v_off, v_x, v_freq);

        uint32x4_t v_need = vceqzq_u32(vshrq_n_u32(v_x, 16));
        uint32_t m = vaddvq_u32(vandq_u32(v_need, weights));
        uint64_t raw8;
        __builtin_memcpy_inline(&raw8, next, 8);
        next += 2u * (unsigned)__builtin_popcount(m);
        uint8x16_t v_in = vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(raw8), vdup_n_u64(0)));
        uint8x8_t v_shuf = vld1_u8(pk_refill[m]);
        uint32x4_t v_low = vmovl_u16(vreinterpret_u16_u8(vqtbl1_u8(v_in, v_shuf)));
        v_x = vorrq_u32(vbslq_u32(v_need, vshlq_n_u32(v_x, 16), v_x), v_low);
        v_ctx = vorrq_u32(vandq_u32(vshlq_n_u32(v_slot, 3), v_prev), v_base);

        uint8x8_t v_b = vqtbl1_u8(vreinterpretq_u8_u32(v_slot), pack4);
        uint32_t four = vget_lane_u32(vreinterpret_u32_u8(v_b), 0);
        __builtin_memcpy_inline(out, &four, 4);
        out += 4;
    } while (--groups);

    vst1q_u32(a->x, v_x);
    return next;
}
#else
#define fast_literals() 0
#endif

// The scalar tail also handles complete streams on pre-SSE4.1 CPUs.
static int literals(Ans *a, const uint32_t *table, Words *in, byte *out, unsigned count) {
    unsigned i = 0;
#if defined(__x86_64__) || defined(__aarch64__)
    if (count >= 4 && fast_literals()) {
        in->next = pk_plz_literals_simd(a, table, in->next, in->end, out, count / 4);
        if (!in->next || in->next > in->end) return 0;
        i = count & ~3u;
    }
#endif
    for (; i < count; ++i) {
        unsigned lane = i & 3, ctx = a->base[lane];
        if (i >= 4) ctx |= (out[i - 4] << 3) & a->previous;
        out[i] = symbol(in, &a->x[lane], table + ctx, 9);
        if (in->next > in->end) return 0;
    }
    return 1;
}

static inline unsigned take(uint64_t *data, uint32_t *bit, unsigned width) {
    unsigned base = 1u << width;
    unsigned value = (unsigned)*data & (base - 1);
    *data >>= width;
    *bit += width;
    return value + base;
}

// A full vector may only overwrite the gap before unread literals.
// Short matches double their initialized history up to a vector width.
static inline void match_copy(byte *p, unsigned d, size_t len, size_t gap) {
    while (gap >= 16) {
        byte chunk[16];
        __builtin_memcpy_inline(chunk, p - d, 16);
        __builtin_memcpy_inline(p, chunk, 16);
        unsigned n = d < 16 ? d : 16;
        if (len <= n) return;
        p += n;
        len -= n;
        gap -= n;
        if (d < 16) d *= 2;
    }
    for (size_t i = 0; i < len; ++i) p[i] = (p - d)[i];
}

static int read_models(Words *in, uint32_t *table, unsigned mode, unsigned nwords) {
    unsigned model_count = mode >= POSITION ? 11 : 8;
    for (unsigned i = 0; i < model_count; ++i) {
        unsigned alphabet = i == 0 ? 33 + nwords : i == 1 ? 80 : i < 6 ? 42 : i == 6 ? 16 : 256;
        unsigned slots = i == 6 ? 64 : i >= 7 ? 512 : 256;
        if (!read_table(in, table, slots, alphabet)) return 0;
        table += slots;
    }
    return 1;
}

#ifdef PACKLD_PLZ_PE
// Probe each 4 KiB guard page before using the 14,592-byte model area.
// The freestanding PE decoder cannot depend on compiler-rt stack probes.
#ifdef __ELF__
#define PK_HIDDEN __attribute__((visibility("hidden")))
#else
#define PK_HIDDEN
#endif

PK_HIDDEN __attribute__((noinline))
PK_ABI int pk_plz_decode(byte *out, size_t size, const byte *src, size_t len,
                         uint32_t *tables);

__attribute__((naked))
PK_ABI int packld_decode_v1(byte *out, size_t size, const byte *src, size_t len) {
#ifdef __x86_64__
    // 3 * 4096 + 2360 = 14648; +8 return address = 14656 (16-byte aligned).
    // [rsp..rsp+31]: Win64 shadow space, [rsp+32]: arg5 (tables = rsp+48).
    __asm__ volatile(
        "movl $3, %%eax\n"
        "1:\n"
        "subq $4096, %%rsp\n"
        "movb $0, (%%rsp)\n"
        "decl %%eax\n"
        "jne 1b\n"
        "subq $2360, %%rsp\n"
        "movb $0, (%%rsp)\n"
        "leaq 48(%%rsp), %%rax\n"
        "movq %%rax, 32(%%rsp)\n"
        "call pk_plz_decode\n"
        "addq $14648, %%rsp\n"
        "ret\n"
        ::: "memory");
#else
    // 3 * 4096 + 2304 = 14592 (16-byte aligned).
    __asm__ volatile(
        "stp x29, x30, [sp, #-16]!\n"
        "mov w6, #3\n"
        "1:\n"
        "sub sp, sp, #1, lsl #12\n"
        "str xzr, [sp]\n"
        "subs w6, w6, #1\n"
        "b.ne 1b\n"
        "sub sp, sp, #2304\n"
        "str xzr, [sp]\n"
        "mov x4, sp\n"
        "bl pk_plz_decode\n"
        "add sp, sp, #3, lsl #12\n"
        "add sp, sp, #2304\n"
        "ldp x29, x30, [sp], #16\n"
        "ret\n"
        ::: "memory");
#endif
}

PK_HIDDEN __attribute__((noinline))
PK_ABI int pk_plz_decode(byte *out, size_t size, const byte *src, size_t len,
                         uint32_t *tables) {
#else
int packld_decode_v1(byte *out, size_t size, const byte *src, size_t len) {
    uint32_t tables[TOTAL_SLOTS];
#endif
    if (!size || size > (1u << 20) || !len || len > (1u << 20)) return 0;
    unsigned mode = src[0];
    if (len == 2 && mode == REPEAT) {
        memset(out, src[1], size);
        return 1;
    }
    if (len < 28 || (mode != DIRECT && mode != DELTA &&
                     mode != POSITION && mode != PREVIOUS)) return 0;
    uint32_t nlit = load32(src + 5);
    unsigned nwords = nlit >> 24;
    nlit &= 0xffffff;
    unsigned tokens = load32(src + 8) >> 8;
    if (!tokens || (tokens - 1) * 2 > size || nlit > size || nwords > 223) return 0;
    const byte *dict = src + 12;
    Words in = {dict, src + len - 16};
    size_t prefix = 2 * nwords;
    if (prefix > len - 28) return 0;
    in.next += prefix;
    if (!read_models(&in, tables, mode, nwords)) return 0;
    const byte *extras = in.next;
    uint32_t nbits = load32(src + 1);
    size_t bytes = ((size_t)nbits + 7) / 8;
    if (bytes > (size_t)(in.end - in.next)) return 0;
    if (nbits % 8 && (in.next[bytes - 1] >> (nbits % 8))) return 0;
    in.next += bytes;
    if ((in.end - in.next) % 2) return 0;

    Ans a;
    for (unsigned i = 0; i < 4; ++i) {
        a.x[i] = load32(in.end + 4 * i);
        if (a.x[i] < 65536) return 0;
        a.base[i] = mode == POSITION ? 512 * i : 0;
    }
    a.previous = mode == PREVIOUS ? 1536 : 0;
    size_t lit = size - nlit;
    if (!literals(&a, tables + LITERAL_TABLE, &in, out + lit, nlit)) return 0;

    unsigned delta = mode == DELTA;
    uint32_t bit = 0;
    // pos <= lit <= size. Copying a literal advances both cursors.
    // A match consumes only the gap and cannot damage unread literals.
    size_t pos = 0;
    unsigned r0 = 1, r1 = 4, r2 = 8, r3 = 16;
    unsigned phrase = 0;
    while (pos < size) {
        unsigned l = phrase, m = 0, code = 0, low = 0;
        if (!phrase) {
            if (!tokens) return 0;
            l = symbol(&in, &a.x[0], tables, 8);
            if (l < 33) {
                m = symbol(&in, &a.x[1], tables + 256, 8);
                unsigned dc = 2 + 2 * (m < 2) + (l == 0);
                code = symbol(&in, &a.x[2], tables + dc * 256, 8);
                if (code >= 11) low = symbol(&in, &a.x[1], tables + ALIGN_TABLE, 6);
            }
            if (in.next > in.end) return 0;
            --tokens;
        }
        if (l >= 33) {
            if (l - 33 >= nwords) return 0;
            uint16_t item;
            __builtin_memcpy_inline(&item, dict + (l - 33) * 2, 2);
            phrase = item >> 15 ? 0 : l + 1;
            l = item & 15;
            m = (item >> 4) & 63;
            code = (item >> 10) & 31;
            if (code >= 11) return 0;
        }
        uint64_t data;
        __builtin_memcpy_inline(&data, extras + bit / 8, 8);
        data >>= bit % 8;
        size_t count = l < 16 ? l : take(&data, &bit, l - 12);
        size_t match = m < 64 ? m : take(&data, &bit, m - 60);
        unsigned distance;
        if (code < 4) {
            distance = code == 0 ? r0 : code == 1 ? r1 : code == 2 ? r2 : r3;
        } else {
            unsigned slot = code >= 11 ? code - 10 : code - 3;
            distance = slot;
            if (slot >= 4) {
                unsigned width = slot / 2 - 1;
                distance = ((1 + (slot & 1)) << width) + take(&data, &bit, width);
            }
            if (code >= 11) distance = (distance << 4) | low;
        }
        if (bit > nbits || count > size - lit) return 0;
        if (!delta && count <= 16 && lit - pos >= 16 && size - lit >= 16) {
            __builtin_memcpy_inline(out + pos, out + lit, 16);
        } else if (delta && count == 1) {
            unsigned value = out[lit];
            if (pos >= r0) value += out[pos - r0];
            out[pos] = (byte)value;
        } else if (delta || pos != lit) {
            for (size_t j = 0; j < count; ++j) {
                unsigned value = out[lit + j];
                if (delta && pos + j >= r0) value += out[pos + j - r0];
                out[pos + j] = (byte)value;
            }
        }
        pos += count;
        lit += count;
        if (pos == size) {
            if (m || code) return 0;
            continue;
        }
        match += 2;
        if (distance > pos || match > lit - pos) return 0;
        r3 = code > 2 ? r2 : r3;
        r2 = code > 1 ? r1 : r2;
        r1 = code > 0 ? r0 : r1;
        r0 = distance;
        match_copy(out + pos, distance, match, lit - pos);
        pos += match;
    }
    return !tokens && !phrase && lit == size && bit == nbits && in.next == in.end &&
           a.x[0] == 65536 && a.x[1] == 65536 && a.x[2] == 65536 && a.x[3] == 65536;
}
