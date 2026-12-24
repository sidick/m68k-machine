#!/usr/bin/env bash
# Rebuilds m68k/pcie-library/pcie.library and m68k/pcie-library/PCIEProbe
# -- the OpenPCI v3 / bcmpcie-compatible bus library for the pcibridge
# card's product-7 personality, and its probe tool (docs/pcie-library.md).
#
# NOT part of the Rust build and NOT run by CI. Run by hand after editing
# the sources, then check in the rebuilt binaries (this project's
# committed-binary policy; see build-prometheus-library.sh).
#
# TOOLCHAIN: this is the first guest binary built with the AmigaDev 16.2
# GCC rather than bebbo's GCC 6.5 under /opt/amiga/bin. The committed
# binaries are rc28 builds. /opt/m68k-amigaos-gcc-16.2 is a symlink to
# whichever release candidate is current, and each one emits different
# bytes, so a rebuild after a toolchain update changes the binaries
# without any source change. Override with $M68K_CC. The script refuses
# to guess: it prints which compiler it is using, and the verification
# below checks the *output*, not the compiler's good intentions.
#
# ROM-SAFETY IS CHECKED, NOT ASSUMED (docs/pcie-library.md section 2): the
# library's object files must contain no .data and no .bss at all.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC_DIR="$REPO_ROOT/m68k/pcie-library"
LIB_OUT="$SRC_DIR/pcie.library"
PROBE_OUT="$SRC_DIR/PCIEProbe"

CC="${M68K_CC:-}"
if [ -z "$CC" ]; then
    for candidate in \
        /opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc \
        "$(command -v m68k-amigaos-gcc 2>/dev/null || true)" \
        /opt/amiga/bin/m68k-amigaos-gcc
    do
        if [ -n "$candidate" ] && [ -x "$candidate" ]; then
            CC="$candidate"
            break
        fi
    done
fi
if [ -z "$CC" ] || [ ! -x "$CC" ]; then
    echo "error: no m68k-amigaos-gcc found; set \$M68K_CC" >&2
    exit 1
fi
echo "compiler: $CC ($("$CC" --version | head -1))"

TOOLDIR="$(dirname "$CC")"
SIZE="$TOOLDIR/m68k-amigaos-size"
[ -x "$SIZE" ] || SIZE="$(command -v m68k-amigaos-size)"

# -I prometheus-library: pcibridge_card.h, the register offsets shared by
# every guest half (fixed seam, not edited here).
CFLAGS=(-std=c99 -O2 -Wall -Wextra -Werror -mcpu=68020 -noixemul \
        -fomit-frame-pointer \
        -I"$SRC_DIR/include" -I"$REPO_ROOT/m68k/prometheus-library" \
        -I"$SRC_DIR")

BUILD="$SRC_DIR/.build"
rm -rf "$BUILD"
mkdir -p "$BUILD"
trap 'rm -rf "$BUILD"' EXIT

# --- the library: AUTOINIT-less Resident, no C runtime, no libraries ----
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/libstart.S" -o "$BUILD/libstart.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/pcie_asm.S" -o "$BUILD/pcie_asm.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/pcie_library.c" -o "$BUILD/pcie_library.o"
"$CC" -noixemul -mcpu=68020 -nostartfiles -nostdlib -o "$LIB_OUT" \
    "$BUILD/libstart.o" "$BUILD/pcie_library.o" "$BUILD/pcie_asm.o"

# --- the probe: a normal CLI program (libnix startup) --------------------
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/pcieprobe.c" -o "$BUILD/pcieprobe.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/pcieprobe_int.S" -o "$BUILD/pcieprobe_int.o"

# debug.lib (KPrintF) lives under its native Amiga name in the NDK libs
# dir; amiga.lib supplies the LVO symbols it references.
NDK_LIBS="$TOOLDIR/../m68k-amigaos/ndk/lib/libs"
if [ ! -d "$NDK_LIBS" ]; then
    echo "error: NDK libs dir not found at $NDK_LIBS (needed for debug.lib)" >&2
    exit 1
