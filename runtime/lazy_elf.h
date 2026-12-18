#pragma once

#ifdef __x86_64__
enum { SYS_OPENAT = 257, SYS_READ = 0, SYS_CLOSE = 3, SYS_SIGACTION = 13,
       SYS_SIGMASK = 14, SYS_ALTSTACK = 131, SYS_MREMAP = 25,
       SYS_GETPID = 39, SYS_GETTID = 186, SYS_TGKILL = 234 };
#else
enum { SYS_OPENAT = 56, SYS_READ = 63, SYS_CLOSE = 57, SYS_SIGACTION = 134,
       SYS_SIGMASK = 135, SYS_ALTSTACK = 132, SYS_MREMAP = 216,
       SYS_GETPID = 172, SYS_GETTID = 178, SYS_TGKILL = 131 };
#endif
enum { PK_SEGV = 11, PK_ACCERR = 2, PK_SIGINFO = 4, PK_ONSTACK = 0x08000000,
       PK_RESTORER = 0x04000000, PK_MAYMOVE = 1, PK_FIXED = 2 };

typedef struct {
    int signo, error, code, pad;
    uintptr_t address;
} PkSiginfo;
typedef struct {
    void (*handler)(int, PkSiginfo *, uint8_t *);
    unsigned long flags;
    void (*restorer)(void);
    uint64_t mask;
} PkAction;
typedef struct {
    void *sp;
    int flags;
    size_t size;
} PkStack;

// The copied stub is position-independent. Its read-only block store and
// permanent RW state survive replacement of the original executable load.
typedef struct {
    // The immutable prefix ends at a page boundary on all supported kernels.
    union {
        PkHistory history;
        uint8_t reserved[4 * PK_CHUNK];
    };
    uint8_t *target;
    const PkChunks *chunks;
    _Alignas(16) uint8_t alt_stack[128 * 1024];
    _Alignas(16) uint8_t worker_stack[64 * 1024];
    uint8_t states[];
} PkElfPages;

_Static_assert(sizeof(PkHistory) <= 4 * PK_CHUNK, "read-only history extent");

static PkElfPages *pk_pages(void) {
    const PackldStubConfig *cfg = pk_cfg();
    size_t mask = cfg->page_size - 1;
    size_t stub = (cfg->stub_size + mask) & ~mask;
    size_t blocks = (cfg->payload_size + cfg->ro_payload_size + mask) & ~mask;
    return (PkElfPages *)((uintptr_t)&packld_elf_entry + stub + blocks);
}

static int pk_untraced(void) {
    long fd = pk_syscall6(SYS_OPENAT, -100, (uintptr_t)"/proc/self/status", 0, 0, 0, 0);
    if (fd < 0) return 0;
    uint8_t buf[1024];
    long n = pk_syscall6(SYS_READ, fd, (uintptr_t)buf, sizeof(buf), 0, 0, 0);
    pk_syscall6(SYS_CLOSE, fd, 0, 0, 0, 0, 0);
    for (long i = 0; i + 12 < n; ++i) {
        if (buf[i] != '\n' || memcmp(buf + i + 1, "TracerPid:", 10)) continue;
        i += 11;
        while (i < n && (buf[i] == ' ' || buf[i] == '\t')) ++i;
        return i + 1 < n && buf[i] == '0' && buf[i+1] == '\n';
    }
    return 0;
}

static void pk_load_chunk(PkElfPages *p, uint32_t i) {
    if (!pk_claim(&p->states[i])) return;
    const PkChunks *c = p->chunks;
    size_t n = pk_chunk_len(c, i);
    uint8_t *target = p->target + pk_chunk_offset(c, i);
    // The entry history precedes the mapping that is moved. Never
    // unmap the old output VA after the move, as it can already be reused.
    size_t head = PK_HEAD;
    uint8_t *scratch = pk_mmap(NULL, head + n, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS);
    uint8_t *out = scratch + head;
    if (i) {
        pk_prepare_scratch(scratch, &p->history);
        pk_decode_chunk_prepared(c, i, out, n, &p->history);
    } else memcpy(out, p->history.bytes, n);
    pk_flush_icache((uintptr_t)out, n);
    pk_mprotect(out, n, PROT_READ | PROT_EXEC);
    intptr_t dst = pk_syscall6(SYS_MREMAP, (uintptr_t)out, n, n,
                               PK_MAYMOVE | PK_FIXED, (uintptr_t)target, 0);
    if ((uintptr_t)dst != (uintptr_t)target) __builtin_trap();
    pk_flush_icache((uintptr_t)target, n);
    pk_munmap(scratch, head);
    __atomic_store_n(&p->states[i], 2, __ATOMIC_RELEASE);
}

