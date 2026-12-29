#!/usr/bin/env bash
# Rebuilds m68k/ppcprobe/PPCProbe (docs/powerpc-library-notes.md section 5) with the AmigaDev 16.2 GCC. The
# PowerPC code in it is instruction words, so no PowerPC compiler is needed. The binary is committed.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_DIR="$SCRIPT_DIR/../m68k/ppcprobe"
OUT="$SRC_DIR/PPCProbe"
CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
[ -x "$CC" ] || { echo "error: $CC not found; set \$M68K_CC" >&2; exit 1; }

"$CC" -noixemul -O2 -mcpu=68040 -Wall -Wextra -Werror -Wno-pointer-sign -s -o "$OUT" "$SRC_DIR/ppcprobe.c"

# Absence of complaint is never success on this platform.
MAGIC="$(od -An -t x1 -N 4 "$OUT" | tr -d ' \n')"
[ "$MAGIC" = 000003f3 ] || { echo "error: $OUT is no program (starts with $MAGIC)" >&2; exit 1; }
[ "$(strings "$OUT" | grep -c 'PPCPROBE result')" -ge 1 ] || { echo "error: $OUT has not its texts" >&2; exit 1; }
echo "built $OUT ($(wc -c < "$OUT" | tr -d ' ') bytes)"
