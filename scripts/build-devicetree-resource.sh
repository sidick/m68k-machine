#!/usr/bin/env bash
# Rebuilds m68k/devicetree-resource/devicetree.resource and DTProbe
# (docs/devicetree-resource.md, GitHub issue #19) with the AmigaDev 16.2 GCC.
# The committed binaries are rc28 builds. /opt/m68k-amigaos-gcc-16.2 is a
# symlink to whichever release candidate is current, and each one emits
# different bytes, so a rebuild after a toolchain update changes the
# binaries (and assets/dt-rom/) without any source change.
# The built binaries are committed beside the source, like every other guest
# binary here; assets/dt-rom/ embeds the resource, rebuilt by
# scripts/build-dt-rom.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_DIR="$REPO_ROOT/m68k/devicetree-resource"
RES_OUT="$SRC_DIR/devicetree.resource"
PROBE_OUT="$SRC_DIR/DTProbe"

CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
[ -x "$CC" ] || { echo "error: $CC not found; set \$M68K_CC" >&2; exit 1; }
TOOLDIR="$(dirname "$CC")"
SIZE="$TOOLDIR/m68k-amigaos-size"
NDK_LIBS="$(cd "$TOOLDIR/../m68k-amigaos/ndk/lib/libs" && pwd)"

CFLAGS=(-std=c99 -O2 -Wall -Wextra -Werror -mcpu=68020 -noixemul
        -fomit-frame-pointer -I"$SRC_DIR" -I"$SRC_DIR/include"
        -I"$REPO_ROOT/m68k/prometheus-library")

BUILD="$SRC_DIR/.build"
rm -rf "$BUILD"
mkdir -p "$BUILD"
trap 'rm -rf "$BUILD"' EXIT

# The resource: Resident only, no C runtime, no libraries.
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/libstart.S" -o "$BUILD/libstart.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/dt_asm.S" -o "$BUILD/dt_asm.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/devicetree_resource.c" -o "$BUILD/devicetree_resource.o"
"$CC" -noixemul -mcpu=68020 -nostartfiles -nostdlib -o "$RES_OUT" \
    "$BUILD/libstart.o" "$BUILD/devicetree_resource.o" "$BUILD/dt_asm.o"

# The probe: a normal CLI program.
"$CC" "${CFLAGS[@]}" -c "$SRC_DIR/dtprobe.c" -o "$BUILD/dtprobe.o"
"$CC" -noixemul -mcpu=68020 -o "$PROBE_OUT" "$BUILD/dtprobe.o" \
    -L"$NDK_LIBS" -l:debug.lib -lamiga

for f in "$RES_OUT" "$PROBE_OUT"; do
    magic=$(od -An -t x1 -N 4 "$f" | tr -d ' \n')
    [ "$magic" = "000003f3" ] || { echo "error: $f is not a hunk executable (0x$magic)" >&2; exit 1; }
    echo "verified: $f is a hunk executable ($(wc -c < "$f" | tr -d ' ') bytes)"
done

od -An -v -t x1 "$RES_OUT" | tr -s ' \n' ' ' | tr -d ' ' | grep -qiE '^([0-9a-f]{4})*4afc' \
    || { echo "error: no RTC_MATCHWORD on a word boundary" >&2; exit 1; }
strings "$RES_OUT" | grep -q "devicetree.resource" || { echo "error: resource name missing" >&2; exit 1; }
echo "verified: RTC_MATCHWORD on a word boundary, resource name present"

# ROM safety: no writable data in any resource object.
for o in libstart dt_asm devicetree_resource; do
    row=$("$SIZE" "$BUILD/$o.o" | tail -1)
    data=$(echo "$row" | awk '{print $2}'); bss=$(echo "$row" | awk '{print $3}')
    if [ "$data" != "0" ] || [ "$bss" != "0" ]; then
        echo "error: $o.o has writable data (data=$data bss=$bss) -- not ROM-safe" >&2
        exit 1
    fi
done
echo "verified: ROM-safe -- no .data/.bss in any resource object"

# The final file must be a single CODE hunk (no DATA/BSS hunks).
python3 -I - "$RES_OUT" <<'PY'
import struct, sys
b = open(sys.argv[1], 'rb').read()
w = lambda i: struct.unpack('>I', b[i:i+4])[0]
assert w(0) == 0x3F3
i = 4
while w(i) != 0:
    i += 4 + 4 * w(i)
i += 4
first, last = w(i+4), w(i+8)
i += 12 + 4 * (last - first + 1)
kinds = []
while i < len(b):
    t = w(i) & 0x3FFFFFFF
    i += 4
    if t in (0x3E9, 0x3EA):
        kinds.append(t); i += 4 + 4 * (w(i) & 0x3FFFFFFF)
    elif t == 0x3EB:
        kinds.append(t); i += 4
    elif t == 0x3EC:
        while w(i) != 0:
            i += 8 + 4 * w(i)
        i += 4
    elif t == 0x3F2:
        pass
    elif t == 0x3F0:
        while w(i) != 0:
            i += 4 + 4 * (w(i) & 0xFFFFFF) + 4
        i += 4
    elif t == 0x3F1:
        i += 4 + 4 * w(i)
    else:
        sys.exit("unexpected hunk type 0x%X" % t)
bad = [k for k in kinds if k != 0x3E9]
if bad:
    sys.exit("non-CODE hunks: %s" % [hex(k) for k in bad])
print("verified: final resource is %d CODE hunk(s), no DATA/BSS" % len(kinds))
PY
strings "$PROBE_OUT" | grep -q "DTPROBE result" || { echo "error: probe lacks its verdict marker" >&2; exit 1; }
echo "all checks passed"
