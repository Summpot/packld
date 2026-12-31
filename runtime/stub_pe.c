#include "stub_common.h"
#include "shuffle.h"

#ifdef __x86_64__
#define PK_MS_ABI __attribute__((ms_abi))
#else
#define PK_MS_ABI
#endif

typedef int(PK_MS_ABI *fn_VirtualProtect)(void *, size_t, uint32_t, uint32_t *);
typedef int(PK_MS_ABI *fn_FlushInstructionCache)(void *, const void *, size_t);
typedef void *(PK_MS_ABI *fn_VirtualAlloc)(void *, size_t, uint32_t, uint32_t);
typedef int(PK_MS_ABI *fn_VirtualFree)(void *, size_t, uint32_t);

typedef uint32_t(PK_MS_ABI *fn_ThreadProc)(void *);
typedef void *(PK_MS_ABI *fn_CreateThread)(void *, size_t, fn_ThreadProc, void *, uint32_t, uint32_t *);
typedef uint32_t(PK_MS_ABI *fn_WaitForSingleObject)(void *, uint32_t);
typedef int(PK_MS_ABI *fn_CloseHandle)(void *);
typedef int(PK_MS_ABI *fn_GetProcessAffinityMask)(void *, uintptr_t *, uintptr_t *);

typedef struct {
    volatile uint32_t state;
    uint32_t trim_len;
    fn_VirtualProtect virtual_protect;
    fn_FlushInstructionCache flush_icache;
    int(PK_MS_ABI *virtual_unlock)(void *, size_t);
    fn_VirtualAlloc virtual_alloc;
    fn_VirtualFree virtual_free;
    fn_CreateThread create_thread;
    fn_WaitForSingleObject wait;
    fn_CloseHandle close_handle;
    fn_GetProcessAffinityMask affinity;
    void *iat_end;
} PkMeta;

#define MEM_COMMIT_RESERVE 0x3000u
#define MEM_RELEASE 0x8000u
#define PAGE_READONLY 0x02u
#define PAGE_READWRITE 0x04u
#define PAGE_EXECUTE_READ 0x20u

#define PK_MAX_JOBS 8u
#define CURRENT_PROCESS ((void *)(intptr_t)-1)

// Each worker walks the immutable block headers in the same order. Only
// the ticket counter is shared. Even a single large record can use every
// worker, with no index in the file or per-section counters on the stack.
typedef struct {
    PkMeta *meta;
    const PkRestoreSection *sections;
    const uint8_t *payload;
    uint8_t *base;
    const uint8_t *assets;
    uint32_t count;
    uint32_t asset_len;
    uint32_t next;
} PkQueue;

__attribute__((visibility("hidden"))) PK_ABI uint8_t *pk_scratch_buf(void *ctx, size_t len) {
    PkScratch *s = ctx;
    if (len > s->cap) {
        PkMeta *meta = s->ctx;
        if (s->buf) meta->virtual_free(s->buf, 0, MEM_RELEASE);
        size_t cap = len < (128u << 10) ? (128u << 10) : ((len + 65535u) & ~65535u);
        s->buf = meta->virtual_alloc(NULL, cap, MEM_COMMIT_RESERVE, PAGE_READWRITE);
        s->cap = s->buf ? cap : 0;
    }
    return s->buf;
}

static uint32_t PK_MS_ABI pk_worker(void *arg) {
    PkQueue *q = arg;
    PkScratch scratch = { .ctx = q->meta };
    uint32_t ticket = __atomic_fetch_add(&q->next, 1, __ATOMIC_RELAXED);
    uint32_t index = 0, section = 0;
    size_t pos = 0;
    // Larger asset blocks go first. The smaller image blocks balance
    // out the remaining work, including when helpers start late.
    while (pos < q->asset_len || section < q->count) {
        const uint8_t *src;
        uint8_t *out;
        size_t stored, raw;
        PkFiltered filter;
        if (pos < q->asset_len) {
            if (q->asset_len - pos < 24) __builtin_trap();
            const uint8_t *record = q->assets + pos;
            uint64_t info = pk_u64(record + 8);
            stored = pk_u64(record + 16);
            if ((info & (UINT64_C(1) << 62)) || stored > q->asset_len - pos - 24)
                __builtin_trap();
            raw = info & ~(UINT64_C(1) << 63);
            out = (uint8_t *)(uintptr_t)pk_u64(record);
            src = record + 24;
            pos += 24 + stored;
            filter = pk_unpack_shuffled;
        } else {
            const PkRestoreSection *s = &q->sections[section++];
            src = q->payload + s->payload_off;
            out = q->base + s->target_rva + s->native_prefix;
            raw = s->raw_size;
            stored = s->payload_size;
            filter = pk_unbcj;
        }
        while (stored) {
            PkBlock block = pk_read_block(src, stored, raw);
            if (index++ == ticket) {
                pk_unpack_block(out, src, block, filter, &scratch);
                ticket = __atomic_fetch_add(&q->next, 1, __ATOMIC_RELAXED);
            }
            src += block.span;
            stored -= block.span;
            out += block.raw;
            raw -= block.raw;
        }
        if (raw) __builtin_trap();
    }
    if (scratch.buf) q->meta->virtual_free(scratch.buf, 0, MEM_RELEASE);
    return 0;
}

