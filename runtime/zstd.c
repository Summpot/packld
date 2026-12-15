// The one-shot decoder uses a static workspace, never a process allocator.
#include "early.h"
#ifdef PACKLD_LOCAL_MEMOPS
// Route Zstd's explicit builtins through the same early-call helpers.
#include "common/zstd_deps.h"
#undef ZSTD_memcpy
#undef ZSTD_memmove
#undef ZSTD_memset
#define ZSTD_memcpy memcpy
#define ZSTD_memmove memmove
#define ZSTD_memset memset
#endif
#define ZSTD_STATIC_LINKING_ONLY
#define ZSTD_TRACE 0
#include "zstd_namespace.h"
#define ZSTD_DISABLE_ASM 1
#define ZSTD_DISABLE_DEPRECATE_WARNINGS
#define ZSTD_LEGACY_SUPPORT 0
#define ZSTD_STRIP_ERROR_STRINGS 1
#define ZSTD_FORCE_DECOMPRESS_SEQUENCES_SHORT 1
#define DYNAMIC_BMI2 0
#define HUF_FORCE_DECOMPRESS_X1 1
#define XXH_PRIVATE_API
#define ZSTDLIB_VISIBLE static
#define ZSTDERRORLIB_VISIBLE static
#define DEBUGLEVEL 0
#include "common/debug.c"
#include "common/entropy_common.c"
#include "common/error_private.c"
// The public definitions above use private names. The internal headers
// below supply their own inline aliases.
#undef FSE_isError
#undef HUF_isError
#include "common/fse_decompress.c"
#include "common/zstd_common.c"
#include "decompress/huf_decompress.c"
#include "decompress/zstd_ddict.c"
#include "decompress/zstd_decompress.c"
#include "decompress/zstd_decompress_block.c"

#ifndef PACKLD_STUB_BUILD
int packld_decode_v1(unsigned char *out, size_t size, const unsigned char *src, size_t len) {
    static ZSTD_DCtx workspace;
    ZSTD_DCtx *ctx = ZSTD_initStaticDCtx(&workspace, sizeof(workspace));
    return ctx && ZSTD_decompressDCtx(ctx, out, size, src, len) == size;
}
#endif

size_t packld_zstd_ws_size(void) {
    return sizeof(ZSTD_DCtx);
}

int packld_decode_ws(
    unsigned char *out,
    size_t size,
    const unsigned char *src,
    size_t len,
    void *ws,
    size_t ws_len
) {
    ZSTD_DCtx *ctx = ZSTD_initStaticDCtx(ws, ws_len);
    return ctx && ZSTD_decompressDCtx(ctx, out, size, src, len) == size;
}
