#!/usr/bin/env bash
# Patches an already-built amibake HDF so SataProbe (docs/pcie-library.md
# section 14) runs once at boot, with the UNMODIFIED AmigaPorts sata.device
# (scripts/build-amigaports-drivers.sh) installed in Devs:.
#
# The image carries NO pcie.library: it arrives from the pcibridge board ROM
# (boot with --pcibridge=pcie, or the q35 board's Kickstart mode), so this
# is the same arrangement a real machine would have. The script asserts that.
#
# Usage: patch-sataprobe-hdf.sh [src.hdf] [out.hdf]
#   src defaults to nondistribution/m68k-machine.hdf ($M68K_TEST_HDF);
#   out defaults to nondistribution/m68k-machine-sataprobe.hdf.
# Requires xdftool (amitools); the image is a plain FFS volume.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-sataprobe.hdf}"
SATA_SRC="$REPO_ROOT/nondistribution/emu68/sata.device"
PROBE_SRC="$REPO_ROOT/m68k/sataprobe/SataProbe"

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ -f "$SATA_SRC" ] || { echo "error: $SATA_SRC not found; run scripts/build-amigaports-drivers.sh" >&2; exit 1; }
[ -f "$PROBE_SRC" ] || { echo "error: $PROBE_SRC not found; run scripts/build-sataprobe.sh" >&2; exit 1; }

echo "==> src: $SRC"
echo "==> out: $OUT"
cp "$SRC" "$OUT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-sataprobe-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

STARTUP_ORIG="$TMP/Startup-Sequence.orig"
STARTUP_NEW="$TMP/Startup-Sequence.new"
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$STARTUP_ORIG" >/dev/null
printf 'C:SataProbe\n' > "$STARTUP_NEW"
cat "$STARTUP_ORIG" >> "$STARTUP_NEW"

"$XDFTOOL" "$OUT" write "$SATA_SRC" Devs/sata.device + write "$PROBE_SRC" C/SataProbe \
    + delete S/Startup-Sequence + write "$STARTUP_NEW" S/Startup-Sequence

echo "==> verifying image contents"
xdf_verify "$OUT" Devs/sata.device "$SATA_SRC" "$TMP"
xdf_verify "$OUT" C/SataProbe "$PROBE_SRC" "$TMP"
xdf_assert_absent "$OUT" Libs pcie.library bcmpcie.library
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$TMP/startup.readback" >/dev/null
cmp -s "$STARTUP_NEW" "$TMP/startup.readback" || { echo "error: read-back S/Startup-Sequence differs" >&2; exit 1; }
[ "$(head -1 "$TMP/startup.readback")" = "C:SataProbe" ] || { echo "error: first startup line is not C:SataProbe" >&2; exit 1; }
cmp -s "$STARTUP_ORIG" <(tail -n +2 "$TMP/startup.readback") || { echo "error: original Startup-Sequence not intact" >&2; exit 1; }
echo "==>   confirmed: S/Startup-Sequence = 'C:SataProbe' + original, intact"
echo "all checks passed"
