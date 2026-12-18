#pragma once

_Static_assert(offsetof(PkMeta, states) == 192, "PE lazy metadata layout");

static const PkChunks *pk_chunks(const PackldStubConfig *cfg) {
    return (const PkChunks *)(pk_base(cfg) + cfg->payload_rva);
}

static const PkRestoreSection *pk_code(const PackldStubConfig *cfg) {
    return (const PkRestoreSection *)((const uint8_t *)pk_chunks(cfg) + cfg->payload_size);
}

static uint8_t *pk_code_base(const PackldStubConfig *cfg) {
    const PkRestoreSection *code = pk_code(cfg);
    return pk_base(cfg) + code->target_rva + code->native_prefix;
}

static __attribute__((noinline)) void pk_protect(PkMeta *meta, void *addr, size_t len, uint32_t access) {
    uint32_t old;
    if (!meta->virtual_protect(addr, len, access, &old)) __builtin_trap();
}

static __attribute__((noinline)) void pk_free(PkMeta *meta, void *p) {
    meta->virtual_free(p, 0, MEM_RELEASE);
}

static uint8_t *pk_scratch(PkMeta *meta, int seal) {
    uint8_t *scratch = meta->virtual_alloc(NULL, PK_HEAD + PK_CHUNK,
                                           MEM_COMMIT_RESERVE, PAGE_READWRITE);
    if (!scratch) __builtin_trap();
    if (!seal) return scratch;
    pk_prepare_scratch(scratch, meta->history);
    pk_protect(meta, scratch, PK_HEAD, PAGE_READONLY);
    return scratch;
}

// Use the Windows thread environment block as a per-thread identity. Never
// wait for a slot, including on a nested fault while initializing a slot.
static PkScratchSlot *pk_try_slot(PkMeta *meta) {
    uintptr_t self;
#ifdef __x86_64__
    __asm__("movq %%gs:0x30, %0" : "=r"(self));
#else
    __asm__("mov %0, x18" : "=r"(self));
#endif
    for (unsigned j = 0; j < PK_LAZY_POOL; ++j)
        if (__atomic_load_n(&meta->pool[j].owner, __ATOMIC_RELAXED) == self) return NULL;
    for (unsigned j = 0; j < PK_LAZY_POOL; ++j) {
        PkScratchSlot *slot = &meta->pool[j];
        uintptr_t idle = 0;
        if (__atomic_compare_exchange_n(&slot->owner, &idle, self, 0,
                                        __ATOMIC_ACQUIRE, __ATOMIC_RELAXED))
            return slot;
    }
    return NULL;
}

// A null scratch denotes a foreground fault. Only the winning thread may
// touch the history or pool, and only while the chunk is in state 1.
static void pk_load_chunk_with(PkMeta *meta, uint32_t i, uint8_t *scratch) {
    if (!pk_claim(meta->states + i)) return;
    int fault = !scratch;
    PkScratchSlot *slot = NULL;
    if (fault) {
        uint32_t pos = __atomic_fetch_add(&meta->faults, 1, __ATOMIC_RELAXED);
        if (meta->trim_len) {
            uint32_t *order = (uint32_t *)((uint8_t *)meta + meta->trim_len);
            __atomic_store_n(order + pos, i, __ATOMIC_RELEASE);
        }
        slot = pk_try_slot(meta);
        if (slot && slot->scratch) {
            scratch = slot->scratch;
        } else {
            scratch = pk_scratch(meta, 1);
            if (slot) slot->scratch = scratch;
        }
    }
    const PkHistory *h = meta->history;
    const PkChunks *c = h->chunks;
    uint32_t offset = pk_swap(c, i) * PK_CHUNK;
    uint32_t len = c->raw - offset;
    if (len > PK_CHUNK) len = PK_CHUNK;
    uint8_t *out = scratch + PK_HEAD;
    if (i) pk_decode_chunk_prepared(c, i, out, len, h);
    else memcpy(out, h->bytes, len);
    if (h->slide) {
        for (uint32_t k = c->index[i].reloc; k < c->index[i+1].reloc; ++k) {
            uint32_t off = h->slots[k];
            if (off + 8 > len) __builtin_trap();
            uint64_t value = pk_u64(out + off) + h->slide;
            __builtin_memcpy_inline(out + off, &value, 8);
        }
    }
    uint8_t *target = h->code + offset;
    pk_protect(meta, target, len, PAGE_READWRITE);
    memcpy(target, out, len);
    if (!meta->flush_icache(CURRENT_PROCESS, target, len)) __builtin_trap();
    pk_protect(meta, target, len, PAGE_EXECUTE_READ);
    if (fault) {
        if (slot) __atomic_store_n(&slot->owner, 0, __ATOMIC_RELEASE);
        else pk_free(meta, scratch);
    }
    __atomic_fetch_add(&meta->restored, 1, __ATOMIC_RELAXED);
    __atomic_store_n(meta->states + i, 2, __ATOMIC_RELEASE);
}

