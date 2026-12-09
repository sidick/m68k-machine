#!/usr/bin/env bash
# Patches an already-built amibake HDF so DTProbe (docs/devicetree-resource.md,
# issue #19) runs once at boot. The image carries NO devicetree.resource: it
# arrives from the dtboard board ROM (boot with --dtboard), and this script
# asserts the image has none -- the same positive check the pcie-ROM image gets.
#
# Usage: patch-dtprobe-hdf.sh [src.hdf] [out.hdf]
#   src defaults to nondistribution/m68k-machine.hdf ($M68K_TEST_HDF);
#   out defaults to nondistribution/m68k-machine-dtprobe.hdf.
# Requires xdftool (amitools); the image is a plain FFS volume.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-dtprobe.hdf}"
PROBE_SRC="$REPO_ROOT/m68k/devicetree-resource/DTProbe"

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ -f "$PROBE_SRC" ] || { echo "error: $PROBE_SRC not found; run scripts/build-devicetree-resource.sh" >&2; exit 1; }

echo "==> src: $SRC"
echo "==> out: $OUT"
cp "$SRC" "$OUT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-dtprobe-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
STARTUP_ORIG="$TMP/Startup-Sequence.orig"
STARTUP_NEW="$TMP/Startup-Sequence.new"
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$STARTUP_ORIG" >/dev/null
printf 'C:DTProbe\n' > "$STARTUP_NEW"
cat "$STARTUP_ORIG" >> "$STARTUP_NEW"

"$XDFTOOL" "$OUT" write "$PROBE_SRC" C/DTProbe + delete S/Startup-Sequence + write "$STARTUP_NEW" S/Startup-Sequence

echo "==> verifying image contents"
xdf_verify "$OUT" C/DTProbe "$PROBE_SRC" "$TMP"
xdf_assert_absent "$OUT" Libs devicetree.resource
xdf_assert_absent "$OUT" Devs devicetree.resource
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$TMP/startup.readback" >/dev/null
cmp -s "$STARTUP_NEW" "$TMP/startup.readback" || { echo "error: read-back S/Startup-Sequence differs" >&2; exit 1; }
[ "$(head -1 "$TMP/startup.readback")" = "C:DTProbe" ] || { echo "error: first startup line is not C:DTProbe" >&2; exit 1; }
cmp -s "$STARTUP_ORIG" <(tail -n +2 "$TMP/startup.readback") || { echo "error: original Startup-Sequence not intact" >&2; exit 1; }
echo "==>   confirmed: S/Startup-Sequence = 'C:DTProbe' + original, intact"
echo "all checks passed"
