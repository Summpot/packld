#include <stdint.h>

#if defined(_MSC_VER)
#pragma section(".packld", read)
#define ASSET __declspec(allocate(".packld"))
#else
#define ASSET __attribute__((section(".packld"), aligned(64)))
#endif

ASSET const uint8_t catalog[2097201] = { 0x71, 0x82, 0x93, 0xa4 };
const uint8_t *get_catalog(void) {
    return catalog;
}
