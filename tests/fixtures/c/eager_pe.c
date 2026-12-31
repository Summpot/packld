#include <windows.h>
#include <psapi.h>
#include <stdint.h>
#include <string.h>

extern IMAGE_DOS_HEADER __ImageBase;

// Keep the pointer table in Stage B. The three marked records go through
// Stage A, with enough incompressible bytes to occupy multiple source pages.
// Match Clang's 16-byte alignment for vector loads from large extern arrays.
__asm__(".section .text$pad,\"xr\"\n"
        ".p2align 4\n.globl pad\npad: .fill 2097152,1,0x33\n"
        ".section .rdata$refs,\"dr\"\n"
        ".p2align 4\n.globl refs\nrefs:\n"
        ".rept 98304\n.quad pad\n.endr\n"
        ".section .packld.a,\"dr\"\n"
        ".globl a\na: .incbin \"noise.bin\"\n.fill 131072,1,0x41\n"
        ".section .packld.b,\"dw\"\n"
        ".globl b\nb: .fill 131076,1,0x42\n"
        ".section .packld.c,\"dr\"\n"
        ".globl c\nc: .fill 131072,1,0x43\n");
extern const uint8_t pad[2097152], a[163840], c[131072];
extern uint8_t b[131076];
extern const uint8_t *const refs[98304];

static DWORD protection(const void *p) {
    MEMORY_BASIC_INFORMATION info;
    return VirtualQuery(p, &info, sizeof(info)) ? info.Protect : 0;
}

static int trimmed(const uint8_t *start, DWORD length) {
    if (length < 8192 || ((uintptr_t)start | length) % 4096) return 0;
    for (DWORD offset = 0; offset < length; offset += 4096) {
        PSAPI_WORKING_SET_EX_INFORMATION page = {0};
        page.VirtualAddress = (void *)(start + offset);
        if (!QueryWorkingSetEx(GetCurrentProcess(), &page, sizeof(page)) ||
            page.VirtualAttributes.Valid) return 0;
    }
    return 1;
}

__declspec(noinline) static void write_byte(volatile uint8_t *p) {
    *p = 0;
}

static int faults(const uint8_t *p) {
    __try {
        write_byte((volatile uint8_t *)p);
    } __except(GetExceptionCode() == EXCEPTION_ACCESS_VIOLATION ?
               EXCEPTION_EXECUTE_HANDLER : EXCEPTION_CONTINUE_SEARCH) {
        return 1;
    }
    return 0;
}

int main(void) {
    const uint8_t *base = (const uint8_t *)&__ImageBase;
    const IMAGE_NT_HEADERS64 *nt = (const void *)(base + __ImageBase.e_lfanew);
    const IMAGE_SECTION_HEADER *sections = IMAGE_FIRST_SECTION(nt);
    const IMAGE_DATA_DIRECTORY *dir = nt->OptionalHeader.DataDirectory;
    int checked = 0;
    for (unsigned i = 0; i < nt->FileHeader.NumberOfSections; ++i) {
        const IMAGE_SECTION_HEADER *s = sections + i;
        if (!memcmp(s->Name, ".pkdata", 8)) {
            DWORD length = (s->Misc.VirtualSize + 4095u) & ~4095u;
            if (!trimmed(base + s->VirtualAddress, length)) return 1;
            checked++;
        }
        if (!memcmp(s->Name, ".pkmeta", 8)) {
            DWORD imports = dir[IMAGE_DIRECTORY_ENTRY_IMPORT].VirtualAddress;
            if (imports < s->VirtualAddress || imports >= s->VirtualAddress + s->Misc.VirtualSize)
                return 1;
        }
        if (!memcmp(s->Name, ".pkld", 6)) {
            if (!trimmed(base + s->VirtualAddress, s->Misc.VirtualSize & ~4095u)) return 2;
            checked++;
        }
    }
    if (checked != 2) return 3;
    // VERSION.dll is delay-loaded in one build. Exercise its first call
    // after checking the working set, along with normal KERNEL32 imports.
    DWORD unused;
    if (!GetFileVersionInfoSizeW(L"kernel32.dll", &unused)) return 4;
    if (protection(pad) != PAGE_EXECUTE_READ || protection(refs) != PAGE_READONLY ||
        protection(base + dir[IMAGE_DIRECTORY_ENTRY_EXCEPTION].VirtualAddress) != PAGE_READONLY)
        return 5;
    for (size_t i = 0; i < sizeof(pad); i++) if (pad[i] != 0x33) return 6;
    for (size_t i = 0; i < 98304; i++) if (refs[i] != pad) return 7;
    uint32_t state = 17;
    for (size_t i = 0; i < sizeof(a); i++) {
        state = state * 1664525u + 1013904223u;
        if (a[i] != (i < 32768 ? state >> 24 : 0x41)) return 8;
    }
    for (size_t i = 0; i < sizeof(c); i++) if (c[i] != 0x43) return 9;
    for (size_t i = 0; i < sizeof(b); i++) if (b[i] != 0x42) return 10;
    if (protection(a) != PAGE_READONLY || protection(c) != PAGE_READONLY ||
        !faults(a) || !faults(c) || !faults((const uint8_t *)refs)) return 11;
    for (size_t i = 0; i < sizeof(b); i += 4096) {
        if (protection(b + i) != PAGE_READWRITE) return 12;
        write_byte(b + i);
        if (b[i]) return 13;
    }
    return 0;
}