// Inspect the fault type as well as the address. A queued instruction
// fault can arrive after another CPU has already published the page.
static int pk_write_fault(const uint8_t *context) {
#ifdef __x86_64__
    // uc_mcontext.gregs[REG_ERR]
    return (pk_u64(context + 40 + 19 * 8) & 2) != 0;
#else
    // Walk the aligned records in sigcontext.__reserved for ESR_MAGIC.
    const uint8_t *rec = context + 176 + 288;
    for (size_t left = 4096; left >= 16;) {
        uint64_t header = pk_u64(rec);
        size_t size = header >> 32;
        if (size < 16 || size > left) break;
        if ((uint32_t)header == 0x45535201) {
            uint64_t esr = pk_u64(rec + 8);
            return (esr >> 26) == 0x24 && (esr & 64);
        }
        rec += size;
        left -= size;
    }
    return 0;
#endif
}

static long pk_sigaction(const PkAction *action, PkAction *old) {
    return pk_syscall6(SYS_SIGACTION, PK_SEGV, (uintptr_t)action, (uintptr_t)old, 8, 0, 0);
}

static void pk_segv(int sig, PkSiginfo *info, uint8_t *context) {
    PkElfPages *p = pk_pages();
    const PkChunks *c = p->chunks;
    uintptr_t off = info->address - (uintptr_t)p->target;
    if (info->code == PK_ACCERR && off < c->raw && !pk_write_fault(context)) {
        uint32_t i = pk_swap(c, off / PK_CHUNK);
        if (i) {
            pk_load_chunk(p, i);
            return;
        }
    }
    // Installation requires the default disposition. Restore it for real
    // protection failures and forward user-generated signals to this thread.
    PkAction reset = {0};
    if (pk_sigaction(&reset, NULL)) __builtin_trap();
    if (info->code <= 0) {
        long pid = pk_syscall6(SYS_GETPID, 0, 0, 0, 0, 0, 0);
        long tid = pk_syscall6(SYS_GETTID, 0, 0, 0, 0, 0, 0);
        pk_syscall6(SYS_TGKILL, pid, tid, sig, 0, 0, 0);
    }
}

__attribute__((naked)) static void pk_sigreturn(void) {
#ifdef __x86_64__
    __asm__ volatile("mov $15, %eax\n syscall");
#else
    __asm__ volatile("mov x8, #139\n svc #0");
#endif
}

static int pk_install(PkElfPages *p) {
    PkAction old;
    PkStack previous;
    uint64_t blocked;
    if (!pk_untraced() || pk_sigaction(NULL, &old) || old.handler ||
        pk_syscall6(SYS_SIGMASK, 0, 0, (uintptr_t)&blocked, 8, 0, 0) ||
        (blocked & (1u << (PK_SEGV-1))) ||
        pk_syscall6(SYS_ALTSTACK, 0, (uintptr_t)&previous, 0, 0, 0, 0) ||
        !(previous.flags & 2)) return 0;
    PkStack stack = {p->alt_stack, 0, sizeof(p->alt_stack)};
    if (pk_syscall6(SYS_ALTSTACK, (uintptr_t)&stack, 0, 0, 0, 0, 0)) return 0;
    // Materialize both addresses relative to the copied stub. A constant
    // aggregate containing pointers would require dynamic relocations.
    void (*handler)(int, PkSiginfo *, uint8_t *) = pk_segv;
    void (*restorer)(void) = pk_sigreturn;
    __asm__ volatile("" : "+r"(handler), "+r"(restorer));
    PkAction act = {handler, PK_SIGINFO | PK_ONSTACK | PK_RESTORER, restorer, UINT64_MAX};
    if (!pk_sigaction(&act, NULL)) return 1;
    pk_syscall6(SYS_ALTSTACK, (uintptr_t)&previous, 0, 0, 0, 0, 0);
    return 0;
}

