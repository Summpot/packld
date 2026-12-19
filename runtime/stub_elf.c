#include "stub_common.h"
#include "icache.h"

#define PROT_READ 1
#define PROT_WRITE 2
#define PROT_EXEC 4
#define MAP_PRIVATE 0x02
#define MAP_FIXED 0x10
#define MAP_ANONYMOUS 0x20

static inline intptr_t pk_syscall6(
    long n,
    uintptr_t a1,
    uintptr_t a2,
    uintptr_t a3,
    uintptr_t a4,
    uintptr_t a5,
    uintptr_t a6
) {
#ifdef __x86_64__
    intptr_t ret;
    register uintptr_t r10 __asm__("r10") = a4;
    register uintptr_t r8 __asm__("r8") = a5;
    register uintptr_t r9 __asm__("r9") = a6;
    __asm__ volatile(
        "syscall"
        : "=a"(ret)
        : "a"(n), "D"(a1), "S"(a2), "d"(a3), "r"(r10), "r"(r8), "r"(r9)
        : "rcx", "r11", "memory");
    return ret;
#else
    register uintptr_t x0 __asm__("x0") = a1;
    register uintptr_t x1 __asm__("x1") = a2;
    register uintptr_t x2 __asm__("x2") = a3;
    register uintptr_t x3 __asm__("x3") = a4;
    register uintptr_t x4 __asm__("x4") = a5;
    register uintptr_t x5 __asm__("x5") = a6;
    register long x8 __asm__("x8") = n;
    __asm__ volatile(
        "svc #0"
        : "+r"(x0)
        : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x8)
        : "memory");
    return (intptr_t)x0;
#endif
}

static inline void *pk_mmap(void *addr, size_t len, int prot, int flags) {
#ifdef __x86_64__
    long nr = 9;
#else
    long nr = 222;
#endif
    intptr_t res = pk_syscall6(nr, (uintptr_t)addr, len, (uintptr_t)prot, (uintptr_t)flags, (uintptr_t)-1, 0);
    if (res < 0 && res >= -4095) {
        __builtin_trap();
    }
    return (void *)res;
}

static inline void pk_mprotect(void *addr, size_t len, int prot) {
#ifdef __x86_64__
    long nr = 10;
#else
    long nr = 226;
#endif
    intptr_t res = pk_syscall6(nr, (uintptr_t)addr, len, (uintptr_t)prot, 0, 0, 0);
    if (res < 0) {
        __builtin_trap();
    }
}

static inline void pk_munmap(void *addr, size_t len) {
#ifdef __x86_64__
    long nr = 11;
#else
    long nr = 215;
#endif
    (void)pk_syscall6(nr, (uintptr_t)addr, len, 0, 0, 0, 0);
}

void packld_elf_entry(void);

