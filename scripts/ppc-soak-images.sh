#!/usr/bin/env bash
# Makes nondistribution/ppc-soak: what crates/machine-hosted/examples/ppc-soak.rs runs, to have the 68k and the PowerPC at the same time again
# and again (docs/smp-plan.md section 5.8, item 6).
#
#   scripts/warpos-programs.sh; scripts/ppc-soak-images.sh [switchprobe]
#   cargo build --release -p machine-hosted --example ppc-soak --bin machine-hosted
#   target/release/examples/ppc-soak target/release/machine-hosted nondistribution/ppc-soak 100 3
#
# switchprobe is volamos' extras/switchprobe/switchprobe (default: in ~/src/volamos). Requires curl, lha, python3, xdftool (amitools) and vasm.
# It has your Kickstart and AmigaOS in it, and others' programs, which are run as they are and no part of this repository.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
SWITCHPROBE="${1:-$HOME/src/volamos/extras/switchprobe/switchprobe}"
IN=nondistribution OUT=nondistribution/ppc-soak
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
# shellcheck source=lib/vasm.sh
. scripts/lib/vasm.sh
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ppc-soak.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
mkdir "$TMP/out" "$TMP/v"

cp "${M68K_TEST_A1200_ROM:-$IN/A1200.47.115.rom}" "$TMP/out/kickstart.rom"
cp $IN/ppc/powerpc.library $IN/ppc/ppc.rom $IN/warpos-work.hdf "$TMP/out/"
cp $IN/m68k-machine-warpos.hdf "$TMP/out/warpos.hdf"

# PPCProbe, and then switchprobe or a restart of the Amiga.
scripts/patch-ppcprobe-hdf.sh $IN/m68k-machine.hdf "$TMP/out/switch.hdf" "$SWITCHPROBE" >/dev/null
printf '\tmove.l 4.w,a6\n\tjmp -726(a6)\t; ColdReboot\n' >"$TMP/Again.s"
"${VASM:-/opt/amiga/bin/vasmm68k_mot}" -quiet -Fhunkexe -nosym -o "$TMP/Again" "$TMP/Again.s"
scripts/patch-ppcprobe-hdf.sh $IN/m68k-machine.hdf "$TMP/out/again.hdf" "$TMP/Again" >/dev/null

# bzip2 1.0.6 for the 68k and for WarpOS, by the same author with the same compiler: each alone, and both at once, all in RAM:. Of the two at once
# the PowerPC's has the priority 1 in `two`, as its 68k half would wait for AmigaOS's time slices otherwise. `first` is without that.
curl -fsSL --retry 3 -o "$TMP/bzip2.lha" https://aminet.net/util/arc/bzip2.lha
echo "113fa6561096c1d747927e193768390049d6affb2d344075311ecd1f3e9cfa69  $TMP/bzip2.lha" | shasum -a 256 -c - >/dev/null
(cd "$TMP" && lha xq bzip2.lha)
cp "$TMP/bzip2/AmigaOS/bzip2_68k" "$TMP/v/b68"
cp "$TMP/bzip2/WarpOS/bzip2_WOS" "$TMP/v/bppc"
python3 -I - "$TMP/v" <<'END'
import sys
out = sys.argv[1]
for name, lines in ("t68", 480000), ("tppc", 350000):
    with open(f"{out}/{name}", "wb") as f:
        r = 1
        for i in range(lines):
            r = (r * 1103515245 + 12345) & 0x7FFFFFFF
            f.write(b"line %d: %s %d\n" % (i, [b"copper", b"blitter", b"paula", b"agnus", b"denise"][r >> 16 & 3], r >> 20))
say = lambda what: f'Echo >SER: "BOTH {what}"\n'
go = "FailAt 100\nStack 200000\nCD PKT0:\n" + "".join(f"Copy {n} RAM:\n" for n in ("t68", "tppc", "b68", "bppc", "bg")) + "CD RAM:\n"
go += say("68k begin") + "b68 -c t68 >a.bz2\n" + say("68k end") + "Wait 1\n"
go += say("ppc begin") + "bppc -c tppc >b.bz2\n" + say("ppc end") + "Wait 1\n"
for what, priority in ("two", 1), ("first", 0):
    go += f"Delete QUIET done\n{say(what + ' begin')}Run >NIL: Execute bg\nChangeTaskPri {priority}\nbppc -c tppc >d.bz2\nChangeTaskPri 0\n"
    go += f"Lab {what}\nIf NOT EXISTS done\nWait 1 TICKS\nSkip BACK {what}\nEndIf\n{say(what + ' end')}Wait 1\n"
go += "b68 -t a.bz2 b.bz2 c.bz2 d.bz2\n" + say("test $RC")
go += "".join(f"Copy {n}.bz2 PKT0:out/\n" for n in "abcd") + say("done")
open(f"{out}/go", "w").write(go)
open(f"{out}/bg", "w").write("Stack 200000\nFailAt 100\nRAM:b68 -c RAM:t68 >RAM:c.bz2\nEcho >RAM:done x\n")
END
work="$TMP/out/both-work.hdf"
"$XDFTOOL" "$work" create size=32Mi + format Work ffs >/dev/null
commands=(makedir out)
for file in "$TMP"/v/*; do commands+=(+ write "$file" "$(basename "$file")"); done
"$XDFTOOL" "$work" "${commands[@]}"
xdf_verify "$work" tppc "$TMP/v/tppc" "$TMP"

mkdir -p $OUT
mv "$TMP"/out/* $OUT/
echo "all checks passed: $OUT"
