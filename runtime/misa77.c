#include <stdint.h>
#include "early.h"

// misa77 Light stores tokens forward and literal runs backward. Every
// block ends in at least 32 literal bytes. This lets us use fixed-width
// copies. Later tokens or the tail overwrite any bytes past the cursor.
int packld_decode_v1(unsigned char *out, size_t size, const unsigned char *src, size_t len) {
    uint64_t declared, suffix;
    if (len < 16 || size <= 32) return 0;
    __builtin_memcpy(&declared, src, 8);
    __builtin_memcpy(&suffix, src + 8, 8);
    // The enclosing format uses u32 block lengths. The extension sum below
    // (at most 255 * len + 7) therefore fits in a 64-bit size_t.
    if (len > UINT32_MAX || declared != size || suffix < 32 || suffix > size || suffix > len - 16)
        return 0;
    size_t token = 16, lit = len - suffix, off = 0, end = size - suffix;
    while (token < lit) {
        if (lit - token < 3) return 0;
        // The fourth byte is either the first length extension or ignored.
        // Even the final token has the literal suffix behind it.
        uint32_t word;
        __builtin_memcpy_inline(&word, src + token, 4);
        size_t distance = 33 + ((word >> 8) & 0xffff);
        size_t count = (word >> 5) & 7, match = (word & 31) + 3;
        unsigned extra = word >> 24;
        token += 3 + (count == 7);
        count += count == 7 ? extra : 0;
        if (__builtin_expect(count == 262, 0)) {
            do {
                if (token >= lit) return 0;
                extra = src[token++];
                count += extra;
            } while (extra == 255);
        }
        if (match < 4 || match > 32 || token > lit || count > lit - token ||
            count + match > end - off) {
            return 0;
        }
        lit -= count;
        size_t at = off + count;
        if (distance > at) return 0;
        // Both cursors stay at least 32 bytes before their buffer ends.
        __builtin_memcpy_inline(out + off, src + lit, 32);
        if (__builtin_expect(count > 32, 0)) {
            for (size_t j = 32; j < count; j += 32)
                __builtin_memcpy_inline(out + off + j, src + lit + j, 32);
        }
        // The minimum distance (33) exceeds the width of this copy (32).
        __builtin_memcpy_inline(out + at, out + at - distance, 32);
        off = at + match;
    }
    if (off != end) return 0;
    PACKLD_COPY(out + off, src + len - suffix, suffix);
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
