#include "stub_common.h"

#ifdef __x86_64__
#define PK_MS_ABI __attribute__((ms_abi))
#else
#define PK_MS_ABI
#endif

typedef int(PK_MS_ABI *fn_VirtualProtect)(void *, size_t, uint32_t, uint32_t *);
typedef void *(PK_MS_ABI *fn_VirtualAlloc)(void *, size_t, uint32_t, uint32_t);
typedef int(PK_MS_ABI *fn_VirtualFree)(void *, size_t, uint32_t);
typedef int(PK_MS_ABI *fn_FlushInstructionCache)(void *, const void *, size_t);

typedef struct {
    volatile uint32_t state;
    uint32_t pad;
    fn_VirtualProtect virtual_protect;
    fn_VirtualAlloc virtual_alloc;
    fn_VirtualFree virtual_free;
    fn_FlushInstructionCache flush_icache;
    void *iat_end;
} PkMeta;

#define MEM_COMMIT_RESERVE 0x3000u
#define MEM_RELEASE 0x8000u
#define PAGE_READWRITE 0x04u
#define PAGE_EXECUTE_READ 0x20u

size_t packld_zstd_ws_size(void);

uintptr_t packld_pe_unpack_once(void) {
    const PackldStubConfig *cfg = pk_cfg();
    const uint8_t *cfg_addr = (const uint8_t *)cfg;
    PkMeta *meta = (PkMeta *)(uintptr_t)(cfg_addr + cfg->meta_delta);

    if (__atomic_load_n(&meta->state, __ATOMIC_ACQUIRE) != 2u) {
        uint32_t expected = 0u;
        if (__atomic_compare_exchange_n(
                &meta->state, &expected, 1u, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
            uint8_t *target = (uint8_t *)(uintptr_t)(cfg_addr + cfg->target_delta);
            const uint8_t *payload = cfg_addr + cfg->payload_delta;
            void *ws = NULL;
            size_t ws_len = 0;
            if (cfg->flags & PACKLD_FLAG_ZSTD) {
                ws_len = 256u * 1024u;
                ws = meta->virtual_alloc(NULL, ws_len, MEM_COMMIT_RESERVE, PAGE_READWRITE);
                if (!ws) {
                    __builtin_trap();
                }
            }
            pk_unpack_blocks(target, (size_t)cfg->target_raw_size, payload, (size_t)cfg->payload_size, ws, ws_len);
            if (ws) {
                meta->virtual_free(ws, 0, MEM_RELEASE);
            }
            if (cfg->reloc_count != 0) {
                uint64_t actual_base = (uint64_t)(uintptr_t)(cfg_addr + cfg->image_base_delta);
                uint64_t slide = actual_base - cfg->preferred_base;
                if (slide != 0) {
                    const uint32_t *rvas = (const uint32_t *)(uintptr_t)(cfg_addr + cfg->reloc_delta);
                    for (uint64_t i = 0; i < cfg->reloc_count; i++) {
                        uint8_t *slot = (uint8_t *)(uintptr_t)(actual_base + rvas[i]);
                        uint64_t val = pk_u64(slot) + slide;
                        memcpy(slot, &val, sizeof(val));
                    }
                }
            }
            uint32_t old = 0;
            if (!meta->virtual_protect(target, (size_t)cfg->target_map_size, PAGE_EXECUTE_READ, &old)) {
                __builtin_trap();
            }
            meta->flush_icache((void *)(intptr_t)-1, target, (size_t)cfg->target_raw_size);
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
        "push %rbx\n"
        "push %rbp\n"
        "push %rsi\n"
        "push %rdi\n"
        "push %r12\n"
        "push %r13\n"
        "push %r14\n"
        "push %r15\n"
        "sub $40, %rsp\n"
        "call packld_pe_unpack_once\n"
        "add $40, %rsp\n"
        "pop %r15\n"
        "pop %r14\n"
        "pop %r13\n"
        "pop %r12\n"
        "pop %rdi\n"
        "pop %rsi\n"
        "pop %rbp\n"
        "pop %rbx\n"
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
