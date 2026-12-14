#include <stdint.h>
#include <string.h>

// misa77 Light stores tokens forward, literal runs backward and the suffix verbatim.
int packld_decode_v1(unsigned char *out, size_t size, const unsigned char *src, size_t len) {
    uint64_t declared, suffix;
    if (len < 16 || size <= 32) return 0;
    __builtin_memcpy(&declared, src, 8);
    __builtin_memcpy(&suffix, src + 8, 8);
    if (declared != size || suffix < 32 || suffix > size || suffix > len - 16) return 0;
    size_t token = 16, lit = len - suffix, off = 0, end = size - suffix;
    while (token < lit) {
        if (lit - token < 3) return 0;
        unsigned code = src[token++];
        size_t distance = 33 + src[token] + ((unsigned)src[token + 1] << 8);
        token += 2;
        size_t count = code >> 5, match = (code & 31) + 3;
        if (count == 7) {
            unsigned extra;
            do {
                if (token == lit) return 0;
                extra = src[token++];
                count += extra;
            } while (extra == 255);
        }
        if (count > lit - token || count > end - off || match < 4 || match > 32) return 0;
        lit -= count;
        __builtin_memcpy(out + off, src + lit, count);
        off += count;
        if (distance > off || match > end - off) return 0;
        __builtin_memcpy(out + off, out + off - distance, match);
        off += match;
    }
    if (off != end) return 0;
    __builtin_memcpy(out + off, src + len - suffix, suffix);
    return 1;
}

int packld_decode_ws(
    unsigned char *out,
    size_t size,
    const unsigned char *src,
    size_t len,
    void *ws,
    size_t ws_len
) {
    (void)ws;
    (void)ws_len;
    return packld_decode_v1(out, size, src, len);
}
