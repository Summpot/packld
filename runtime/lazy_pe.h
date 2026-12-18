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

static void pk_protect(PkMeta *meta, void *addr, size_t len, uint32_t access) {
    uint32_t old;
    if (!meta->virtual_protect(addr, len, access, &old)) __builtin_trap();
}

static uint8_t *pk_alloc_scratch(PkMeta *meta) {
    uint8_t *scratch = meta->virtual_alloc(NULL, PK_HEAD + PK_CHUNK,
                                           MEM_COMMIT_RESERVE, PAGE_READWRITE);
    if (!scratch) __builtin_trap();
    return scratch;
}

static void pk_seal_history(PkMeta *meta, uint8_t *scratch) {
    pk_prepare_scratch(scratch, meta->history);
    pk_protect(meta, scratch, PK_HEAD, PAGE_READONLY);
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
        slot = pk_try_slot(meta);
        if (slot && slot->scratch) {
            scratch = slot->scratch;
        } else {
            scratch = pk_alloc_scratch(meta);
            pk_seal_history(meta, scratch);
            if (slot) slot->scratch = scratch;
        }
    }
    const PackldStubConfig *cfg = pk_cfg();
    const PkChunks *c = pk_chunks(cfg);
    size_t len = pk_chunk_len(c, i);
    uint8_t *target = pk_code_base(cfg) + pk_chunk_offset(c, i);
    uint8_t *out = scratch + PK_HEAD;
    if (i) pk_decode_chunk_prepared(c, i, out, len, meta->history);
    else memcpy(out, meta->history->bytes, len);
    uint64_t slide = (uintptr_t)pk_base(cfg) - cfg->preferred_base;
    if (slide) {
        const uint16_t *slots =
            (const uint16_t *)((const uint32_t *)(pk_code(cfg) + cfg->section_count) +
                               2u * cfg->seal_count);
        for (uint32_t k = c->index[i].reloc; k < c->index[i+1].reloc; ++k) {
            size_t off = slots[k];
            if (off + 8 > len) __builtin_trap();
            uint64_t value = pk_u64(out + off) + slide;
            __builtin_memcpy_inline(out + off, &value, 8);
        }
    }
    pk_protect(meta, target, len, PAGE_READWRITE);
    memcpy(target, out, len);
    if (!meta->flush_icache(CURRENT_PROCESS, target, len)) __builtin_trap();
    pk_protect(meta, target, len, PAGE_EXECUTE_READ);
    if (fault) {
        if (slot) __atomic_store_n(&slot->owner, 0, __ATOMIC_RELEASE);
        else meta->virtual_free(scratch, 0, MEM_RELEASE);
        __atomic_fetch_add(&meta->faults, 1, __ATOMIC_RELAXED);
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

static void pk_load_remaining(PkMeta *meta, uint8_t *scratch) {
    const PkChunks *c = pk_chunks(pk_cfg());
    pk_seal_history(meta, scratch);
    for (uint32_t i = 1; i < c->count; ++i) pk_load_chunk_with(meta, i, scratch);
}

static uint32_t PK_MS_ABI pk_prefetch(void *arg) {
    PkMeta *meta = arg;
    uint8_t *scratch = pk_alloc_scratch(meta);
    pk_load_remaining(meta, scratch);
    meta->virtual_free(scratch, 0, MEM_RELEASE);
    // pk_claim acquired state 2 for every foreground winner. Even an
    // already-dispatched VEH can now only observe completed chunks.
    if (meta->remove_handler(meta->handler)) {
        for (unsigned j = 0; j < PK_LAZY_POOL; ++j) {
            PkScratchSlot *slot = &meta->pool[j];
            if (slot->scratch) meta->virtual_free(slot->scratch, 0, MEM_RELEASE);
            slot->scratch = NULL;
        }
        meta->virtual_free(meta->history, 0, MEM_RELEASE);
        meta->history = NULL;
        __atomic_store_n(&meta->handler, NULL, __ATOMIC_RELEASE);
    }
    return 0;
}

static void pk_start_paging(const PackldStubConfig *cfg, PkMeta *meta) {
    const PkChunks *c = pk_chunks(cfg);
    const PkRestoreSection *code = pk_code(cfg);
    meta->history = meta->virtual_alloc(NULL, sizeof(PkHistory), MEM_COMMIT_RESERVE, PAGE_READWRITE);
    if (!meta->history) __builtin_trap();
    pk_init_history(c, code->raw_size, code->payload_size, meta->history);
    pk_protect(meta, meta->history, sizeof(PkHistory), PAGE_READONLY);
    const uint8_t *slots =
        (const uint8_t *)((const uint32_t *)(code + cfg->section_count) + 2u * cfg->seal_count);
    if (slots + 2ull * c->index[c->count].reloc != pk_base(cfg) + cfg->reloc_rva)
        __builtin_trap();
    uint8_t *base = pk_code_base(cfg);
    if (code->native_prefix)
        pk_protect(meta, base - code->native_prefix, code->native_prefix, PAGE_EXECUTE_READ);
    pk_protect(meta, base, code->map_size - code->native_prefix, PAGE_NOACCESS);
    // Entry bytes are already decoded. Leave the prefix untouched unless
    // the synchronous fallback needs to decode the remaining chunks.
    uint8_t *scratch = pk_alloc_scratch(meta);
    pk_load_chunk_with(meta, 0, scratch);
    if (!meta->debugger_present()) meta->handler = meta->add_handler(1, pk_veh);
    if (!meta->handler) {
        pk_load_remaining(meta, scratch);
        meta->virtual_free(meta->history, 0, MEM_RELEASE);
        meta->history = NULL;
    }
    meta->virtual_free(scratch, 0, MEM_RELEASE);
}
