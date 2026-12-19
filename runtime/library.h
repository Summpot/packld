// Native AOT shared objects restore code before any application constructors.
#include "icache.h"

extern void *malloc(size_t);
extern void free(void *);
static __attribute__((unused)) PK_ABI uint8_t *pk_scratch_buf(void *ctx, size_t len) {
    PkScratch *s = ctx;
    if (len > s->cap) {
        if (s->buf) PACKLD_IMPORT(free)(s->buf);
        size_t cap = len < (128u << 10) ? (128u << 10) : len;
        s->buf = PACKLD_IMPORT(malloc)(cap);
        s->cap = s->buf ? cap : 0;
    }
    return s->buf;
}
#include "bcj.c"
#ifdef PACKLD_AOT_ZIG
// Zig omits the CRT _init and rejects -Wl,-init. Use the first init_array
// slot, which also works on musl targets that ignore DT_INIT.
#define PACKLD_LIBRARY_MARKER ".packld.early.zig"
extern void *mmap(void *, size_t, int, int, int, int64_t);
#else
#define PACKLD_LIBRARY_MARKER ".packld.early"
extern void _init(void) __attribute__((visibility("hidden")));
#endif

// The first two words identify the linked input sections after stripping.
// An uncompressed link leaves all four size and location words zero.
__asm__(".pushsection " PACKLD_LIBRARY_MARKER ",\"aR\",%progbits\n"
        ".balign 8\n"
        ".hidden packld_library_info\n"
        "packld_library_info:\n"
        ".quad packld_aot_init - .\n"
        ".quad packld_decode_v1 - .\n"
        ".zero 32\n"
        ".popsection\n");

extern const volatile struct {
    int64_t init, decoder, target;
    size_t raw, stored, mapped;
} packld_library_info;

void packld_aot_init(void) {
    size_t stored = packld_library_info.stored;
    if (stored) {
        byte *text = (byte *)((uintptr_t)&packld_library_info + packld_library_info.target);
        size_t raw = packld_library_info.raw, mapped = packld_library_info.mapped;
        byte *copy = PACKLD_IMPORT(malloc)(stored);
        if (!copy) __builtin_trap();
        PACKLD_COPY(copy, text, stored);
#ifdef PACKLD_AOT_ZIG
        // musl can map the entire read-only load from the file. Its tail
        // may extend beyond EOF after stripping. The image pass reserves
        // whole, unshared pages for this range, so give them fresh backing.
        enum { MAP_PRIVATE = 2, MAP_FIXED = 16, MAP_ANONYMOUS = 32 };
        if (PACKLD_IMPORT(mmap)(text, mapped, 3 /* READ | WRITE */,
                                MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS, -1, 0) != text)
            __builtin_trap();
#else
        if (PACKLD_IMPORT(mprotect)(text, mapped, 3 /* READ | WRITE */)) __builtin_trap();
#endif
        PkScratch scratch = {0};
        pk_unpack_blocks(text, raw, copy, stored, pk_unbcj, &scratch);
        if (scratch.buf) PACKLD_IMPORT(free)(scratch.buf);
        pk_flush_icache((uintptr_t)text, raw);
        if (PACKLD_IMPORT(mprotect)(text, mapped, 5 /* READ | EXEC */)) __builtin_trap();
        PACKLD_IMPORT(free)(copy);
    }
#ifdef PACKLD_AOT_ZIG
    initialize();
#else
    _init();
#endif
}
