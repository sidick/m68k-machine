#!/usr/bin/env bash
# Makes nondistribution/ppc-soak/board.hdf: what scripts/ppc-soak-images.sh has for the hosted runner on two volumes, on the one disk that a board
# boots from. It runs the 16 WarpOS programs, and then a bzip2 on the 68k and one on the PowerPC, each alone and both at once, with the time before and
# after each, over the serial port.
#
#   scripts/ppc-soak-images.sh; scripts/ppc-board-image.sh
#   HDF=nondistribution/ppc-soak/board.hdf AWAIT='BOTH done' KEEP=DIR scripts/test-q35-ppc.sh
#   scripts/ppc-board-image.sh --check DIR/boot.hdf
#
# The last compares the files that the programs wrote with the sums in crates/machine-hosted/tests/real_rom.rs, and bzip2's with each other.
# Requires python3 and xdftool (amitools). It has your AmigaOS in it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
OUT=nondistribution/ppc-soak
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ppc-board-image.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

if [ "${1:-}" = --check ]; then
    for what in Warpos Both; do "$XDFTOOL" -r "${2:?a disk}" read "$what/out" "$TMP/$what" >/dev/null; done
    python3 -I - "$TMP" crates/machine-hosted/tests/real_rom.rs <<'END'
import re, sys
tmp, source = sys.argv[1:]
table = re.findall(r'^ +\("([\w.]+)", (\d+), (0x[0-9a-f]{16})\),$', open(source).read(), re.M)
assert len(table) == 17, f"{len(table)} files in real_rom.rs"
for name, size, want in table:
    data, fnv = open(f"{tmp}/Warpos/{name}", "rb").read(), 0xcbf29ce484222325
    for byte in data:
        fnv = (fnv ^ byte) * 0x100000001b3 & (1 << 64) - 1
    assert (len(data), fnv) == (int(size), int(want, 16)), f"{name} is not as it has to be"
a, b, c, d = (open(f"{tmp}/Both/{n}.bz2", "rb").read() for n in "abcd")
assert a == c and b == d and len(a) > 1000 and len(b) > 1000, "bzip2 alone and beside another differ"
END
    echo "ALL PASS: the files of the 16 WarpOS programs, and of the bzip2s"
    exit
fi

mkdir "$TMP/disk" "$TMP/Warpos" "$TMP/Both"
"$XDFTOOL" -r nondistribution/m68k-machine.hdf unpack "$TMP/disk" >/dev/null
volume="$(cd "$TMP/disk" && ls -d LiveWorkbench)"
for pair in warpos-work:Warpos both-work:Both; do
    "$XDFTOOL" -r "$OUT/${pair%:*}.hdf" unpack "$TMP/${pair#*:}" >/dev/null
    mv "$TMP/${pair#*:}/Work" "$TMP/disk/$volume/${pair#*:}"
    mkdir -p "$TMP/disk/$volume/${pair#*:}/out"
done
# The time, to a second.
python3 -I - "$TMP/disk/$volume/Both/go" <<'END'
import sys
name = sys.argv[1]
lines = open(name).read().splitlines()
open(name, "w").write("".join(f"{l}\nDate >SER:\n" if "BOTH " in l else f"{l}\n" for l in lines))
END
printf 'Assign PKT0: SYS:Warpos\nExecute PKT0:go\nAssign PKT0: SYS:Both\nExecute PKT0:go\n' >>"$TMP/disk/$volume/S/User-Startup"
# A disk of 4160 cylinders with 16 KB each, of which the first has the partition table.
RDBTOOL="${RDBTOOL:-$(dirname "$(command -v "$XDFTOOL")")/rdbtool}"
"$XDFTOOL" "$TMP/volume.hdf" pack "$TMP/disk/$volume" size=66544Ki >/dev/null
"$RDBTOOL" "$TMP/board.hdf" create chs=4160,1,32 + init + add name=DH0 dostype=DOS3 bootable + import 0 "$TMP/volume.hdf" >/dev/null
for name in Warpos/go Both/tppc S/User-Startup; do
    xdf_verify "$TMP/board.hdf" "$name" "$TMP/disk/$volume/$name" "$TMP"
done
mv "$TMP/board.hdf" $OUT/board.hdf
echo "all checks passed: $OUT/board.hdf"
