#!/usr/bin/env bash
# Patches an already-built amibake HDF so Emu68's UNMODIFIED
# virtionet.device (scripts/build-amigaports-drivers.sh) runs against this
# project's pcie.library, and runs our own SANA-II tool VNetTest against
# it once at boot (docs/pcie-library.md §11, step 6 of issue #18).
#
# Installs: Libs/pcie.library + Libs/bcmpcie.library (ours),
#           Devs/virtionet.device (THEIRS, from nondistribution/emu68/),
#           C/VNetTest (ours; it talks only SANA-II to the device),
# and prepends `C:VNetTest` to S/Startup-Sequence. No prometheus.library
# and none of our own virtionet.device is on this image.
#
# Usage: patch-emu68-virtionet-hdf.sh [--rom] [src.hdf] [out.hdf]
#   src.hdf defaults to $REPO_ROOT/nondistribution/m68k-machine.hdf
#   (or $M68K_TEST_HDF); out.hdf to
#   $REPO_ROOT/nondistribution/m68k-machine-emu68-virtionet.hdf.
#   --rom: install NO library files -- pcie.library arrives from the
#   pcibridge board ROM (boot with --pcibridge=pcie); default out
#   $REPO_ROOT/nondistribution/m68k-machine-emu68-virtionet-rom.hdf. The
#   script then verifies the image carries no Libs/pcie.library or
#   Libs/bcmpcie.library. Without it, boot with --pcibridge=pcie-disk.
# Requires xdftool (amitools). Image layout as in patch-pciprobe-hdf.sh:
# a plain FFS volume, no RDB, so paths are used directly.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROM=0
if [ "${1:-}" = "--rom" ]; then ROM=1; shift; fi

SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
if [ "$ROM" = 1 ]; then
    OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-emu68-virtionet-rom.hdf}"
else
    OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-emu68-virtionet.hdf}"
fi

LIB_SRC="$REPO_ROOT/m68k/pcie-library/pcie.library"
DEV_SRC="$REPO_ROOT/nondistribution/emu68/virtionet.device"
TEST_SRC="$REPO_ROOT/m68k/vnettest/VNetTest"

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ "$ROM" = 1 ] || [ -f "$LIB_SRC" ] || { echo "error: $LIB_SRC not found; run scripts/build-pcie-library.sh" >&2; exit 1; }
[ -f "$DEV_SRC" ] || { echo "error: $DEV_SRC not found; run scripts/build-amigaports-drivers.sh" >&2; exit 1; }
[ -f "$TEST_SRC" ] || { echo "error: $TEST_SRC not found; run scripts/build-vnettest.sh" >&2; exit 1; }

echo "==> src: $SRC"
echo "==> out: $OUT"
cp "$SRC" "$OUT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-emu68-virtionet-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

STARTUP_ORIG="$TMP/Startup-Sequence.orig"
STARTUP_NEW="$TMP/Startup-Sequence.new"
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$STARTUP_ORIG" >/dev/null
printf 'C:VNetTest\n' > "$STARTUP_NEW"
cat "$STARTUP_ORIG" >> "$STARTUP_NEW"

ARGS=()
if [ "$ROM" = 0 ]; then
    ARGS+=(write "$LIB_SRC" Libs/pcie.library + write "$LIB_SRC" Libs/bcmpcie.library +)
fi
ARGS+=(write "$DEV_SRC" Devs/virtionet.device + write "$TEST_SRC" C/VNetTest
    + delete S/Startup-Sequence + write "$STARTUP_NEW" S/Startup-Sequence)
"$XDFTOOL" "$OUT" "${ARGS[@]}"

echo "==> verifying image contents"
verify() { xdf_verify "$OUT" "$1" "$2" "$TMP"; }
if [ "$ROM" = 0 ]; then
    verify Libs/pcie.library "$LIB_SRC"
    verify Libs/bcmpcie.library "$LIB_SRC"
else
    xdf_assert_absent "$OUT" Libs pcie.library bcmpcie.library
fi
verify Devs/virtionet.device "$DEV_SRC"
verify C/VNetTest "$TEST_SRC"
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$TMP/startup.readback" >/dev/null
cmp -s "$STARTUP_NEW" "$TMP/startup.readback" || { echo "error: read-back S/Startup-Sequence differs" >&2; exit 1; }
[ "$(head -1 "$TMP/startup.readback")" = "C:VNetTest" ] || { echo "error: first startup line is not C:VNetTest" >&2; exit 1; }
cmp -s "$STARTUP_ORIG" <(tail -n +2 "$TMP/startup.readback") || { echo "error: original Startup-Sequence not intact" >&2; exit 1; }
echo "==>   confirmed: S/Startup-Sequence = 'C:VNetTest' + original, intact"

# This image must carry no prometheus.library and none of our own driver.
xdf_assert_absent "$OUT" Libs prometheus.library
echo "all checks passed"
