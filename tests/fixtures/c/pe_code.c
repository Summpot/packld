// Each 32 KiB row has a base relocation and distinct contents. Put them
// in the code section to exercise both sides of a native prefix.
#include <stdint.h>
#include <windows.h>
__asm__(".section .text$rows,\"xr\"\n"
        ".p2align 3\n"
        ".globl rows\n"
        "rows:\n"
        ".set row, 0\n"
        ".rept 256\n"
        ".quad rows\n"
        ".fill 32760,1,row\n"
        ".set row, row+1\n"
        ".endr\n"
        ".globl noise\n"
        "noise:\n"
        ".incbin \"noise.bin\"\n"
        ".section .rdata$one,\"dr\"\n"
        ".globl first_table\n"
        "first_table: .fill 131071,1,0x31\n"
        ".section .rdata$two,\"dr\"\n"
        ".globl second_table\n"
        "second_table: .fill 131089,1,0x42\n");
struct Row {
    const void *base;
    uint8_t bytes[32760];
};
extern const struct Row rows[256];
extern const uint8_t noise[NOISE_LEN];
extern const uint8_t first_table[131071], second_table[131089];

static int check_table(const uint8_t *p, size_t size, uint8_t value) {
    MEMORY_BASIC_INFORMATION info;
    for (size_t i = 0; i < size; ++i)
        if (p[i] != value) return 0;
    for (size_t i = 0; i < size; i += 4096)
        if (!VirtualQuery(p + i, &info, sizeof(info)) || info.Protect != PAGE_READONLY)
            return 0;
    return 1;
}

#ifdef WITH_TLS
static volatile int ready;
static void __stdcall on_tls(void *module, unsigned reason, void *reserved) {
    if (reason == 1 && rows[255].base == rows && rows[255].bytes[0] == 255) ready = 1;
}
#pragma section(".CRT$XLB",read)
__declspec(allocate(".CRT$XLB")) void (__stdcall *const callback)(void *, unsigned, void *) = on_tls;
#pragma comment(linker, "/include:_tls_used")
#pragma comment(linker, "/include:callback")
#endif

int main(void) {
#ifdef WITH_TLS
    if (!ready) return 1;
#endif
    for (int i = 0; i < 256; ++i) {
        if (rows[i].base != rows) return 2;
        for (unsigned j = 0; j < sizeof(rows[i].bytes); ++j) {
            if (rows[i].bytes[j] != i) return 3;
        }
    }
    uint32_t state = 17;
    for (unsigned i = 0; i < sizeof(noise); ++i) {
        state = state * 1664525u + 1013904223u;
        if (noise[i] != (state >> 24)) return 4;
    }
    if (!check_table(first_table, sizeof(first_table), 0x31)) return 5;
    if (!check_table(second_table, sizeof(second_table), 0x42)) return 6;
    return 0;
}
