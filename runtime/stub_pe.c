#include "stub_common.h"
#include "shuffle.h"

#ifdef __x86_64__
#define PK_MS_ABI __attribute__((ms_abi))
#else
#define PK_MS_ABI
#endif

typedef int(PK_MS_ABI *fn_VirtualProtect)(void *, size_t, uint32_t, uint32_t *);
typedef void *(PK_MS_ABI *fn_VirtualAlloc)(void *, size_t, uint32_t, uint32_t);
typedef int(PK_MS_ABI *fn_VirtualFree)(void *, size_t, uint32_t);
typedef int(PK_MS_ABI *fn_FlushInstructionCache)(void *, const void *, size_t);

typedef uint32_t(PK_MS_ABI *fn_ThreadProc)(void *);
typedef void *(PK_MS_ABI *fn_CreateThread)(void *, size_t, fn_ThreadProc, void *, uint32_t, uint32_t *);
typedef uint32_t(PK_MS_ABI *fn_WaitForSingleObject)(void *, uint32_t);
typedef int(PK_MS_ABI *fn_CloseHandle)(void *);
typedef int(PK_MS_ABI *fn_GetProcessAffinityMask)(void *, uintptr_t *, uintptr_t *);

typedef struct {
    volatile uint32_t state;
    uint32_t pad;
    fn_VirtualProtect virtual_protect;
    fn_VirtualAlloc virtual_alloc;
    fn_VirtualFree virtual_free;
    fn_FlushInstructionCache flush_icache;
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

// All PE section lengths fit in 32 bits. Claim the compressed and raw offsets
// as a pair so no worker ever needs to wait for a preceding block to finish.
typedef struct {
    uint64_t cursor;
    const uint8_t *src;
    uint8_t *out;
    size_t src_len;
    size_t out_size;
    size_t ws_len;
    const uint8_t *assets;
    uint32_t asset_len;
    uint32_t asset_pos;
} PkQueue;

typedef struct {
    PkQueue *queue;
    void *ws;
} PkJob;

// Run the independent read-only records first so that the smaller code
// blocks can balance out different record sizes. Addresses in the stream
// have already been relocated by the native loader.
static void pk_assets(PkQueue *q, void *ws) {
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
            pk_unpack_blocks(out, size, record + 24, len, ws, q->ws_len, pk_unshuffle);
        }
    }
}

