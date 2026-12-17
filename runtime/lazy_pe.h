#pragma once

_Static_assert(offsetof(PkMeta, states) == 128, "PE lazy metadata layout");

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

static void pk_load_chunk(PkMeta *meta, uint32_t i, unsigned fault) {
    if (!pk_claim(meta->states + i)) return;
    const PackldStubConfig *cfg = pk_cfg();
    const PkChunks *c = pk_chunks(cfg);
    size_t len = pk_chunk_len(c, i);
    uint8_t *target = pk_code_base(cfg) + pk_chunk_offset(c, i);
    uint8_t *scratch = meta->virtual_alloc(NULL, PK_HEAD + PK_CHUNK,
                                           MEM_COMMIT_RESERVE, PAGE_READWRITE);
    if (!scratch) __builtin_trap();
    uint8_t *out = scratch + PK_HEAD;
    if (i) pk_decode_chunk(c, i, out, len, meta->history);
    else memcpy(out, meta->history->bytes, len);
    uint64_t slide = (uintptr_t)pk_base(cfg) - cfg->preferred_base;
    if (slide) {
        const uint16_t *slots = (const uint16_t *)(pk_code(cfg) + cfg->section_count);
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
    meta->virtual_free(scratch, 0, MEM_RELEASE);
    if (fault) __atomic_fetch_add(&meta->faults, 1, __ATOMIC_RELAXED);
    __atomic_store_n(meta->states + i, 2, __ATOMIC_RELEASE);
    __atomic_fetch_add(&meta->restored, 1, __ATOMIC_RELEASE);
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
    pk_load_chunk(meta, i, 1);
    return -1;
}

static uint32_t PK_MS_ABI pk_prefetch(void *arg) {
    PkMeta *meta = arg;
    const PkChunks *c = pk_chunks(pk_cfg());
    for (uint32_t i = 1; i < c->count; ++i) pk_load_chunk(meta, i, 0);
    if (meta->remove_handler(meta->handler)) {
        meta->handler = NULL;
        meta->virtual_free(meta->history, 0, MEM_RELEASE);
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
    const uint8_t *slots = (const uint8_t *)(code + cfg->section_count);
    if (slots + 2ull * c->index[c->count].reloc != pk_base(cfg) + cfg->reloc_rva)
        __builtin_trap();
    uint8_t *base = pk_code_base(cfg);
    if (code->native_prefix)
        pk_protect(meta, base - code->native_prefix, code->native_prefix, PAGE_EXECUTE_READ);
    pk_protect(meta, base, code->map_size - code->native_prefix, PAGE_NOACCESS);
    pk_load_chunk(meta, 0, 0);
    if (!meta->debugger_present()) meta->handler = meta->add_handler(1, pk_veh);
    if (!meta->handler) {
        for (uint32_t i = 1; i < c->count; ++i) pk_load_chunk(meta, i, 0);
        meta->virtual_free(meta->history, 0, MEM_RELEASE);
    }
}