static unsigned pk_jobs(PkMeta *meta, uint32_t cap) {
    uintptr_t mask, system;
    if (cap <= 1 || cap > PK_MAX_JOBS ||
        !meta->affinity(CURRENT_PROCESS, &mask, &system) || !mask) {
        return 1;
    }
    unsigned n = 0;
    do {
        ++n;
        mask &= mask - 1;
    } while (mask && n < cap);
    return n;
}

static void pk_parallel(const PackldStubConfig *cfg, PkMeta *meta, uint8_t *base,
                        const uint8_t *payload, const PkRestoreSection *sections) {
    unsigned n = pk_jobs(meta, cfg->decode_jobs);
    // A parallel image can still start on one CPU. The entry thread must
    // drain the queue even if no helper can be started.
    PkQueue q = {
        .meta = meta,
        .sections = sections,
        .payload = payload,
        .base = base,
        .count = cfg->section_count,
        .assets = base + cfg->assets_rva,
        .asset_len = cfg->assets_len,
    };
    void *handles[PK_MAX_JOBS - 1];
    unsigned count = 0;
    for (unsigned i = 1; i < n; ++i) {
        void *h = meta->create_thread(NULL, 0, pk_worker, &q, 0, NULL);
        if (!h) break;
        handles[count++] = h;
    }
    pk_worker(&q);
    for (unsigned i = 0; i < count; ++i) {
        if (meta->wait(handles[i], UINT32_MAX) != 0) __builtin_trap();
        meta->close_handle(handles[i]);
    }
}

// Only the suffix after the loader-owned prefix belongs to the decoder.
static void pk_prepare(PkMeta *meta, uint8_t *base, const PkRestoreSection *s) {
    uint32_t old;
    if (s->final_protect == PAGE_READONLY &&
        !meta->virtual_protect(base + s->target_rva + s->native_prefix,
                               s->map_size - s->native_prefix, PAGE_READWRITE, &old))
        __builtin_trap();
}

static uint32_t pk_gap(const uint8_t **bytes, const uint8_t *end) {
    uint32_t value = 0;
    for (unsigned shift = 0;; shift += 7) {
        if (*bytes >= end) __builtin_trap();
        unsigned b = *(*bytes)++;
        if (shift == 28 && b > 15) __builtin_trap();
        value |= (b & 127u) << shift;
        if (b < 128) return value;
    }
}