fi
NDK_LIBS="$(cd "$NDK_LIBS" && pwd)"
"$CC" -noixemul -mcpu=68020 -o "$PROBE_OUT" \
    "$BUILD/pcieprobe.o" "$BUILD/pcieprobe_int.o" \
    -L"$NDK_LIBS" -l:debug.lib -lamiga

# --- Verify positively. -------------------------------------------------

check_hunk() {
    local f="$1" magic
    magic=$(od -An -t x1 -N 4 "$f" | tr -d ' \n')
    if [ "$magic" != "000003f3" ]; then
        echo "error: $f does not start with hunk magic 0x000003F3 (got 0x$magic)" >&2
        exit 1
    fi
    echo "verified: $f is a hunk executable ($(wc -c < "$f" | tr -d ' ') bytes)"
}
check_hunk "$LIB_OUT"
check_hunk "$PROBE_OUT"

# ROMTag word on an even offset (exec only recognises it on a word boundary).
if ! od -An -v -t x1 "$LIB_OUT" | tr -s ' \n' ' ' | tr -d ' ' \
        | grep -qiE '^([0-9a-f]{4})*4afc'; then
    echo "error: $LIB_OUT has no RTC_MATCHWORD (0x4AFC) on a word boundary" >&2
    exit 1
fi
echo "verified: RTC_MATCHWORD (0x4AFC) present on a word boundary"

for name in pcie.library bcmpcie.library; do
    if ! strings "$LIB_OUT" | grep -q "$name"; then
        echo "error: $LIB_OUT does not contain the string \"$name\"" >&2
        exit 1
    fi
done
echo "verified: both library names present"

# ROM safety: no writable data of any kind in the library's objects.
for o in libstart pcie_asm pcie_library; do
    row=$("$SIZE" "$BUILD/$o.o" | tail -1)
    data=$(echo "$row" | awk '{print $2}')
    bss=$(echo "$row" | awk '{print $3}')
    if [ "$data" != "0" ] || [ "$bss" != "0" ]; then
        echo "error: $o.o has writable data (data=$data bss=$bss) -- not ROM-safe" >&2
        exit 1
    fi
done
echo "verified: ROM-safe -- no .data/.bss in any library object"

# The final executable must be a single code hunk too (no DATA/BSS hunk
# ids 0x3EA/0x3EB in the hunk stream). Cheap structural walk in python.
python3 - "$LIB_OUT" <<'PY'
import struct, sys
b = open(sys.argv[1], 'rb').read()
w = lambda i: struct.unpack('>I', b[i:i+4])[0]
assert w(0) == 0x3F3
i = 4
while w(i) != 0:                       # resident library names
    i += 4 + 4 * w(i)
i += 4
table, first, last = w(i), w(i+4), w(i+8)
i += 12 + 4 * (last - first + 1)
kinds = []
while i < len(b):
    t = w(i) & 0x3FFFFFFF
    i += 4
    if t in (0x3E9, 0x3EA):            # CODE / DATA
        kinds.append(t); i += 4 + 4 * (w(i) & 0x3FFFFFFF)
    elif t == 0x3EB:                   # BSS
        kinds.append(t); i += 4
    elif t == 0x3EC:                   # RELOC32
        while w(i) != 0:
            i += 8 + 4 * w(i)
        i += 4
    elif t == 0x3F2:                   # END
        pass
    elif t == 0x3F0:                   # SYMBOL: (namelen, name, value)*, 0
        while w(i) != 0:
            i += 4 + 4 * (w(i) & 0xFFFFFF) + 4
        i += 4
    elif t == 0x3F1:                   # DEBUG: length in words
        i += 4 + 4 * w(i)
    else:
        sys.exit("unexpected hunk type 0x%X" % t)
bad = [k for k in kinds if k != 0x3E9]
if bad:
    sys.exit("final library has non-CODE hunks: %s" % [hex(k) for k in bad])
print("verified: final library is %d CODE hunk(s), no DATA/BSS" % len(kinds))
PY

if ! strings "$PROBE_OUT" | grep -q "PCIEPROBE result"; then
    echo "error: $PROBE_OUT does not contain \"PCIEPROBE result\"" >&2
    exit 1
fi
echo "verified: probe carries its verdict marker"
echo "all checks passed"