__attribute__((visibility("hidden"))) PK_ABI uint8_t *pk_scratch_buf(void *ctx, size_t len) {
    PkScratch *s = ctx;
    if (len > s->cap) {
        if (s->buf) pk_munmap(s->buf, s->cap);
        size_t cap = len < (128u << 10) ? (128u << 10) : ((len + 4095u) & ~4095u);
        s->buf = pk_mmap(NULL, cap, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
        s->cap = cap;
    }
    return s->buf;
}

__attribute__((noinline, noreturn))
void packld_elf_stage2(
    uintptr_t orig_sp,
    uintptr_t orig_fini,
    uintptr_t orig_cfg_va,
    uint8_t *tmp,
    size_t stub_pages,
    size_t payload_pages
) {
    const PackldStubConfig *cfg = pk_cfg();
    uintptr_t target_va = (uintptr_t)((intptr_t)orig_cfg_va + cfg->target_delta);
    uintptr_t orig_entry_va = (uintptr_t)((intptr_t)orig_cfg_va + cfg->entry_delta);

    void *mapped = pk_mmap(
        (void *)target_va,
        (size_t)cfg->target_map_size,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED);
    if ((uintptr_t)mapped != target_va) {
        __builtin_trap();
    }

    PkScratch scratch = {0};
    pk_unpack_blocks(
        (uint8_t *)target_va,
        (size_t)cfg->target_raw_size,
        tmp + stub_pages,
        (size_t)cfg->payload_size,
        pk_unbcj,
        &scratch);

    if (cfg->ro_payload_size) {
        uint8_t *ro = (uint8_t *)(orig_cfg_va + cfg->ro_delta);
        if (pk_mmap(ro, cfg->ro_map_size, PROT_READ | PROT_WRITE,
                    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED) != ro)
            __builtin_trap();
        pk_unpack_blocks(ro, cfg->ro_raw_size, tmp + stub_pages + cfg->payload_size,
                         cfg->ro_payload_size, pk_unbcj, &scratch);
        pk_mprotect(ro, cfg->ro_map_size, PROT_READ);
    }
    if (scratch.buf) pk_munmap(scratch.buf, scratch.cap);

    pk_flush_icache(target_va, (size_t)cfg->target_raw_size);
    pk_mprotect((void *)target_va, (size_t)cfg->target_map_size, PROT_READ | PROT_EXEC);
    pk_munmap(tmp + stub_pages, payload_pages);

#ifdef __x86_64__
    __asm__ volatile(
        "mov %%rdi, %%rsp\n"
        "mov %%rsi, %%rdx\n"
        "xor %%rbp, %%rbp\n"
        "jmp *%%rax\n"
        :: "D"(orig_sp), "S"(orig_fini), "a"(orig_entry_va)
        : "memory");
#else
    register uintptr_t r_sp __asm__("x9") = orig_sp;
    register uintptr_t r_fini __asm__("x10") = orig_fini;
    register uintptr_t r_ent __asm__("x11") = orig_entry_va;
    __asm__ volatile(
        "mov sp, x9\n"
        "mov x0, x10\n"
        "mov x29, #0\n"
        "br x11\n"
        :: "r"(r_sp), "r"(r_fini), "r"(r_ent)
        : "memory");
#endif
    __builtin_unreachable();
}

typedef void (*stage2_fn)(uintptr_t, uintptr_t, uintptr_t, uint8_t *, size_t, size_t);

__attribute__((noreturn))
void packld_elf_stage1(uintptr_t orig_sp, uintptr_t orig_fini) {
    const PackldStubConfig *cfg = pk_cfg();
    const uint8_t *cfg_addr = (const uint8_t *)cfg;
    const uint8_t *stub_start = (const uint8_t *)&packld_elf_entry;
    size_t page = (size_t)cfg->page_size;
    size_t stub_pages = ((size_t)cfg->stub_size + page - 1u) & ~(page - 1u);
    size_t payload_pages = (cfg->payload_size + cfg->ro_payload_size + page - 1u) & ~(page - 1u);
    size_t allocation = stub_pages + payload_pages;

    uint8_t *tmp = (uint8_t *)pk_mmap(
        NULL,
        allocation,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS);
    memcpy(tmp, stub_start, (size_t)cfg->stub_size);
    memcpy(tmp + stub_pages, cfg_addr + cfg->payload_delta, (size_t)cfg->payload_size);
    if (cfg->ro_payload_size)
        memcpy(tmp + stub_pages + cfg->payload_size, cfg_addr + cfg->ro_delta, cfg->ro_payload_size);
    pk_flush_icache((uintptr_t)tmp, (size_t)cfg->stub_size);
    pk_mprotect(tmp, stub_pages, PROT_READ | PROT_EXEC);

    uintptr_t stage2_off = (uintptr_t)&packld_elf_stage2 - (uintptr_t)stub_start;
    ((stage2_fn)(tmp + stage2_off))(
        orig_sp, orig_fini, (uintptr_t)cfg_addr, tmp, stub_pages, payload_pages);
    __builtin_unreachable();
}

__attribute__((section(".text.entry"), naked))
void packld_elf_entry(void) {
#ifdef __x86_64__
    __asm__ volatile(
        "mov %rsp, %rdi\n"
        "mov %rdx, %rsi\n"
        "and $-16, %rsp\n"
        "call packld_elf_stage1\n");
#else
    __asm__ volatile(
        "mov x1, x0\n"
        "mov x0, sp\n"
        "bl packld_elf_stage1\n");
#endif
}