static void pk_restore(const PackldStubConfig *cfg, PkMeta *meta) {
    uint8_t *base = pk_base(cfg);
    const uint8_t *payload = base + cfg->payload_rva;
    const PkRestoreSection *sections = (const PkRestoreSection *)(payload + cfg->payload_size);
    const PkRestoreSection *code = sections;
    uint32_t old;
    // Each destination is a disjoint page run in an original section.
    for (uint32_t i = 1; i < cfg->section_count; ++i)
        pk_prepare(meta, base, &sections[i]);
    if (PACKLD_PARALLEL) {
        pk_parallel(cfg, meta, base, payload, sections);
    } else {
        PkScratch scratch = { .ctx = meta };
        for (uint32_t i = 0; i < cfg->section_count; ++i) {
            const PkRestoreSection *s = &sections[i];
            pk_unpack_blocks(base + s->target_rva + s->native_prefix, s->raw_size,
                             payload + s->payload_off, s->payload_size, pk_unbcj, &scratch);
        }
        if (scratch.buf) meta->virtual_free(scratch.buf, 0, MEM_RELEASE);
    }
    for (uint32_t i = 1; i < cfg->section_count; ++i) {
        const PkRestoreSection *s = &sections[i];
        uint8_t *out = base + s->target_rva + s->native_prefix;
        if (s->filter_kind == PDATA_DELTA) {
            uint32_t predicted = 0, unwind = 0;
            uint32_t *row = (uint32_t *)out;
            for (size_t n = s->raw_size / 12; n; --n, row += 3) {
                row[0] += predicted;
                row[1] += row[0];
                predicted = (row[1] + 15u) & ~15u;
                unwind += (row[2] << 2) | (row[2] >> 30);
                row[2] = unwind;
            }
        }
    }

    uint64_t slide = (uintptr_t)base - cfg->preferred_base;
    if (slide) {
        const uint8_t *gaps = base + cfg->reloc_rva;
        const uint8_t *end = payload + meta->trim_len;
        uint32_t rva = 0;
        for (uint32_t left = cfg->reloc_count; left;) {
            uint32_t gap = pk_gap(&gaps, end), count = 1;
            if (!gap) {
                count = pk_gap(&gaps, end);
                gap = pk_gap(&gaps, end);
                if (!count || count > left) __builtin_trap();
            }
            left -= count;
            do {
                if (gap > cfg->payload_rva - 8 - rva) __builtin_trap();
                rva += gap;
                uint64_t value = pk_u64(base + rva) + slide;
                __builtin_memcpy_inline(base + rva, &value, sizeof(value));
            } while (--count);
        }
    }
    const uint32_t *span = (const uint32_t *)(sections + cfg->section_count);
    for (uint32_t i = 0; PACKLD_PARALLEL && i < cfg->seal_count; ++i, span += 2) {
        if (!meta->virtual_protect(base + span[0], span[1], PAGE_READONLY, &old))
            __builtin_trap();
    }
    // Publish code only after its data and exception table are read-only.
    for (uint32_t i = cfg->section_count; i; --i) {
        const PkRestoreSection *s = &sections[i-1];
        if (s->final_protect == PAGE_READWRITE) continue;
        size_t start = s->final_protect == PAGE_EXECUTE_READ ? 0 : s->native_prefix;
        if (!meta->virtual_protect(base + s->target_rva + start, s->map_size - start,
                                   s->final_protect, &old))
            __builtin_trap();
    }
    meta->flush_icache(CURRENT_PROCESS, base + code->target_rva, code->map_size);
    // Unlocked pages leave the working set even when VirtualUnlock reports
    // ERROR_NOT_LOCKED. The image mappings themselves remain intact.
    meta->virtual_unlock((void *)payload, meta->trim_len);
    if (PACKLD_PARALLEL && cfg->assets_len)
        meta->virtual_unlock(base + cfg->assets_rva - 8, cfg->assets_trim_len);
}

// TLS callbacks pass a module handle. The entry shim passes NULL after
// saving the original arguments, outside the loader's callback phase.
PK_MS_ABI uintptr_t packld_pe_tls(void *module) {
    (void)module;
    const PackldStubConfig *cfg = pk_cfg();
    PkMeta *meta = (PkMeta *)(pk_base(cfg) + cfg->meta_rva);

    if (__atomic_load_n(&meta->state, __ATOMIC_ACQUIRE) != 2u) {
        uint32_t expected = 0u;
        if (__atomic_compare_exchange_n(
                &meta->state, &expected, 1u, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
            pk_restore(cfg, meta);
            __atomic_store_n(&meta->state, 2u, __ATOMIC_RELEASE);
        } else {
            while (__atomic_load_n(&meta->state, __ATOMIC_ACQUIRE) != 2u) {
            }
        }
    }
    return (uintptr_t)(pk_base(cfg) + cfg->entry_rva);
}

__attribute__((section(".text.entry"), naked))
void packld_pe_entry(void) {
#ifdef __x86_64__
    __asm__ volatile(
        "push %rcx\n"
        "push %rdx\n"
        "push %r8\n"
        "push %r9\n"
        "sub $40, %rsp\n"
        "xor %ecx, %ecx\n"
        "call packld_pe_tls\n"
        "add $40, %rsp\n"
        "pop %r9\n"
        "pop %r8\n"
        "pop %rdx\n"
        "pop %rcx\n"
        "jmp *%rax\n");
#else
    __asm__ volatile(
        "stp x29, x30, [sp, #-80]!\n"
        "stp x0, x1, [sp, #16]\n"
        "stp x2, x3, [sp, #32]\n"
        "stp x4, x5, [sp, #48]\n"
        "stp x6, x7, [sp, #64]\n"
        "mov x0, xzr\n"
        "bl packld_pe_tls\n"
        "mov x16, x0\n"
        "ldp x6, x7, [sp, #64]\n"
        "ldp x4, x5, [sp, #48]\n"
        "ldp x2, x3, [sp, #32]\n"
        "ldp x0, x1, [sp, #16]\n"
        "ldp x29, x30, [sp], #80\n"
        "br x16\n");
#endif
}
