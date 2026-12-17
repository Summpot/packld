#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#ifdef PACKLD_TEST_ASM_BCJ
__attribute__((sysv_abi))
#endif
void pk_unbcj(uint8_t *, size_t);

int main(int argc, char **argv) {
    if (argc != 3) return 1;
    FILE *input = fopen(argv[1], "rb");
    FILE *output = fopen(argv[2], "wb");
    if (!input || !output) return 1;
    uint32_t length;
    while (fread(&length, sizeof(length), 1, input)) {
        uint8_t *bytes = malloc(length + 1);
        if (!bytes || fread(bytes, 1, length, input) != length) return 1;
        pk_unbcj(bytes, length);
        if (fwrite(bytes, 1, length, output) != length) return 1;
        free(bytes);
    }
    return !feof(input) || fclose(input) || fclose(output);
}
