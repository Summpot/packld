#include <stdint.h>

struct Row {
    const uint8_t *first;
    int32_t relative;
    uint32_t rva;
    int64_t last;
    uint8_t fill[104];
};

extern const struct Row fields[2048];
extern const struct {
    const uint8_t *first;
    uint8_t data[49152];
    int32_t relative;
    uint32_t check;
    uint8_t tail[49144];
    const uint8_t *last;
} other;
extern const uint8_t marker[];
#ifdef _WIN32
extern const uint8_t __ImageBase[];
#endif

int main(void) {
    if (other.first != marker + 2 || other.last != marker || other.tail[49143] != 0x43)
        return 6;
    if ((uintptr_t)&other.relative + other.relative != (uintptr_t)(marker + 1)
        || other.check != 0x12345678) return 7;
    for (int i = 0; i < 2048; ++i) {
        const struct Row *r = &fields[i];
        if (r->first != marker + 1 || *r->first != 71) return 1;
        if ((uintptr_t)&r->relative + r->relative != (uintptr_t)(marker + 2)) return 2;
#ifdef _WIN32
        if ((uintptr_t)__ImageBase + r->rva != (uintptr_t)(marker + 3)) return 3;
        if ((uintptr_t)r->last != (uintptr_t)(marker + 3)) return 4;
#else
        if (r->rva != 0x12345678) return 3;
        if ((uintptr_t)&r->last + r->last != (uintptr_t)(marker + 3)) return 4;
#endif
        for (unsigned j = 0; j < sizeof r->fill; ++j)
            if (r->fill[j] != 0x52) return 5;
    }
    return 0;
}
