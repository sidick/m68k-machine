#!/usr/bin/env bash
# Patches an already-built amibake HDF so Emu68's UNMODIFIED ListDeviceTree
# (fetched by scripts/fetch-emu68-listdevicetree.sh; MPL-2.0, run as-is)
# lists the whole device tree once at boot, into SYS:listdt.log. It is the
# independent oracle for devicetree.resource (docs/devicetree-resource.md
# section 7): it uses none of the resource's functions and walks the public
# structures (section 2a) directly.
#
# Like the DTProbe image it carries NO devicetree.resource: the resource
# arrives from the dtboard board ROM (boot with --dtboard), and this script
# asserts the image has none.
#
# Arguments: KEY, PROPERTY and VALUE are passed as "" (match everything) and
# LEVEL as 1 (print values). The tool reads all four unconditionally, so
# none may be left out.
#
# Usage: patch-listdt-hdf.sh [src.hdf] [out.hdf]
#   src defaults to nondistribution/m68k-machine.hdf ($M68K_TEST_HDF);
#   out defaults to nondistribution/m68k-machine-listdt.hdf.
# Requires xdftool (amitools); the image is a plain FFS volume.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-listdt.hdf}"
TOOL_SRC="$REPO_ROOT/nondistribution/emu68/ListDeviceTree"

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ -f "$TOOL_SRC" ] || {
    echo "error: $TOOL_SRC not found; run scripts/fetch-emu68-listdevicetree.sh" >&2
    exit 1
}

echo "==> src: $SRC"
echo "==> out: $OUT"
cp "$SRC" "$OUT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-listdt-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

LINE='C:ListDeviceTree >SYS:listdt.log "" "" "" 1'
STARTUP_ORIG="$TMP/Startup-Sequence.orig"
STARTUP_NEW="$TMP/Startup-Sequence.new"
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$STARTUP_ORIG" >/dev/null
printf '%s\n' "$LINE" > "$STARTUP_NEW"
cat "$STARTUP_ORIG" >> "$STARTUP_NEW"
"$XDFTOOL" "$OUT" write "$TOOL_SRC" C/ListDeviceTree + delete S/Startup-Sequence + write "$STARTUP_NEW" S/Startup-Sequence

echo "==> verifying image contents"
xdf_verify "$OUT" C/ListDeviceTree "$TOOL_SRC" "$TMP"
xdf_assert_absent "$OUT" Libs devicetree.resource
xdf_assert_absent "$OUT" Devs devicetree.resource
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$TMP/startup.readback" >/dev/null
cmp -s "$STARTUP_NEW" "$TMP/startup.readback" || { echo "error: read-back S/Startup-Sequence differs" >&2; exit 1; }
[ "$(head -1 "$TMP/startup.readback")" = "$LINE" ] || { echo "error: first startup line is not the ListDeviceTree run" >&2; exit 1; }
cmp -s "$STARTUP_ORIG" <(tail -n +2 "$TMP/startup.readback") || { echo "error: original Startup-Sequence not intact" >&2; exit 1; }
echo "==>   confirmed: S/Startup-Sequence = the ListDeviceTree run + original, intact"
echo "all checks passed"
