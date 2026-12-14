#include <stdint.h>

#ifdef _WIN32
#define SEGMENT ".section .text$calls,\"xr\"\n"
#define TABLE(s) ".section .rdata$" s ",\"dr\"\n"
#else
#define SEGMENT ".section .text.calls,\"ax\",%progbits\n"
#define TABLE(s) ".section .rodata." s ",\"a\",%progbits\n"
#endif

// Synthetic code bytes are read as data. This also checks false positives,
// including partial instructions at the edges of independently decoded blocks.
__asm__(SEGMENT
        ".p2align 4\n"
        ".globl branches\n"
        "branches:\n"
        ".incbin \"branches.bin\"\n"
        TABLE("numbers")
        ".p2align 4\n"
        ".globl numbers\n"
        "numbers: .incbin \"numbers.bin\"\n"
        TABLE("uniform")
        ".p2align 4\n"
        ".globl uniform\n"
        "uniform: .fill 65536,1,0x29\n");
extern const uint8_t branches[BRANCH_LEN];
extern const uint32_t numbers[NUMBER_LEN];
extern const uint8_t uniform[65536];

int main(void) {
    for (uint32_t i = 0; i < NUMBER_LEN; ++i)
        if (numbers[i] != i * 0x9e3779b9u) return 2;
    for (unsigned i = 0; i < sizeof(uniform); ++i)
        if (uniform[i] != 0x29) return 3;
    uint32_t hash = 0;
    for (unsigned i = 0; i < sizeof(branches); ++i)
        hash = hash * 31 + branches[i];
    return hash == BRANCH_HASH ? 0 : 1;
}
