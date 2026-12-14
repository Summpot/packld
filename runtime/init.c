#include <stdint.h>
#include "early.h"

typedef unsigned char byte;
int packld_decode_v1(byte *, size_t, const byte *, size_t);

#ifdef _WIN32
__declspec(dllimport) int __stdcall VirtualProtect(void *, size_t, unsigned long, unsigned long *);
__attribute__((section(".pkld$a"), used, aligned(8))) static const uint64_t first = 0;
__attribute__((section(".pkld$z"), used, aligned(8))) static const uint64_t last = 0;
static int seal(byte *address, size_t n) {
    unsigned long old;
    return VirtualProtect(address, n, 2 /* PAGE_READONLY */, &old);
}
#else
extern int mprotect(void *, size_t, int);
extern const byte __start_packld_assets[] __attribute__((weak, visibility("hidden")));
extern const byte __stop_packld_assets[] __attribute__((weak, visibility("hidden")));
static int seal(byte *address, size_t n) {
    return PACKLD_IMPORT(mprotect)(address, n, 1 /* PROT_READ */) == 0;
}
#endif

static uint64_t u64(const byte *p) {
    uint64_t v;
    __builtin_memcpy(&v, p, sizeof v);
    return v;
}

// Each gap is measured from the end of the previous field. Its low two
// bits encode the field width and whether the relocation uses its site.
static uintptr_t restore_fields(byte *out, size_t size, uintptr_t pos, uintptr_t end) {
    if (end - pos < 8) __builtin_trap();
    uint64_t header = u64((const byte *)pos);
    size_t count = (uint32_t)header, stride = header >> 32;
    pos += 8;
#ifndef _WIN32
    // ELF's loader has already relocated the separate .data.rel.ro array.
    if (end - pos < 8) __builtin_trap();
    const byte *slots = (const byte *)(pos + u64((const byte *)pos));
    pos += 8;
#endif
    if (!count || count > size / 4 || (stride != 1 && stride != 2 && stride != 4))
        __builtin_trap();
    const byte *gaps = (const byte *)pos;
    size_t length = (count * stride + 7) & ~(size_t)7;
    if (length > end - pos) __builtin_trap();
    pos += length;
#ifdef _WIN32
    if (count > (end - pos) / 8) __builtin_trap();
    const byte *slots = (const byte *)pos;
    pos += count * 8;
#endif
    size_t previous = 0;
    for (size_t i = 0; i < count; ++i) {
        uint32_t tagged = 0;
        if (stride == 1) tagged = gaps[i];
        else if (stride == 2) __builtin_memcpy(&tagged, gaps + 2 * i, 2);
        else __builtin_memcpy(&tagged, gaps + 4 * i, 4);
        size_t offset = previous + (tagged & ~3u);
        unsigned kind = tagged & 3u;
        size_t width = kind == 0 || kind == 3 ? 8 : 4;
        if (offset % width || offset > size || width > size - offset) __builtin_trap();
        const byte *slot = slots + i * 8;
        uint64_t value = u64(slot);
        // For S + A - P, compensate for the linker using the slot as P.
        if (kind >= 2) value += (uintptr_t)slot - (uintptr_t)(out + offset);
        if (width == 8)
            __builtin_memcpy(out + offset, &value, 8);
        else
            __builtin_memcpy(out + offset, &value, 4);
        previous = offset + width;
    }
    return pos;
}

// Each record is 8-byte aligned. The target is an isolated non-executable
// zero-fill section. Neither code nor loader-owned metadata is modified.
static void unpack(uintptr_t pos, uintptr_t end) {
    while (pos < end) {
        const byte *record = (const byte *)pos;
        if (end - pos < 8) __builtin_trap();
        if (!u64(record)) {
            pos += 8;
            continue;
        }
        if (end - pos < 24) __builtin_trap();
#ifdef _WIN32
        byte *out = (byte *)u64(record);
#else
        byte *out = (byte *)(pos + u64(record));
#endif
        uint64_t info = u64(record + 8);
        size_t size = info & ((UINT64_C(1) << 62) - 1);
        size_t length = u64(record + 16);
        if (length > end - pos - 24) __builtin_trap();
        const byte *p = record + 24;
        size_t written = 0;
        for (size_t left = length; left;) {
            if (left < 8) __builtin_trap();
            uint64_t header = u64(p);
            size_t stored = (uint32_t)header, raw = header >> 32;
            size_t padded = (stored + 7) & ~(size_t)7;
            if (!stored || padded > left - 8 || stored > raw || raw > size - written)
                __builtin_trap();
            if (stored == raw)
                PACKLD_COPY(out + written, p + 8, raw);
            else if (!packld_decode_v1(out + written, raw, p + 8, stored))
                __builtin_trap();
            p += 8 + padded;
            left -= 8 + padded;
            written += raw;
        }
        if (written != size) __builtin_trap();
        pos += 24 + ((length + 7) & ~(size_t)7);
        if (info & (UINT64_C(1) << 62)) pos = restore_fields(out, size, pos, end);
        if ((info >> 63) && !seal(out, size)) __builtin_trap();
    }
    if (pos != end) __builtin_trap();
}

#ifdef _WIN32
static int initialize(void) {
    unpack((uintptr_t)&first + 8, (uintptr_t)&last);
    return 0;
}
__attribute__((section(".CRT$XIAA"), used)) static int (*const init_hook)(void) = initialize;
#else
static void initialize(void) {
    static int ready;
    if (ready) return;
    unpack((uintptr_t)__start_packld_assets, (uintptr_t)__stop_packld_assets);
    ready = 1;
}
// glibc executables run preinit before dependency constructors. musl starts
// with init_array, and ELF shared objects cannot contain a preinit array.
#ifndef PACKLD_SHARED
__attribute__((section(".preinit_array"), used))
static void (*const preinit_hook)(void) = initialize;
// A pair of link-time differences identifies our two native input sections
// even after stripping. Neither word needs a dynamic relocation.
__asm__(".pushsection .packld.early,\"aR\",%progbits\n"
        ".balign 8\n"
        ".quad initialize - .\n"
        ".quad packld_decode_v1 - .\n"
        ".popsection\n");
#endif
__attribute__((section(".init_array.00000"), used))
static void (*const init_hook)(void) = initialize;
#endif
