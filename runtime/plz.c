// PLZ v5. Lane one carries match lengths and alignments, leaving lane
// three independent for inline Order-1 literals.
#include <stddef.h>
#include <stdint.h>
#include "early.h"
#ifdef PACKLD_PLZ_LAZY
#include "plz_shared.h"
#endif

#ifdef PACKLD_PLZ_DIRECT
#define PLZ_FULL 0
#else
#define PLZ_FULL 1
#endif
#ifdef __x86_64__
#define PLZ_ABI __attribute__((sysv_abi))
#else
#define PLZ_ABI
#endif

typedef unsigned char byte;
typedef struct {
    const byte *next, *end;
} Words;

typedef struct {
    uint32_t x[4], base[4], previous;
#if defined(PACKLD_PLZ_ASM) && defined(__x86_64__)
    uint32_t tokens;
    const byte *extras, *src;
    byte *history_base;
#ifdef PACKLD_PLZ_LAZY
    const byte *map;
#endif
#endif
} Ans;

enum { DIRECT = 0x50, DELTA, REPEAT, POSITION, PREVIOUS, ORDER1, BATCH = 128 };
enum { ALIGN_TABLE = 9 * 256, LITERAL_TABLE = ALIGN_TABLE + 64, ESCAPE_TABLE = LITERAL_TABLE + 16 * 256 };
_Static_assert((ESCAPE_TABLE + 512) * 4 == 27904, "PLZ stack frame");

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

#ifdef PACKLD_PLZ_ASM
PLZ_ABI const byte *pk_plz_literals(Ans *, const uint32_t *, const byte *, const byte *, byte *, unsigned);
#ifdef __x86_64__
_Static_assert(offsetof(Ans, tokens) == 36 && offsetof(Ans, history_base) == 56, "PLZ sequence ABI");
PLZ_ABI int pk_plz_run(const Ans *, const uint32_t *, const Words *, byte *, byte *, byte *);
#else
const byte *pk_plz_sequences(Ans *, const uint32_t *, const byte *, const byte *, byte *, unsigned, unsigned);
#endif
#endif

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

#if defined(__x86_64__) && defined(PACKLD_PLZ_ASM)
static inline int fast_literals(void) {
    unsigned a, b, c, d;
    __asm__("cpuid" : "=a"(a), "=b"(b), "=c"(c), "=d"(d) : "a"(1), "c"(0));
    const unsigned required = (1u << 9) | (1u << 19) | (1u << 23);
    return (c & required) == required;
}
#elif defined(PACKLD_PLZ_ASM)
#define fast_literals() 1
#else
#define fast_literals() 0
#endif

