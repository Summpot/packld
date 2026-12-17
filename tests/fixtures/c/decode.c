// Each block includes the expected output and whether decoding should succeed.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef PACKLD_STUB_SINGLE
#define packld_decode_v1 pk_plz_compact
__attribute__((sysv_abi))
#endif
int packld_decode_v1(unsigned char *, size_t, const unsigned char *, size_t);

int main(int argc, char **argv) {
    assert(argc == 2);
    FILE *input = fopen(argv[1], "rb");
    assert(input);
    uint32_t hdr[3];
    while (fread(hdr, sizeof(hdr), 1, input) == 1) {
        size_t raw = hdr[0], len = hdr[1];
        unsigned char *src = malloc(len);
        unsigned char *expected = malloc(raw);
        unsigned char *buf = malloc(raw + 64);
        assert(src && expected && buf);
        assert(fread(src, 1, len, input) == len);
        assert(fread(expected, 1, raw, input) == raw);
        memset(buf, 0xa5, raw + 64);
        int ok = packld_decode_v1(buf + 32, raw, src, len);
        if (ok != (int)hdr[2]) {
            fprintf(stderr, "PLZ block raw=%zu stored=%zu expected=%u decoded=%d\n",
                    raw, len, hdr[2], ok);
            return 1;
        }
        if (ok) assert(!memcmp(buf + 32, expected, raw));
        for (size_t i = 0; i < 32; ++i) {
            assert(buf[i] == 0xa5 && buf[32 + raw + i] == 0xa5);
        }
        free(buf);
        free(expected);
        free(src);
    }
    assert(feof(input));
    fclose(input);
    return 0;
}
