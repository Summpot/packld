// Each block includes the expected output and whether decoding should succeed.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef PACKLD_PLZ_LAZY
// The lazy stub uses the SysV convention even in a Win64 image.
// Supply that convention before the runtime's generic declaration.
#if defined(_WIN32) && defined(__x86_64__)
__attribute__((sysv_abi)) int pk_plz_history(uint8_t *, size_t, const uint8_t *, size_t, size_t);
#endif
#include "../../../runtime/plz.c"
#else
#ifdef PACKLD_STUB_SINGLE
#define packld_decode_v1 pk_plz_compact
__attribute__((sysv_abi))
#endif
int packld_decode_v1(unsigned char *, size_t, const unsigned char *, size_t);
#endif

int main(int argc, char **argv) {
    assert(argc == 2);
    FILE *input = fopen(argv[1], "rb");
    assert(input);
    uint32_t hdr[3];
    while (fread(hdr, sizeof(hdr), 1, input) == 1) {
        size_t raw = hdr[0], len = hdr[1];
        size_t prefix = 0;
#ifdef PACKLD_PLZ_LAZY
        uint32_t history;
        assert(fread(&history, sizeof(history), 1, input) == 1);
        prefix = history;
        unsigned char *header = malloc(hdr[2]);
        void *tables = malloc(65536);
        assert(header && tables);
        assert(fread(header, 1, hdr[2], input) == hdr[2]);
        assert(pk_plz_prepare(tables, header, hdr[2]));
        hdr[2] = 1;
#endif
        unsigned char *src = malloc(len);
        unsigned char *expected = malloc(raw);
        unsigned char *buf = malloc(prefix + raw + 64);
        assert(src && expected && buf);
        assert(fread(src, 1, len, input) == len);
        memset(buf, 0xa5, prefix + raw + 64);
        assert(fread(buf + 32, 1, prefix, input) == prefix);
        assert(fread(expected, 1, raw, input) == raw);
#ifdef PACKLD_PLZ_LAZY
        int ok = pk_plz_shared(buf + 32, raw, src, len, prefix, tables);
        free(header);
        free(tables);
#else
        int ok = packld_decode_v1(buf + 32, raw, src, len);
#endif
        if (ok != (int)hdr[2]) {
            fprintf(stderr, "PLZ block raw=%zu stored=%zu expected=%u decoded=%d\n",
                    raw, len, hdr[2], ok);
            return 1;
        }
        if (ok) assert(!memcmp(buf + 32 + prefix, expected, raw));
        for (size_t i = 0; i < 32; ++i) {
            assert(buf[i] == 0xa5 && buf[32 + prefix + raw + i] == 0xa5);
        }
        free(buf);
        free(expected);
        free(src);
    }
    assert(feof(input));
    fclose(input);
    return 0;
}
