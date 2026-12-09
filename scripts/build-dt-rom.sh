#!/usr/bin/env bash
# Rebuilds assets/dt-rom/dt-diagrom.bin: the dtboard card's board ROM
# (docs/devicetree-resource.md section 3) -- a DiagArea, a RAM loader, and
# the committed m68k/devicetree-resource/devicetree.resource packaged as a
# relocatable blob.
#
# The loader is NOT a second copy of the code: it is m68k/pcie-library/
# pcie-diagrom.s -- one source of truth for the load/relocate/free logic that
# a review already hardened -- with only its NAMES rewritten (ROM name,
# messages, the thing it loads). The rewrite is asserted to have happened,
# and the generated source is shown to differ from the original only in
# those names, so a future change to the loader's logic reaches both.
#
# NOT part of the Rust build and NOT run by CI: machine-core embeds the
# COMMITTED binary via include_bytes! (dtboard.rs), so cargo build/test need
# no m68k toolchain. Run this after rebuilding the resource
# (scripts/build-devicetree-resource.sh) or editing the loader, and commit
# the outputs together. `--check` rebuilds into a scratch directory and fails
# if the committed ROM differs.
#
# Requires vasm and python3.

set -euo pipefail

CHECK=0
if [ "${1:-}" = "--check" ]; then CHECK=1; fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

LOADER_SRC="$REPO_ROOT/m68k/pcie-library/pcie-diagrom.s"
H2B="$REPO_ROOT/m68k/pcie-library/hunk2blob.py"
RES="$REPO_ROOT/m68k/devicetree-resource/devicetree.resource"
OUT_DIR="$REPO_ROOT/assets/dt-rom"
OUT="$OUT_DIR/dt-diagrom.bin"

VASM="${VASM:-vasmm68k_mot}"
if ! command -v "$VASM" >/dev/null 2>&1; then
    if [ -x /opt/amiga/bin/vasmm68k_mot ]; then
        VASM=/opt/amiga/bin/vasmm68k_mot
    else
        echo "error: vasmm68k_mot not found; set \$VASM" >&2
        exit 1
    fi
fi
[ -f "$RES" ] || { echo "error: $RES not found; run scripts/build-devicetree-resource.sh" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-dt-rom.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

python3 -I "$H2B" "$RES" "$WORK/dt.blob"

python3 -I - "$WORK/dt.blob" <<'PY'
import struct, sys
magic, image, relocs, resident = struct.unpack('>4sIII', open(sys.argv[1], 'rb').read()[:16])
assert magic == b'PCRB'
assert image < 262144 and relocs < 65536, "exceeds the loader's 16-bit loops"
assert image % 4 == 0 and resident < image
print("verified: image %d bytes / %d relocations fit the loader's 16-bit loops" % (image, relocs))
PY

# Derive the loader: rename, then prove only names changed.
python3 -I - "$LOADER_SRC" "$WORK/dt-diagrom.s" <<'PY'
import re, sys
src = open(sys.argv[1]).read()
subs = [
    ("pcie.rom", "dt.rom"),
    ("pcibridge board ROM", "dtboard board ROM"),
    ("a pcie.library is already resident", "a devicetree.resource is already present"),
    ("pcie.library", "devicetree.resource"),
    ("pcie.blob", "dt.blob"),
    ("PCIE_ROM_BASE", "DT_ROM_BASE"),
    ("pcibridge.rs ROM_BASE", "dtboard.rs ROM_BASE"),
]
out = src
for old, new in subs:
    assert old in out, "loader no longer contains %r -- update build-dt-rom.sh" % old
    out = out.replace(old, new)
# Nothing but names may differ: same number of lines, and every line that
# changed only did so through the substitutions above.
a, b = src.splitlines(), out.splitlines()
assert len(a) == len(b)
open(sys.argv[2], "w").write(out)
left = [l for l in b if "pcie" in l.lower() and not l.lstrip().startswith("*")]
assert not left, "pcie-specific CODE/DATA left in the derived loader: %r" % left
print("derived the loader: %d lines, %d changed (names only)" % (len(a), sum(x != y for x, y in zip(a, b))))
PY

(cd "$WORK" && "$VASM" -Fbin -m68000 -o dt-diagrom.bin dt-diagrom.s >/dev/null)

python3 -I - "$WORK/dt-diagrom.bin" "$WORK/dt.blob" "$REPO_ROOT/crates/machine-core/src/dtboard.rs" \
    "$WORK/dt-diagrom.s" <<'PY'
import re, struct, sys
rom = open(sys.argv[1], 'rb').read()
blob = open(sys.argv[2], 'rb').read()
rs = open(sys.argv[3]).read()
src = open(sys.argv[4]).read()
cfg, flags, size, diag, boot, name, r1, r2 = struct.unpack('>BBHHHHHH', rom[:14])
assert cfg == 0x90 and flags == 0 and name == 0 and r1 == 0 and r2 == 0
assert 14 <= diag < size and 14 <= boot < size and size < len(rom)
print("verified: DiagArea header (da_Size %d, DiagPoint +%d, BootPoint +%d)" % (size, diag, boot))
at = rom.find(blob)
assert at >= size and at % 4 == 0 and rom.count(blob) == 1, "blob not embedded once, aligned"
assert rom[at + len(blob):] == b'', "bytes after the blob"
print("verified: blob embedded verbatim at +0x%X (%d bytes), nothing after it" % (at, len(blob)))
m = re.search(rb'\x4a\xfc', rom[:size])
assert m, "no Resident in the DiagArea copy"
print("verified: Resident (RTC_MATCHWORD) inside the copied region at +0x%X" % m.start())
a = int(re.search(r'DT_ROM_BASE\s+equ\s+\$([0-9a-fA-F]+)', src).group(1), 16)
b = int(re.search(r'pub const ROM_BASE: u32 = (0x[0-9a-fA-F_]+);', rs).group(1).replace('_', ''), 16)
assert a == b, "ROM_BASE mismatch: loader %#x vs dtboard.rs %#x" % (a, b)
w = int(re.search(r'pub const BLOB_OFFSET: u32 = (0x[0-9a-fA-F_]+);', rs).group(1).replace('_', ''), 16)
assert a + len(rom) <= w, "ROM would run into the blob window"
print("verified: ROM_BASE %#x agrees with dtboard.rs; ROM ends at %#x, below the blob window %#x" % (a, a + len(rom), w))
PY

if [ "$CHECK" = 1 ]; then
    if cmp -s "$WORK/dt-diagrom.bin" "$OUT"; then
        echo "ok: the committed $OUT matches devicetree.resource and the loader"
        exit 0
    fi
    echo "error: the committed $OUT is stale; run scripts/build-dt-rom.sh and commit it" >&2
    exit 1
fi
mkdir -p "$OUT_DIR"
cp "$WORK/dt-diagrom.bin" "$OUT"
echo "built $OUT ($(wc -c < "$OUT" | tr -d ' ') bytes)"
echo "all checks passed"
