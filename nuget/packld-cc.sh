#!/bin/sh
set -eu

# LinkNative passes the selected compiler driver and symbol settings.
if [ "$1" = --packld-nativeaot ]; then
    export PACKLD_AOT_CC="${PACKLD_REAL_LINKER:-$2}" PACKLD_AOT_OUTPUT="$3"
    export PACKLD_AOT_OBJCOPY="$4" PACKLD_AOT_SYMBOLS="$5"
    shift 5
    export PACKLD_FLAVOR=cc PACKLD_DATA="${PACKLD_DATA:-off}"
    export PACKLD_REAL_LINKER="$0"
    exec "${0%/*}/packld" "$@"
fi

# objcopy must finish before packld changes the ELF section layout.
"$PACKLD_AOT_CC" "$@"
if [ -n "$PACKLD_AOT_OBJCOPY" ]; then
    if [ -n "$PACKLD_AOT_SYMBOLS" ]; then
        "$PACKLD_AOT_OBJCOPY" --only-keep-debug "$PACKLD_AOT_OUTPUT" "$PACKLD_AOT_SYMBOLS"
    fi
    "$PACKLD_AOT_OBJCOPY" --strip-debug --strip-unneeded "$PACKLD_AOT_OUTPUT"
    if [ -n "$PACKLD_AOT_SYMBOLS" ]; then
        "$PACKLD_AOT_OBJCOPY" --add-gnu-debuglink="$PACKLD_AOT_SYMBOLS" "$PACKLD_AOT_OUTPUT"
    fi
fi
