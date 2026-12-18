#include "stub_common.h"
#include "shuffle.h"

#ifdef __x86_64__
#define PK_MS_ABI __attribute__((ms_abi))
#else
#define PK_MS_ABI
#endif

typedef int(PK_MS_ABI *fn_VirtualProtect)(void *, size_t, uint32_t, uint32_t *);
typedef int(PK_MS_ABI *fn_FlushInstructionCache)(void *, const void *, size_t);

typedef uint32_t(PK_MS_ABI *fn_ThreadProc)(void *);
typedef void *(PK_MS_ABI *fn_CreateThread)(void *, size_t, fn_ThreadProc, void *, uint32_t, uint32_t *);
typedef uint32_t(PK_MS_ABI *fn_WaitForSingleObject)(void *, uint32_t);
typedef int(PK_MS_ABI *fn_CloseHandle)(void *);
typedef int(PK_MS_ABI *fn_GetProcessAffinityMask)(void *, uintptr_t *, uintptr_t *);

#ifdef PACKLD_PLZ_LAZY
typedef struct {
    uint32_t code, flags;
    void *nested, *address;
    uint32_t count, padding;
    uintptr_t info[15];
} PkException;
typedef int32_t(PK_MS_ABI *PkHandler)(PkException **);

#define PK_LAZY_POOL 4
typedef struct {
    uintptr_t owner;
    uint8_t *scratch;
} PkScratchSlot;
#endif

typedef struct {
    volatile uint32_t state;
    uint32_t pad;
    fn_VirtualProtect virtual_protect;
    fn_FlushInstructionCache flush_icache;
    fn_CreateThread create_thread;
    fn_WaitForSingleObject wait;
    fn_CloseHandle close_handle;
    fn_GetProcessAffinityMask affinity;
#ifdef PACKLD_PLZ_LAZY
    void *(PK_MS_ABI *virtual_alloc)(void *, size_t, uint32_t, uint32_t);
    int(PK_MS_ABI *virtual_free)(void *, size_t, uint32_t);
    void *(PK_MS_ABI *add_handler)(uint32_t, PkHandler);
    uint32_t(PK_MS_ABI *remove_handler)(void *);
    int(PK_MS_ABI *debugger_present)(void);
#endif
    void *iat_end;
#ifdef PACKLD_PLZ_LAZY
    void *handler;
    PkHistory *history;
    uint32_t restored, faults;
    PkScratchSlot pool[PK_LAZY_POOL];
    uint8_t states[];
#endif
} PkMeta;

#define MEM_COMMIT_RESERVE 0x3000u
#define MEM_RELEASE 0x8000u
#define PAGE_NOACCESS 0x01u
#define PAGE_READONLY 0x02u
#define PAGE_READWRITE 0x04u
#define PAGE_EXECUTE_READ 0x20u

#define PK_MAX_JOBS 8u
#define CURRENT_PROCESS ((void *)(intptr_t)-1)

// All PE section lengths fit in 32 bits. Claim the compressed and raw offsets
// as a pair so no worker ever needs to wait for a preceding block to finish.
typedef struct {
    uint64_t cursor;
    const uint8_t *src;
    uint8_t *out;
    size_t src_len;
    size_t out_size;
    const uint8_t *assets;
    uint32_t asset_len;
    uint32_t asset_pos;
} PkQueue;

// Run the independent read-only records first so that the smaller code
// blocks can balance out different record sizes. Addresses in the stream
// have already been relocated by the native loader.
static void pk_assets(PkQueue *q) {
    for (;;) {
        uint32_t pos = __atomic_load_n(&q->asset_pos, __ATOMIC_RELAXED);
        if (pos == q->asset_len) return;
        if (q->asset_len - pos < 24) __builtin_trap();
        const uint8_t *record = q->assets + pos;
        uint64_t len = pk_u64(record + 16);
        if (len > q->asset_len - pos - 24) __builtin_trap();
        uint32_t next = pos + 24 + (uint32_t)len;
        if (__atomic_compare_exchange_n(
                &q->asset_pos, &pos, next, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED)) {
            uint64_t info = pk_u64(record + 8);
            if ((info >> 62) != 2) __builtin_trap();
            size_t size = info & ((UINT64_C(1) << 62) - 1);
            uint8_t *out = (uint8_t *)(uintptr_t)pk_u64(record);
            pk_unpack_blocks(out, size, record + 24, len, pk_unshuffle);
        }
    }
}

