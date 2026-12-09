#!/usr/bin/env bash
# Patches an already-built amibake HDF so Emu68's UNMODIFIED
# virtionet.device (scripts/build-emu68-virtionet.sh) runs against this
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

XDFTOOL="${XDFTOOL:-xdftool}"
if ! command -v "$XDFTOOL" >/dev/null 2>&1; then
    for candidate in "$HOME/.local/bin/xdftool" \
        "$HOME/src/amitools/.venv/bin/xdftool" "$HOME/.venvs/amitools/bin/xdftool"; do
        if [ -x "$candidate" ]; then XDFTOOL="$candidate"; break; fi
    done
fi
command -v "$XDFTOOL" >/dev/null 2>&1 || { echo "error: xdftool not found (pip install amitools)" >&2; exit 1; }

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ "$ROM" = 1 ] || [ -f "$LIB_SRC" ] || { echo "error: $LIB_SRC not found; run scripts/build-pcie-library.sh" >&2; exit 1; }
[ -f "$DEV_SRC" ] || { echo "error: $DEV_SRC not found; run scripts/build-emu68-virtionet.sh" >&2; exit 1; }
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
verify() { # image-path source
    local rb="$TMP/readback"
    "$XDFTOOL" -r "$OUT" read "$1" "$rb" >/dev/null
    cmp -s "$2" "$rb" || { echo "error: read-back $1 differs from $2" >&2; exit 1; }
    echo "==>   confirmed: $1 is byte-identical to $2"
}
if [ "$ROM" = 0 ]; then
    verify Libs/pcie.library "$LIB_SRC"
    verify Libs/bcmpcie.library "$LIB_SRC"
else
    for gone in Libs/pcie.library Libs/bcmpcie.library; do
        if "$XDFTOOL" -r "$OUT" read "$gone" "$TMP/none" >/dev/null 2>&1; then
            echo "error: $gone is on a --rom image; the library must come from the board ROM" >&2
            exit 1
        fi
    done
    echo "==>   confirmed: no pcie library files on the image (board ROM only)"
fi
verify Devs/virtionet.device "$DEV_SRC"
verify C/VNetTest "$TEST_SRC"
verify S/Startup-Sequence "$STARTUP_NEW"
[ "$(head -1 "$TMP/readback")" = "C:VNetTest" ] || { echo "error: first startup line is not C:VNetTest" >&2; exit 1; }
cmp -s "$STARTUP_ORIG" <(tail -n +2 "$TMP/readback") || { echo "error: original Startup-Sequence not intact" >&2; exit 1; }
echo "==>   confirmed: S/Startup-Sequence = 'C:VNetTest' + original, intact"

# This image must carry NO prometheus.library and none of our own driver.
for gone in Libs/prometheus.library; do
    if "$XDFTOOL" -r "$OUT" read "$gone" "$TMP/none" >/dev/null 2>&1; then
        echo "error: $gone is present on the image; it must not be" >&2
        exit 1
    fi
done
echo "==>   confirmed: no prometheus.library on the image"
echo "all checks passed"