static uint32_t PK_MS_ABI pk_worker(void *arg) {
    PkJob *job = (PkJob *)arg;
    PkQueue *q = job->queue;
    if (q->asset_len) pk_assets(q, job->ws);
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
            pk_unpack_block(q->out + written, q->src + pos, block, job->ws, q->ws_len, pk_unbcj);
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

static void pk_decode(
    const PackldStubConfig *cfg, PkMeta *meta, uint8_t *target, const uint8_t *payload
) {
    unsigned n = pk_jobs(meta, cfg->decode_jobs);
    size_t ws_len = pk_workspace_size();
    uint8_t *ws = NULL;
    if (ws_len) {
        ws = meta->virtual_alloc(NULL, n * ws_len, MEM_COMMIT_RESERVE, PAGE_READWRITE);
        if (!ws && n > 1) {
            n = 1;
            ws = meta->virtual_alloc(NULL, ws_len, MEM_COMMIT_RESERVE, PAGE_READWRITE);
        }
        if (!ws) {
            __builtin_trap();
        }
    }
    // A parallel image can still start on one CPU. The entry thread must
    // drain both queues even if no helper can be started.
    if (cfg->payload_size > UINT32_MAX || cfg->target_raw_size > UINT32_MAX) {
        __builtin_trap();
    }
    PkQueue q = {
        .src = payload, .out = target,
        .src_len = cfg->payload_size, .out_size = cfg->target_raw_size,
        .ws_len = ws_len,
        .assets = (const uint8_t *)cfg + cfg->image_base_delta + cfg->assets_rva,
        .asset_len = cfg->assets_len,
    };
    PkJob jobs[PK_MAX_JOBS];
    void *handles[PK_MAX_JOBS - 1];
    unsigned count = 0;
    for (unsigned i = 1; i < n; ++i) {
        jobs[i] = (PkJob){ &q, ws ? ws + i * ws_len : NULL };
        void *h = meta->create_thread(NULL, 0, pk_worker, &jobs[i], 0, NULL);
        if (!h) break;
        handles[count++] = h;
    }
    jobs[0] = (PkJob){ &q, ws };
    pk_worker(&jobs[0]);
    for (unsigned i = 0; i < count; ++i) {
        if (meta->wait(handles[i], UINT32_MAX) != 0) __builtin_trap();
        meta->close_handle(handles[i]);
    }
    // The image pass proved that these records cover exactly one contiguous
    // range of private pages. Seal it once, after the last writer has joined.
    if (q.asset_len) {
        uint32_t old;
        uint8_t *out = (uint8_t *)cfg + cfg->image_base_delta + cfg->assets_output_rva;
        if (!meta->virtual_protect(out, cfg->assets_output_len, PAGE_READONLY, &old))
            __builtin_trap();
    }
    if (ws) {
        meta->virtual_free(ws, 0, MEM_RELEASE);
    }
}

PK_MS_ABI uintptr_t packld_pe_unpack_once(void) {
    const PackldStubConfig *cfg = pk_cfg();
    const uint8_t *cfg_addr = (const uint8_t *)cfg;
    PkMeta *meta = (PkMeta *)(uintptr_t)(cfg_addr + cfg->meta_delta);

    if (__atomic_load_n(&meta->state, __ATOMIC_ACQUIRE) != 2u) {
        uint32_t expected = 0u;
        if (__atomic_compare_exchange_n(
                &meta->state, &expected, 1u, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
            uint8_t *target = (uint8_t *)(uintptr_t)(cfg_addr + cfg->target_delta);
            const uint8_t *payload = cfg_addr + cfg->payload_delta;
            pk_decode(cfg, meta, target + cfg->native_prefix, payload);
            if (cfg->reloc_count != 0) {
                uint64_t actual_base = (uint64_t)(uintptr_t)(cfg_addr + cfg->image_base_delta);
                uint64_t slide = actual_base - cfg->preferred_base;
                if (slide != 0) {
                    const uint32_t *rvas = (const uint32_t *)(uintptr_t)(cfg_addr + cfg->reloc_delta);
                    for (uint64_t i = 0; i < cfg->reloc_count; i++) {
                        uint8_t *slot = (uint8_t *)(uintptr_t)(actual_base + rvas[i]);
                        uint64_t val = pk_u64(slot) + slide;
                        __builtin_memcpy_inline(slot, &val, sizeof(val));
                    }
                }
            }
            uint32_t old = 0;
            if (!meta->virtual_protect(target, (size_t)cfg->target_map_size, PAGE_EXECUTE_READ, &old)) {
                __builtin_trap();
            }
            meta->flush_icache(CURRENT_PROCESS, target, cfg->native_prefix + cfg->target_raw_size);
            __atomic_store_n(&meta->state, 2u, __ATOMIC_RELEASE);
        } else {
            while (__atomic_load_n(&meta->state, __ATOMIC_ACQUIRE) != 2u) {
            }
        }
    }
    return (uintptr_t)(cfg_addr + cfg->entry_delta);
}

PK_MS_ABI void packld_pe_tls(void *dll, uint32_t reason, void *reserved) {
    (void)dll;
    (void)reason;
    (void)reserved;
    (void)packld_pe_unpack_once();
}

__attribute__((section(".text.entry"), naked))
void packld_pe_entry(void) {
#ifdef __x86_64__
    __asm__ volatile(
        "push %rcx\n"
        "push %rdx\n"
        "push %r8\n"
        "push %r9\n"
        // packld_pe_unpack_once already preserves Microsoft nonvolatile registers.
        "sub $40, %rsp\n"
        "call packld_pe_unpack_once\n"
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
        "bl packld_pe_unpack_once\n"
        "mov x16, x0\n"
        "ldp x6, x7, [sp, #64]\n"
        "ldp x4, x5, [sp, #48]\n"
        "ldp x2, x3, [sp, #32]\n"
        "ldp x0, x1, [sp, #16]\n"
        "ldp x29, x30, [sp], #80\n"
        "br x16\n");
#endif
}
