#pragma once
#include <stddef.h>
#include <stdint.h>

// Four run lengths, one match length, four distance rows, align4,
// sixteen inline literal rows and the escape distribution.
typedef struct {
    const uint8_t *map;
    uint32_t slots[9 * 256 + 64 + 16 * 256 + 512];
} PkPlzModel;

int pk_plz_prepare(PkPlzModel *, const uint8_t *, size_t);
int pk_plz_shared(uint8_t *, size_t, const uint8_t *, size_t, size_t, const PkPlzModel *);
int pk_plz_history(uint8_t *, size_t, const uint8_t *, size_t, size_t);