static uint32_t PK_MS_ABI pk_worker(void *arg) {
    PkQueue *q = arg;
    pk_assets(q);
    for (;;) {
        uint64_t cur = __atomic_load_n(&q->cursor, __ATOMIC_RELAXED);
        size_t pos = (uint32_t)cur, written = cur >> 32;
        if (pos == q->src_len) {
            if (written != q->out_size) {
                __builtin_trap();
            }
            return 0;
        }
        PkBlock block = pk_read_block(q->src + pos, q->src_len - pos, q->out_size - written);
        uint64_t next = ((written + block.raw) << 32) | (pos + block.span);
        if (__atomic_compare_exchange_n(
                &q->cursor, &cur, next, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED)) {
            pk_unpack_block(q->out + written, q->src + pos, block, pk_unbcj);
        }
    }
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

#ifdef PACKLD_PLZ_LAZY
#include "lazy_pe.h"
#endif

static void pk_restore(const PackldStubConfig *cfg, PkMeta *meta) {
    uint8_t *base = pk_base(cfg);
    const uint8_t *payload = base + cfg->payload_rva;
    const PkRestoreSection *sections = (const PkRestoreSection *)(payload + cfg->payload_size);
    const PkRestoreSection *code = sections;
    uint32_t old;
#ifdef PACKLD_STUB_SINGLE
    const uint32_t first = 0;
#else
    const uint32_t first = 1;
    unsigned n = pk_jobs(meta, cfg->decode_jobs);
    // A parallel image can still start on one CPU. The entry thread must
    // drain both queues even if no helper can be started.
    PkQueue q = {
#ifndef PACKLD_PLZ_LAZY
        .src = payload + code->payload_off,
        .out = base + code->target_rva + code->native_prefix,
        .src_len = code->payload_size, .out_size = code->raw_size,
#endif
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
    // The image pass proved that these records cover exactly one contiguous
    // range of private pages. Seal it once, after the last writer has joined.
    if (q.asset_len) {
        uint32_t old;
        uint8_t *out = base + cfg->assets_output_rva;
        if (!meta->virtual_protect(out, cfg->assets_output_len, PAGE_READONLY, &old))
            __builtin_trap();
    }
#endif
    for (uint32_t i = first; i < cfg->section_count; ++i) {
        const PkRestoreSection *s = &sections[i];
        uint8_t *out = base + s->target_rva + s->native_prefix;
        if (s->final_protect == PAGE_READONLY &&
            !meta->virtual_protect(out, s->map_size - s->native_prefix, PAGE_READWRITE, &old))
            __builtin_trap();
        pk_unpack_blocks(out, s->raw_size, payload + s->payload_off, s->payload_size, pk_unbcj);
        if (s->filter_kind == PDATA_DELTA) {
            uint32_t begin = 0, unwind = 0;
            uint32_t *row = (uint32_t *)out;
            for (size_t n = s->raw_size / 12; n; --n, row += 3) {
                row[0] = begin += row[0];
                row[1] += begin;
                row[2] = unwind += row[2];
            }
        }
    }

    uint64_t slide = (uintptr_t)base - cfg->preferred_base;
    if (slide) {
        const uint8_t *gaps = pk_base(cfg) + cfg->reloc_rva;
        uint32_t rva = 0;
        for (size_t i = 0; i < cfg->reloc_count; ++i) {
            unsigned shift = 0, b;
            do {
                b = *gaps++;
                rva += (b & 127u) << shift;
                shift += 7;
            } while (b >= 128);
            uint64_t value = pk_u64(base + rva) + slide;
            __builtin_memcpy_inline(base + rva, &value, sizeof(value));
        }
    }
    // Publish code only after its data and exception table are read-only.
    for (uint32_t i = cfg->section_count; i; --i) {
        const PkRestoreSection *s = &sections[i-1];
#ifdef PACKLD_PLZ_LAZY
        if (s == code) break;
#endif
        if (s->final_protect == PAGE_READWRITE) continue;
        size_t start = s->final_protect == PAGE_EXECUTE_READ ? 0 : s->native_prefix;
        if (!meta->virtual_protect(base + s->target_rva + start, s->map_size - start,
                                   s->final_protect, &old))
            __builtin_trap();
    }
#ifdef PACKLD_PLZ_LAZY
    pk_start_paging(cfg, meta);
#else
    meta->flush_icache(CURRENT_PROCESS, base + code->target_rva, code->map_size);
#endif
}

// TLS callbacks pass a module handle. The entry shim passes NULL after
// saving the original arguments, outside the loader's callback phase.
PK_MS_ABI uintptr_t packld_pe_tls(void *module) {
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
#ifdef PACKLD_PLZ_LAZY
    if (!module && meta->handler && pk_chunks(cfg)->prefetch) {
        void *thread = meta->create_thread(NULL, 0, pk_prefetch, meta, 0, NULL);
        if (thread) meta->close_handle(thread);
    }
#endif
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
