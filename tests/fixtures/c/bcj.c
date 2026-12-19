#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include "blocks.h"

int packld_decode_v1(uint8_t *out, size_t size, const uint8_t *src, size_t len) {
    (void)out;
    (void)size;
    (void)src;
    (void)len;
    return 0;
}

void *pk_scratch_alloc(void *ctx, size_t len) { (void)ctx; return malloc(len); }
void pk_scratch_free(void *ctx, void *ptr, size_t len) { (void)ctx; (void)len; free(ptr); }

#ifdef PACKLD_TEST_ARM_BCJ
void pk_unbcj(uint8_t *, size_t, const uint8_t *, size_t, void *);
#else
void pk_unsplit_x64(uint8_t *, size_t, size_t, const uint8_t *, size_t, const uint8_t *, size_t);
#endif

int main(int argc, char **argv) {
    if (argc != 3) return 1;
    FILE *input = fopen(argv[1], "rb");
    FILE *output = fopen(argv[2], "wb");
    if (!input || !output) return 1;
    uint32_t length;
    while (fread(&length, sizeof(length), 1, input)) {
#ifdef PACKLD_TEST_ARM_BCJ
        uint8_t *bytes = malloc(length + 1);
        if (!bytes || fread(bytes, 1, length, input) != length) return 1;
        pk_unbcj(bytes, length, NULL, 0, NULL);
        if (fwrite(bytes, 1, length, output) != length) return 1;
        free(bytes);
#else
        uint32_t m_raw, t_raw, d_raw;
        if (!fread(&m_raw, 4, 1, input) || !fread(&t_raw, 4, 1, input) || !fread(&d_raw, 4, 1, input))
            return 1;
        uint8_t *out = malloc(length + 1);
        uint8_t *t_buf = malloc(t_raw + 1);
        uint8_t *d_buf = malloc(d_raw + 1);
        if (!out || !t_buf || !d_buf) return 1;
        if (fread(out + (length - m_raw), 1, m_raw, input) != m_raw) return 1;
        if (fread(t_buf, 1, t_raw, input) != t_raw) return 1;
        if (fread(d_buf, 1, d_raw, input) != d_raw) return 1;
        pk_unsplit_x64(out, length, m_raw, t_buf, t_raw, d_buf, d_raw);
        if (fwrite(out, 1, length, output) != length) return 1;
        free(d_buf);
        free(t_buf);
        free(out);
#endif
    }
    return !feof(input) || fclose(input) || fclose(output);
}