// No libc or TLS is available at e_entry. The helper inherits a blocked
// signal mask and uses only the freestanding decoder and raw system calls.
__attribute__((used)) static void pk_prefetch(void) {
    PkElfPages *p = pk_pages();
    for (uint32_t i = 1; i < p->chunks->count; ++i) pk_load_chunk(p, i);
}

__attribute__((naked)) static void pk_spawn(uintptr_t flags, uint8_t *stack) {
#ifdef __x86_64__
    __asm__ volatile(
        "mov $56, %eax\n syscall\n test %rax, %rax\n jnz 1f\n"
        "call pk_prefetch\n xor %edi, %edi\n mov $60, %eax\n syscall\n1: ret");
#else
    __asm__ volatile(
        "mov x8, #220\n svc #0\n cbnz x0, 1f\n"
        "bl pk_prefetch\n mov x0, #0\n mov x8, #93\n svc #0\n1: ret");
#endif
}

// AT_PAGESZ, unlike the linker's maximum alignment, describes the running
// kernel. A 64 KiB page cannot be split into independent 32 KiB chunks.
static int pk_page_supported(uintptr_t *sp) {
    uintptr_t *aux = sp + sp[0] + 2;
    while (*aux++) {}
    for (; aux[0]; aux += 2)
        if (aux[0] == 6) return aux[1] && PK_CHUNK % aux[1] == 0;
    return 0;
}

static void pk_start_paging(uintptr_t *sp, uint8_t *target, uint8_t *payload, size_t pages) {
    PkElfPages *p = (PkElfPages *)(payload + pages);
    const PackldStubConfig *cfg = pk_cfg();
    const PkChunks *c = (const PkChunks *)payload;
    pk_init_history(c, cfg->target_raw_size, cfg->payload_size, &p->history);
    p->chunks = c;
    p->target = target;
    pk_mprotect(payload, pages, PROT_READ);
    if (!pk_page_supported(sp) || !pk_install(p)) {
        uint8_t *scratch = pk_mmap(NULL, PK_HEAD + PK_CHUNK, PROT_READ | PROT_WRITE,
                                   MAP_PRIVATE | MAP_ANONYMOUS);
        memcpy(target + pk_chunk_offset(c, 0), p->history.bytes, pk_chunk_len(c, 0));
        pk_prepare_scratch(scratch, &p->history);
        for (uint32_t i = 1; i < c->count; ++i) {
            size_t n = pk_chunk_len(c, i);
            uint8_t *out = scratch + PK_HEAD;
            pk_decode_chunk_prepared(c, i, out, n, &p->history);
            memcpy(target + pk_chunk_offset(c, i), out, n);
        }
        pk_munmap(scratch, PK_HEAD + PK_CHUNK);
        pk_flush_icache((uintptr_t)target, cfg->target_raw_size);
        pk_mprotect(target, cfg->target_map_size, PROT_READ | PROT_EXEC);
        pk_munmap(payload, pages + sizeof(*p) + c->count);
        return;
    }
    pk_mprotect(&p->history, sizeof(PkHistory), PROT_READ);
    pk_mprotect(target, cfg->target_map_size, 0);
    pk_load_chunk(p, 0);
    if (c->prefetch) {
        uint64_t mask = UINT64_MAX, old;
        if (!pk_syscall6(SYS_SIGMASK, 2, (uintptr_t)&mask, (uintptr_t)&old, 8, 0, 0)) {
            // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM
            pk_spawn(0x50f00, p->worker_stack + sizeof(p->worker_stack));
            if (pk_syscall6(SYS_SIGMASK, 2, (uintptr_t)&old, 0, 8, 0, 0))
                __builtin_trap();
        }
    }
}
