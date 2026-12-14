#if defined(_WIN32)
#define SEGMENT ".rdata$"
#else
#define SEGMENT ".rodata."
#endif

#if defined(__ELF__) && defined(__aarch64__)
enum { width = 65536 };
#else
enum { width = 32768 };
#endif

#ifdef GROUP_MAIN
#define TABLE(name, value) extern const unsigned char name[width]
#else
#define TABLE(name, value)                                                     \
    __attribute__((section(SEGMENT #name))) const unsigned char name[width] = { \
        [0] = value, [width - 1] = value + 1                                    \
    }
#endif

TABLE(keys, 1);
TABLE(offsets, 2);
TABLE(values, 3);
TABLE(rows, 4);
TABLE(columns, 5);
TABLE(types, 6);
TABLE(tokens, 7);
TABLE(states, 8);

#ifdef GROUP_MAIN
int main(void) {
    const unsigned char *tables[] = {
        keys, offsets, values, rows, columns, types, tokens, states
    };
    for (unsigned i = 0; i < 8; ++i) {
        if (tables[i][0] != i + 1 || tables[i][width - 1] != i + 2) return 1;
        for (unsigned j = 1; j < width - 1; ++j)
            if (tables[i][j]) return 2;
    }
    return 0;
}
#endif
