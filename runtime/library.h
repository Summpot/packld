// Native AOT shared objects have no process entry point. The linker calls
// this initializer before the usual CRT _init and the .init_array callbacks.
#include "icache.h"
#include "bcj.c"

extern void *malloc(size_t);
extern void free(void *);
extern void _init(void) __attribute__((visibility("hidden")));

// The first two words identify the linked input sections after stripping.
// An uncompressed link leaves all four size and location words zero.
__asm__(".pushsection .packld.early,\"aR\",%progbits\n"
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
        if (PACKLD_IMPORT(mprotect)(text, mapped, 3 /* READ | WRITE */)) __builtin_trap();
        decode_blocks(text, raw, copy, stored, pk_unbcj);
        pk_flush_icache((uintptr_t)text, raw);
        if (PACKLD_IMPORT(mprotect)(text, mapped, 5 /* READ | EXEC */)) __builtin_trap();
        PACKLD_IMPORT(free)(copy);
    }
    _init();
}
