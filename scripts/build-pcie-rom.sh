#!/usr/bin/env bash
# Rebuilds assets/pcie-rom/pcie-diagrom.bin: the pcibridge card's board ROM
# for its pcie personality (docs/pcie-library.md section 10) -- a DiagArea,
# a RAM loader, and the committed m68k/pcie-library/pcie.library packaged as
# a relocatable blob.
#
# NOT part of the Rust build and NOT run by CI: machine-core embeds the
# COMMITTED binary via include_bytes! (pcibridge.rs), the same vendored-
# binary pattern as hostblk's ROM, so cargo build/test need no m68k
# toolchain. Run this after rebuilding pcie.library (scripts/build-pcie-
# library.sh) or editing pcie-diagrom.s, and commit both outputs together:
# the ROM embeds the library, so a library change without a ROM rebuild
# would leave the board shipping stale code. It also builds and embeds the program that
# starts the drivers on the board (m68k/boot-modules, docs/boot-modules.md).
#
# `--check` rebuilds into a scratch directory and fails if the committed ROM
# differs: run it after touching m68k/pcie-library/ to catch a library
# rebuilt without its ROM.
#
# Requires vasm, the AmigaDev GCC and python3.

set -euo pipefail

CHECK=0
if [ "${1:-}" = "--check" ]; then CHECK=1; fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC_DIR="$REPO_ROOT/m68k/pcie-library"
LIB="$SRC_DIR/pcie.library"
OUT_DIR="$REPO_ROOT/assets/pcie-rom"
OUT="$OUT_DIR/pcie-diagrom.bin"

VASM="${VASM:-vasmm68k_mot}"
if ! command -v "$VASM" >/dev/null 2>&1; then
    if [ -x /opt/amiga/bin/vasmm68k_mot ]; then
        VASM=/opt/amiga/bin/vasmm68k_mot
    else
        echo "error: vasmm68k_mot not found; set \$VASM" >&2
        exit 1
    fi