// The scalar tail also handles complete streams on pre-SSE4.1 CPUs.
static int literals(Ans *a, const uint32_t *table, Words *in, byte *out, unsigned count) {
    unsigned i = 0;
#ifdef PACKLD_PLZ_ASM
    if (count >= 4 && fast_literals()) {
        in->next = pk_plz_literals(a, table, in->next, in->end, out, count / 4);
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

#if !defined(PACKLD_PLZ_ASM) || !defined(__x86_64__)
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
#endif

static int read_models(Words *in, uint32_t *table, unsigned mode, unsigned nwords) {
    unsigned order = mode == ORDER1;
    unsigned model_count = order ? 27 : mode >= POSITION ? 14 : 11;
    for (unsigned i = 0; i < model_count; ++i) {
        unsigned alphabet = i < 4 ? 33 + nwords : i == 4 ? 80 : i < 9 ? 42 : i == 9 ? 16 : 256;
        unsigned slots = i == 9 ? 64 : i >= 10 && (!order || i == 26) ? 512 : 256;
        if (!read_table(in, table, slots, alphabet)) return 0;
        table += slots;
    }

    return 1;
}

#ifdef PACKLD_PLZ_LAZY
_Static_assert(sizeof(((PkPlzModel *)0)->slots) == (ESCAPE_TABLE + 512) * 4, "shared PLZ layout");

int pk_plz_prepare(PkPlzModel *model, const byte *src, size_t len) {
    if (len < 256) return 0;
    model->map = src;
    Words in = {src + 256, src + len};
    return read_models(&in, model->slots, ORDER1, 0) && in.next == in.end;
}

static int decode(byte *, size_t, const byte *, size_t, uint32_t *, size_t, const PkPlzModel *);

int pk_plz_shared(byte *out, size_t size, const byte *src, size_t len,
                  size_t history, const PkPlzModel *model) {
    return decode(out, size, src, len, NULL, history, model);
}
#endif

#if defined(PACKLD_PLZ_PE) || defined(PACKLD_PLZ_LAZY)
// The PE assembly wrapper probes the guard pages for the model tables.
PLZ_ABI int pk_plz_history(byte *, size_t, const byte *, size_t, size_t);

int packld_decode_v1(byte *out, size_t size, const byte *src, size_t len) {
    return pk_plz_history(out, size, src, len, 0);
}
#endif

#ifdef PACKLD_PLZ_PE
PLZ_ABI int pk_plz_decode(byte *out, size_t size, const byte *src, size_t len,
                          uint32_t *tables, size_t history) {
#elif defined(PACKLD_PLZ_LAZY)
int pk_plz_history(byte *out, size_t size, const byte *src, size_t len, size_t history) {
#else
int packld_decode_v1(byte *out, size_t size, const byte *src, size_t len) {
    const size_t history = 0;
#endif
#ifndef PACKLD_PLZ_PE
    uint32_t tables[ESCAPE_TABLE + 512];
#endif
#ifdef PACKLD_PLZ_LAZY
    return decode(out, size, src, len, tables, history, NULL);
}

static int decode(byte *out, size_t size, const byte *src, size_t len,
                  uint32_t *local, size_t history, const PkPlzModel *shared) {
    if (shared && (!len || src[0] != ORDER1)) return 0;
    const uint32_t *tables = shared ? shared->slots : local;
#endif
    if (!size || size > (1u << 20) || !len || len > (1u << 20)) return 0;
    unsigned mode = src[0];
    if (len == 2 && src[0] == REPEAT) {
        memset(out + history, src[1], size);
        return 1;
    }
    if (len < 28 || (mode != DIRECT && !(PLZ_FULL && mode == DELTA) &&
                     mode != POSITION && mode != PREVIOUS && mode != ORDER1)) return 0;
    uint32_t nlit = load32(src + 5);
    unsigned nwords = PLZ_FULL ? nlit >> 24 : 0;
    if (PLZ_FULL) nlit &= 0xffffff;
    unsigned tokens = load32(src + 8) >> 8;
    unsigned order = mode == ORDER1;
    if (!tokens || (tokens - 1) * 2 > size || nlit > size || nwords > 223 ||
        (order && nwords)) return 0;
    const byte *dict = src + 12;
    Words in = {dict, src + len - 16};
#ifdef PACKLD_PLZ_LAZY
    if (shared) {
        dict = shared->map;
    } else {
#else
    {
        uint32_t *local = tables;
#endif
        size_t prefix = 2 * nwords + order * 256;
        if (prefix > len - 28) return 0;
        in.next += prefix;
        if (!read_models(&in, local, mode, nwords)) return 0;
    }
    const byte *extras = in.next;
    uint32_t nbits = load32(src + 1);
    size_t bytes = ((size_t)nbits + 7) / 8;
    if (bytes > (size_t)(in.end - in.next)) return 0;
    if (nbits % 8 && (in.next[bytes - 1] >> (nbits % 8))) return 0;
    in.next += bytes;
    if ((in.end - in.next) % 2) return 0;

    Ans a;
    for (unsigned i = 0; i < 4; ++i) {
        a.x[i] = load32(in.end + 4*i);
        if (a.x[i] < 65536) return 0;
        a.base[i] = mode == POSITION ? 512*i : 0;
    }
    a.previous = mode == PREVIOUS ? 1536 : 0;
    size += history;
    size_t lit = size - nlit;
    if (!order && !literals(&a, tables + LITERAL_TABLE, &in, out + lit, nlit)) return 0;

#if defined(PACKLD_PLZ_ASM) && defined(__x86_64__)
    a.tokens = tokens;
    a.extras = extras;
    a.src = src;
    a.history_base = out;
#ifdef PACKLD_PLZ_LAZY
    a.map = order ? dict : NULL;
#endif
    return pk_plz_run(&a, tables, &in, out + history, out + lit, out + size);
#else
    unsigned delta = PLZ_FULL && mode == DELTA;
    uint32_t bit = 0;
    // pos <= lit <= size. Copying a literal advances both cursors.
    // A match consumes only the gap and cannot damage unread literals.
    size_t pos = history;
    unsigned r0 = 1, r1 = 4, r2 = 8, r3 = 16;
    unsigned phrase = 0;
#if defined(PACKLD_PLZ_ASM) && defined(__aarch64__)
    byte batch[BATCH * 4];
    unsigned used = 0, available = 0;
#endif
    while (pos < size) {
        unsigned l = phrase, m = 0, code = 0, low = 0;
        if (!phrase) {
            if (!tokens) return 0;
            unsigned row = order ? (dict[pos ? out[pos - 1] : 0] >> 4) & 3 : 0;
#if defined(PACKLD_PLZ_ASM) && defined(__aarch64__)
            if (used == available) {
                unsigned n = order ? 1 : tokens < BATCH ? tokens : BATCH;
                in.next = pk_plz_sequences(&a, tables, in.next, in.end, batch, n, row);
                if (!in.next || in.next > in.end) return 0;
                available = 4*n;
                used = 0;
            }
            l = batch[used++];
            m = batch[used++];
            code = batch[used++];
            low = batch[used++];
#else
            l = symbol(&in, &a.x[0], tables + row * 256, 8);
            if (l < 33) {
                m = symbol(&in, &a.x[1], tables + 4 * 256, 8);
                unsigned dc = 5 + 2 * (m < 2) + (l == 0);
                code = symbol(&in, &a.x[2], tables + dc * 256, 8);
                if (code >= 11) low = symbol(&in, &a.x[1], tables + ALIGN_TABLE, 6);
            }
            if (in.next > in.end) return 0;
#endif
            --tokens;
        }
        if (PLZ_FULL && l >= 33) {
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
        if (order) {
            for (size_t j = pos; j < pos + count; ++j) {
                unsigned ctx = dict[j ? out[j - 1] : 0] & 15;
                byte b = symbol(&in, &a.x[3], tables + LITERAL_TABLE + ctx * 256, 8);
                if (b == 255) b = symbol(&in, &a.x[3], tables + ESCAPE_TABLE, 9);
                if (in.next > in.end) return 0;
                out[j] = b;
            }
        } else if (!delta && count <= 16 && lit - pos >= 16 && size - lit >= 16) {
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
#endif
}