static int32_t PK_MS_ABI pk_veh(PkException **pointers) {
    PkException *e = *pointers;
    // Writes and unrelated exceptions must reach the application's handlers.
    if (e->code != 0xc0000005u || e->count < 2 || (e->info[0] != 0 && e->info[0] != 8))
        return 0;
    const PackldStubConfig *cfg = pk_cfg();
    const PkChunks *c = pk_chunks(cfg);
    uintptr_t offset = e->info[1] - (uintptr_t)pk_code_base(cfg);
    if (offset >= c->raw) return 0;
    uint32_t i = pk_swap(c, offset / PK_CHUNK);
    if (!i) return 0;
    PkMeta *meta = (PkMeta *)(pk_base(cfg) + cfg->meta_rva);
    pk_load_chunk_with(meta, i, NULL);
    return -1;
}

static uint32_t PK_MS_ABI pk_prefetch(void *arg) {
    PkMeta *meta = arg;
    uint8_t *scratch = pk_scratch(meta, 1);
    const PkChunks *c = meta->history->chunks;
    if (c->prefetch >> 2) {
        const PkPriority *p = pk_priority(c);
        for (uint32_t i = p->hot; i < c->prefetch >> 2; ++i)
            pk_load_chunk_with(meta, p->ids[i], scratch);
    }
    // Debugger and registration failure must restore even an unlisted tail.
    int sweep = !meta->handler || (c->prefetch & 1);
    if (sweep)
        for (uint32_t i = 1; i < c->count; ++i) pk_load_chunk_with(meta, i, scratch);
    pk_free(meta, scratch);
    if (!sweep) return 0;
    // pk_claim acquired state 2 for every foreground winner. Even an
    // already-dispatched VEH can now only observe completed chunks.
    if (!meta->handler || meta->remove_handler(meta->handler)) {
        for (unsigned j = 0; j < PK_LAZY_POOL; ++j) {
            PkScratchSlot *slot = &meta->pool[j];
            if (slot->scratch) pk_free(meta, slot->scratch);
            slot->scratch = NULL;
        }
        pk_free(meta, meta->history);
        meta->history = NULL;
        __atomic_store_n(&meta->handler, NULL, __ATOMIC_RELEASE);
    }
    return 0;
}

// Share the startup pool with the data and asset queues. The first
// claim restores the entry using the same scratch as subsequent claims.
static void pk_drain_hot(PkQueue *q) {
    PkMeta *meta = q->meta;
    const PkChunks *c = (const PkChunks *)q->payload;
    const PkPriority *p = pk_priority(c);
    unsigned hot = c->prefetch >> 2 ? p->hot : 0;
    uint32_t i = __atomic_fetch_add(&q->next, 1, __ATOMIC_RELAXED);
    if (i > hot) return;
    uint8_t *scratch = pk_scratch(meta, hot);
    do {
        pk_load_chunk_with(meta, i ? p->ids[i-1] : 0, scratch);
        i = __atomic_fetch_add(&q->next, 1, __ATOMIC_RELAXED);
    } while (i <= hot);
    pk_free(meta, scratch);
}

static void pk_start_paging(const PackldStubConfig *cfg, PkMeta *meta,
                            const PkChunks *c, const PkRestoreSection *code) {
    meta->history = meta->virtual_alloc(NULL, sizeof(PkHistory), MEM_COMMIT_RESERVE, PAGE_READWRITE);
    if (!meta->history) __builtin_trap();
    pk_init_history(c, code->raw_size, code->payload_size, meta->history);
    const uint8_t *slots =
        (const uint8_t *)((const uint32_t *)(code + cfg->section_count) + 2u * cfg->seal_count);
    if (slots + 2ull * c->index[c->count].reloc != pk_base(cfg) + cfg->reloc_rva)
        __builtin_trap();
    uint8_t *base = pk_base(cfg) + code->target_rva + code->native_prefix;
    meta->history->chunks = c;
    meta->history->code = base;
    meta->history->slots = (const uint16_t *)slots;
    meta->history->slide = (uintptr_t)pk_base(cfg) - cfg->preferred_base;
    pk_protect(meta, meta->history, sizeof(PkHistory), PAGE_READONLY);
    if (code->native_prefix)
        pk_protect(meta, base - code->native_prefix, code->native_prefix, PAGE_EXECUTE_READ);
    pk_protect(meta, base, code->map_size - code->native_prefix, PAGE_NOACCESS);
}