fi
[ -f "$LIB" ] || { echo "error: $LIB not found; run scripts/build-pcie-library.sh" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-pcie-rom.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# 1. library -> blob (python -I: do not import from the source directory)
python3 -I "$SRC_DIR/hunk2blob.py" "$LIB" "$WORK/pcie.blob"

# The loader copies with a 16-bit dbra count: image and relocation count
# must stay below 64K longwords / entries.
python3 -I - "$WORK/pcie.blob" <<'PY'
import struct, sys
magic, image, relocs, resident = struct.unpack('>4sIII', open(sys.argv[1], 'rb').read()[:16])
assert magic == b'PCRB'
assert image < 262144 and relocs < 65536, "image %d / %d relocs exceed the loader's 16-bit loops" % (image, relocs)
assert image % 4 == 0 and resident < image
print("verified: image %d bytes / %d relocations fit the loader's 16-bit loops" % (image, relocs))
PY

# The program that starts the drivers on the board (docs/boot-modules.md), the same way.
CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
[ -x "$CC" ] || { echo "error: $CC not found; set \$M68K_CC" >&2; exit 1; }
MOD_DIR="$REPO_ROOT/m68k/boot-modules"
CFLAGS=(-std=c99 -Os -Wall -Wextra -Werror -mcpu=68020 -noixemul -fomit-frame-pointer
    -fno-tree-loop-distribute-patterns
    -I"$MOD_DIR" -I"$SRC_DIR" -I"$REPO_ROOT/m68k/prometheus-library")
"$CC" "${CFLAGS[@]}" -c "$MOD_DIR/modstart.S" -o "$WORK/modstart.o"
"$CC" "${CFLAGS[@]}" -c "$MOD_DIR/boot_modules.c" -o "$WORK/boot_modules.o"
"$CC" -noixemul -mcpu=68020 -nostartfiles -nostdlib -o "$WORK/modules" "$WORK/modstart.o" "$WORK/boot_modules.o"
python3 -I "$SRC_DIR/hunk2blob.py" "$WORK/modules" "$WORK/modules.blob"

# 2. loader + blobs -> flat ROM. -m68000: runs under any guest CPU model.
cp "$SRC_DIR/pcie-diagrom.s" "$WORK/"
(cd "$WORK" && "$VASM" -Fbin -m68000 -DMODULES=1 -o pcie-diagrom.bin pcie-diagrom.s >/dev/null)
verify_rom() { # path to the ROM to verify
    python3 -I - "$1" "$WORK/pcie.blob" "$REPO_ROOT/crates/machine-core/src/pcibridge.rs" \
        "$SRC_DIR/pcie-diagrom.s" "$WORK/modules.blob" <<'PY'
import re, struct, sys
rom = open(sys.argv[1], 'rb').read()
blob = open(sys.argv[2], 'rb').read()
rs = open(sys.argv[3]).read()
src = open(sys.argv[4]).read()
modules = open(sys.argv[5], 'rb').read()

# DiagArea header: da_Config, da_Flags, da_Size, da_DiagPoint, da_BootPoint,
# da_Name, two reserved words (must be zero).
cfg, flags, size, diag, boot, name, r1, r2 = struct.unpack('>BBHHHHHH', rom[:14])
assert cfg == 0x90, "da_Config %#x" % cfg
assert flags == 0 and name == 0 and r1 == 0 and r2 == 0
assert 14 <= diag < size and 14 <= boot < size and size < len(rom)
print("verified: DiagArea header (da_Size %d, DiagPoint +%d, BootPoint +%d)" % (size, diag, boot))

# The blob is embedded verbatim, long-aligned, after the copied region.
at = rom.find(blob)
assert at >= size and at % 4 == 0 and rom.count(blob) == 1, "blob not embedded once, aligned"
end = (at + len(blob) + 3) & ~3
assert rom[end:] == modules, "what follows is not the module loader's blob"
print("verified: blobs embedded verbatim at +0x%X (%d bytes) and +0x%X (%d bytes), nothing after them"
      % (at, len(blob), end, len(modules)))

# The Resident inside the copied region.
m = re.search(rb'\x4a\xfc', rom[:size])
assert m, "no Resident in the DiagArea copy"
print("verified: Resident (RTC_MATCHWORD) inside the copied region at +0x%X" % m.start())

# ROM_BASE must agree between the loader source, this ROM and pcibridge.rs.
a = int(re.search(r'PCIE_ROM_BASE\s+equ\s+\$([0-9a-fA-F]+)', src).group(1), 16)
b = int(re.search(r'pub const ROM_BASE: u32 = (0x[0-9a-fA-F_]+);', rs).group(1).replace('_', ''), 16)
assert a == b, "ROM_BASE mismatch: loader %#x vs pcibridge.rs %#x" % (a, b)
assert a + len(rom) < 0x800000, "ROM would run into the BAR aperture"
print("verified: ROM_BASE %#x agrees with pcibridge.rs; ROM ends at %#x, below the aperture" % (a, a + len(rom)))
PY
}

# The cross-file checks (ROM_BASE agreement above all) run on the FRESH build
# in both modes, so --check can never say "ok" for a drifted constant.
verify_rom "$WORK/pcie-diagrom.bin"

if [ "$CHECK" = 1 ]; then
    if cmp -s "$WORK/pcie-diagrom.bin" "$OUT"; then
        echo "ok: the committed $OUT matches pcie.library and pcie-diagrom.s"
        exit 0
    fi
    echo "error: the committed $OUT is stale -- it does not match a fresh build of" >&2
    echo "       pcie.library + pcie-diagrom.s; run scripts/build-pcie-rom.sh and commit it" >&2
    exit 1
fi
mkdir -p "$OUT_DIR"
cp "$WORK/pcie-diagrom.bin" "$OUT"
SIZE=$(wc -c < "$OUT" | tr -d ' ')
echo "built $OUT ($SIZE bytes)"
echo "all checks passed"
