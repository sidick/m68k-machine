#!/usr/bin/env bash
# Patches an already-built amibake HDF so PPCProbe (docs/powerpc-library-notes.md section 5) runs at boot, from
# S:User-Startup: after SetPatch, whose 68040.library has the MMU on by then, and after
# powerpc.library is up. What it prints goes to the serial port.
#
# Usage: patch-ppcprobe-hdf.sh [src.hdf] [out.hdf] [another program...]
#   src defaults to nondistribution/m68k-machine.hdf ($M68K_TEST_HDF);
#   out defaults to nondistribution/m68k-machine-ppcprobe.hdf.
#   Other programs run after it, such as volamos' extras/switchprobe/switchprobe.
# Requires xdftool (amitools); the image is a plain FFS volume.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-ppcprobe.hdf}"
[ $# -le 2 ] && set -- || shift 2

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-ppcprobe-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
cp "$SRC" "$OUT"
"$XDFTOOL" -r "$OUT" read S/User-Startup "$TMP/startup" >/dev/null
echo 'Stack 40000' >> "$TMP/startup"
for program in "$REPO_ROOT/m68k/ppcprobe/PPCProbe" "$@"; do
    name="$(basename "$program")"
    "$XDFTOOL" "$OUT" write "$program" "C/$name"
    xdf_verify "$OUT" "C/$name" "$program" "$TMP"
    printf 'C:%s >SER:\nEcho >SER: "%s: return code $RC"\n' "$name" "$name" >> "$TMP/startup"
done
"$XDFTOOL" "$OUT" delete S/User-Startup + write "$TMP/startup" S/User-Startup
xdf_verify "$OUT" S/User-Startup "$TMP/startup" "$TMP"
xdf_assert_absent "$OUT" Libs powerpc.library warp.library
echo "all checks passed: $OUT"
