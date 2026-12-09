#!/usr/bin/env bash
# Rebuilds m68k/sataprobe/SataProbe (docs/pcie-library.md section 14) with
# the AmigaDev 16.2 GCC. The built binary is committed beside the source,
# like every other guest binary here.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_DIR="$REPO_ROOT/m68k/sataprobe"
OUT="$SRC_DIR/SataProbe"

CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
[ -x "$CC" ] || { echo "error: $CC not found; set \$M68K_CC" >&2; exit 1; }
TOOLDIR="$(dirname "$CC")"
NDK_LIBS="$(cd "$TOOLDIR/../m68k-amigaos/ndk/lib/libs" && pwd)"

"$CC" -std=c99 -O2 -Wall -Wextra -Werror -mcpu=68020 -noixemul \
    -fomit-frame-pointer -o "$OUT" "$SRC_DIR/sataprobe.c" \
    -L"$NDK_LIBS" -l:debug.lib -lamiga

magic=$(od -An -t x1 -N 4 "$OUT" | tr -d ' \n')
[ "$magic" = "000003f3" ] || { echo "error: $OUT is not a hunk executable (0x$magic)" >&2; exit 1; }
echo "verified: $OUT is a hunk executable ($(wc -c < "$OUT" | tr -d ' ') bytes)"
