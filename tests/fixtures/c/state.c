#include <stdint.h>

#if defined(_MSC_VER)
#pragma section(".packld", read)
#pragma section(".data$catalog", read, write)
#define IMMUTABLE __declspec(allocate(".packld"))
#define MUTABLE __declspec(allocate(".data$catalog"))
#else
#define IMMUTABLE __attribute__((section(".packld")))
#define MUTABLE __attribute__((section(".data.catalog")))
#endif

IMMUTABLE const uint8_t messages[131077] = { 23, 19, 44 };
MUTABLE uint8_t cache[131081] = { 9, 8, 7, 6 };
