#!/usr/bin/env bash
# Builds crates/m68k-vp/bench/bench.bin, which examples/bench.rs runs: CoreMark
# (m68k/cpubench/coremark, unchanged) and two programs of the PowerPC's benchmark
# (scripts/build-ppc-bench.sh), for a 68040. The result is committed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

GCC="${GCC:-/opt/amiga/bin/m68k-amigaos-gcc}"
SRC=crates/m68k-vp/bench
PPC=crates/ppc-vp/bench
MARK=m68k/cpubench/coremark
OUT="$SRC/bench.bin"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/m68k-bench.XXXXXX")"
trap 'rm -rf "${TMP:?}"' EXIT

CFLAGS=(-m68040 -m68881 -O2 -ffreestanding -noixemul -fomit-frame-pointer -w
        -DTOTAL_DATA_SIZE=2000 -include "$PPC/port.h" -I"$MARK")
"$GCC" "${CFLAGS[@]}" -c "$SRC/start.c" -o "$TMP/start.o"
for f in core_list_join core_matrix core_state core_util; do
    "$GCC" "${CFLAGS[@]}" -c "$MARK/$f.c" -o "$TMP/$f.o"
done
"$GCC" "${CFLAGS[@]}" -Dmain=coremark_main -c "$MARK/core_main.c" -o "$TMP/core_main.o"
"$GCC" "${CFLAGS[@]}" -c "$PPC/bench.c" -o "$TMP/bench.o"
"$GCC" -m68040 -m68881 -noixemul -nostdlib -s -o "$TMP/bench.exe" \
    "$TMP/start.o" "$TMP/bench.o" "$TMP"/core_*.o -lgcc

# One flat piece at 0x10000, .bss included, so that there is nothing to load.
python3 -I - "$TMP/bench.exe" 0x10000 "$OUT" <<'END'
import struct, sys
d = open(sys.argv[1], 'rb').read(); base = int(sys.argv[2], 0)
pos = 0
def u32():
    global pos
    v = struct.unpack_from('>I', d, pos)[0]; pos += 4; return v
assert u32() == 0x3F3
assert u32() == 0
n = u32(); first = u32(); last = u32()
sizes = [(u32() & 0x3FFFFFFF) * 4 for _ in range(n)]
addr = []; a = base
for s in sizes: addr.append(a); a += (s + 3) & ~3
img = bytearray(a - base)
h = 0; cur = -1
while pos < len(d):
    t = u32() & 0x3FFFFFFF
    if t in (0x3E9, 0x3EA):
        cur += 1; ln = u32() * 4; img[addr[cur]-base:addr[cur]-base+ln] = d[pos:pos+ln]; pos += ln
    elif t == 0x3EB:
        cur += 1; u32()
    elif t == 0x3EC:
        while True:
            c = u32()
            if c == 0: break
            tgt = u32()
            for _ in range(c):
                off = u32(); o = addr[cur] - base + off
                v = struct.unpack_from('>I', img, o)[0]; struct.pack_into('>I', img, o, (v + addr[tgt]) & 0xFFFFFFFF)
    elif t == 0x3FC:
        while True:
            c = struct.unpack_from('>H', d, pos)[0]; pos += 2
            if c == 0: break
            tgt = struct.unpack_from('>H', d, pos)[0]; pos += 2
            for _ in range(c):
                off = struct.unpack_from('>H', d, pos)[0]; pos += 2; o = addr[cur] - base + off
                v = struct.unpack_from('>I', img, o)[0]; struct.pack_into('>I', img, o, (v + addr[tgt]) & 0xFFFFFFFF)
        pos = (pos + 3) & ~3
    elif t == 0x3F2: pass
    elif t == 0x3F0:
        while True:
            l = u32()
            if l == 0: break
            pos += l * 4 + 4
    elif t == 0x3F1: pos += u32() * 4
    else: raise SystemExit(f'hunk {t:#x} at {pos}')
open(sys.argv[3], 'wb').write(img)
print(f"built {sys.argv[3]}: {len(img)} bytes")
END
