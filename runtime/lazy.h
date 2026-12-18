#pragma once
#include "plz_shared.h"

// Logical chunk zero and the physical entry chunk trade places. The low
// bit of an eight-byte aligned offset marks a standalone PLZ record.
#define PK_CHUNK 32768u
#define PK_DICTIONARY (2 * PK_CHUNK)
#define PK_HEAD (PK_CHUNK + PK_DICTIONARY)
typedef struct {
    uint32_t offset, reloc;
} PkChunkIndex;
typedef struct {
    uint32_t raw, entry, count, prefetch, tables, dictionary;
    PkChunkIndex index[];
} PkChunks;

#ifdef PACKLD_PLZ_PE
// Bit 0 requests the legacy full sweep, bit 1 a priority background
// pass. Higher bits count logical IDs after the hot prefix length.
typedef struct {
    uint32_t hot, ids[];
} PkPriority;

static const PkPriority *pk_priority(const PkChunks *c) {
    return (const PkPriority *)(c->index + c->count + 1);
}
#endif

typedef struct {
    size_t length;
    PkPlzModel model;
    uint8_t bytes[PK_HEAD];
#ifdef PACKLD_PLZ_PE
    const PkChunks *chunks;
    uint8_t *code;
    const uint16_t *slots;
    uint64_t slide;
#endif
} PkHistory;

static inline uint32_t pk_swap(const PkChunks *c, uint32_t i) {
    return !i ? c->entry : i == c->entry ? 0 : i;
}

static inline size_t pk_chunk_offset(const PkChunks *c, uint32_t i) {
    return (size_t)pk_swap(c, i) * PK_CHUNK;
}

static inline size_t pk_chunk_len(const PkChunks *c, uint32_t i) {
    size_t n = c->raw - pk_chunk_offset(c, i);
    return n < PK_CHUNK ? n : PK_CHUNK;
}

static inline uint32_t pk_record(const PkChunks *c, uint32_t i) {
    return c->index[i].offset & ~1u;
}

void pk_unbcj_at(uint8_t *, size_t, uint32_t);

static void pk_decode_record(uint8_t *out, size_t len, size_t history,
                             const uint8_t *src, size_t span,
                             const PkPlzModel *model, uint32_t bias) {
    PkBlock b = pk_read_block(src, span, len);
    if (b.span != span || b.raw != len) __builtin_trap();
    if (b.stored == len) {
        memcpy(out, src + 8, len);
        return;
    }
    int ok = model ? pk_plz_shared(out - history, len, src + 8, b.stored, history, model)
                   : pk_plz_history(out - history, len, src + 8, b.stored, history);
    if (!ok) __builtin_trap();
    if (b.filtered) pk_unbcj_at(out, len, bias);
}

// Right-align the actual (possibly short) history immediately before output.
// PLZ starts both its output and literal cursors at or above out, and inverse
// BCJ receives only [out, out + len). The prefix survives every decode.
static void pk_prepare_scratch(uint8_t *scratch, const PkHistory *h) {
    uint8_t *out = scratch + PK_HEAD;
    memcpy(out - h->length, h->bytes, h->length);
}

static void pk_decode_chunk_prepared(const PkChunks *c, uint32_t i, uint8_t *out, size_t len,
                                     const PkHistory *h) {
    size_t off = pk_record(c, i);
    pk_decode_record(out, len, h->length, (const uint8_t *)c + off,
                     pk_record(c, i+1) - off, c->index[i].offset & 1 ? NULL : &h->model,
                     pk_chunk_offset(c, i));
}

// History is constructed before publishing any cold page. It contains the
// unrelocated entry bytes followed by the trained code dictionary.
static void pk_init_history(const PkChunks *c, size_t raw, size_t len, PkHistory *h) {
    if (len < sizeof(*c) || c->raw != raw || raw <= PK_CHUNK ||
        c->count != (raw + PK_CHUNK - 1) / PK_CHUNK || c->entry >= c->count ||
        c->dictionary > PK_DICTIONARY)
        __builtin_trap();
    size_t index = sizeof(*c) + (c->count + 1) * sizeof(PkChunkIndex);
#ifdef PACKLD_PLZ_PE
    uint32_t count = c->prefetch >> 2;
    if (count) {
        index += 8 * (1 + count / 2);
        const PkPriority *p = pk_priority(c);
        if (count >= c->count || index > len || p->hot > count) __builtin_trap();
        for (uint32_t i = 0; i < count; ++i)
            if (!p->ids[i] || p->ids[i] >= c->count) __builtin_trap();
    }
#else
    if (c->prefetch > 1) __builtin_trap();
#endif
    size_t dict = index + ((c->tables + (size_t)7) & ~(size_t)7);
    if (dict > len || pk_record(c, 0) < dict ||
        c->index[c->count].offset != len || c->index[0].reloc)
        __builtin_trap();
    for (uint32_t i = 0; i < c->count; ++i)
        if ((c->index[i].offset & 6) || pk_record(c, i) >= pk_record(c, i+1) ||
            (!(c->index[i].offset & 1) && !c->tables) ||
            c->index[i].reloc > c->index[i+1].reloc) __builtin_trap();
    const uint8_t *base = (const uint8_t *)c;
    if (c->tables && !pk_plz_prepare(&h->model, base + index, c->tables)) __builtin_trap();
    size_t entry = pk_chunk_len(c, 0);
    h->length = 0;
    pk_decode_chunk_prepared(c, 0, h->bytes, entry, h);
    h->length = entry + c->dictionary;
    size_t span = pk_record(c, 0) - dict;
    if (c->dictionary) {
        if (!c->tables || span < 8 || base[dict+3] & 128) __builtin_trap();
        pk_decode_record(h->bytes + entry, c->dictionary, entry, base + dict,
                         span, &h->model, 0);
    } else if (span) {
        __builtin_trap();
    }
}

// The winner publishes RX pages before the release store. A waiter can
// arrive after publication if the OS has already queued its fault. Only
// wait on the same chunk. Keep the VEH and signal paths free of scheduler
// calls, including when the winner is in the middle of publishing RX.
static int pk_claim(uint8_t *state) {
    uint8_t expected = 0;
    if (__atomic_compare_exchange_n(state, &expected, 1, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
        return 1;
    while (__atomic_load_n(state, __ATOMIC_ACQUIRE) != 2) {
#ifdef __x86_64__
        __asm__ volatile("pause");
#else
        __asm__ volatile("yield");
#endif
    }
    return 0;
}
