#!/usr/bin/env bash
# Patches an already-built amibake HDF so PCIEProbe (docs/pcie-library.md
# §11) runs once at boot from the startup-sequence.
#
# Two forms, for the two ways pcie.library reaches the guest (§10):
#
#   patch-pcieprobe-hdf.sh [src.hdf] [out.hdf]
#       DISK form: also installs Libs/pcie.library and Libs/bcmpcie.library
#       (the same file under both names -- ramlib finds libraries by file
#       name). Boot with --pcibridge=pcie-disk. Default out:
#       nondistribution/m68k-machine-pcieprobe.hdf.
#
#   patch-pcieprobe-hdf.sh --rom [src.hdf] [out.hdf]
#       ROM form: installs ONLY the probe. The library arrives from the
#       pcibridge board ROM, so the image must carry no library files at
#       all -- this script reads the image back and fails if it does. Boot
#       with --pcibridge=pcie. Default out:
#       nondistribution/m68k-machine-pcierom.hdf.
#
# src.hdf defaults to nondistribution/m68k-machine.hdf ($M68K_TEST_HDF).
# WHY A POST-BUILD PATCH: amibake cannot install loose local files, and the
# standing instruction is delivery by post-generation HDF patching (see
# patch-rtgboard-hdf.sh). Requires xdftool (amitools). The image is a plain
# FFS volume, no RDB, so paths are used directly.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROM=0
if [ "${1:-}" = "--rom" ]; then ROM=1; shift; fi

SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
if [ "$ROM" = 1 ]; then
    OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-pcierom.hdf}"
else
    OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-pcieprobe.hdf}"
fi

LIB_SRC="$REPO_ROOT/m68k/pcie-library/pcie.library"
PROBE_SRC="$REPO_ROOT/m68k/pcie-library/PCIEProbe"

XDFTOOL="${XDFTOOL:-xdftool}"
if ! command -v "$XDFTOOL" >/dev/null 2>&1; then
    for candidate in "$HOME/.local/bin/xdftool" \
        "$HOME/src/amitools/.venv/bin/xdftool" "$HOME/.venvs/amitools/bin/xdftool"; do
        if [ -x "$candidate" ]; then XDFTOOL="$candidate"; break; fi
    done
fi
command -v "$XDFTOOL" >/dev/null 2>&1 || { echo "error: xdftool not found (pip install amitools)" >&2; exit 1; }

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ -f "$PROBE_SRC" ] || { echo "error: $PROBE_SRC not found; run scripts/build-pcie-library.sh" >&2; exit 1; }
if [ "$ROM" = 0 ]; then
    [ -f "$LIB_SRC" ] || { echo "error: $LIB_SRC not found; run scripts/build-pcie-library.sh" >&2; exit 1; }
fi

echo "==> src:   $SRC"
echo "==> out:   $OUT"
echo "==> form:  $([ "$ROM" = 1 ] && echo 'ROM (no library files)' || echo 'disk (Libs/pcie.library + Libs/bcmpcie.library)')"
cp "$SRC" "$OUT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-pcieprobe-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

STARTUP_ORIG="$TMP/Startup-Sequence.orig"
STARTUP_NEW="$TMP/Startup-Sequence.new"
"$XDFTOOL" -r "$OUT" read S/Startup-Sequence "$STARTUP_ORIG" >/dev/null
printf 'C:PCIEProbe\n' > "$STARTUP_NEW"
cat "$STARTUP_ORIG" >> "$STARTUP_NEW"

ARGS=()
if [ "$ROM" = 0 ]; then
    ARGS+=(write "$LIB_SRC" Libs/pcie.library + write "$LIB_SRC" Libs/bcmpcie.library +)
fi
ARGS+=(write "$PROBE_SRC" C/PCIEProbe + delete S/Startup-Sequence + write "$STARTUP_NEW" S/Startup-Sequence)
"$XDFTOOL" "$OUT" "${ARGS[@]}"

echo "==> verifying image contents"
verify() { # image-path source
    local rb="$TMP/readback"
    "$XDFTOOL" -r "$OUT" read "$1" "$rb" >/dev/null
    cmp -s "$2" "$rb" || { echo "error: read-back $1 differs from $2" >&2; exit 1; }
    echo "==>   confirmed: $1 is byte-identical to $2"
}
present() { "$XDFTOOL" -r "$OUT" read "$1" "$TMP/probe-present" >/dev/null 2>&1; }

if [ "$ROM" = 0 ]; then
    verify Libs/pcie.library "$LIB_SRC"
    verify Libs/bcmpcie.library "$LIB_SRC"
else
    for gone in Libs/pcie.library Libs/bcmpcie.library; do
        if present "$gone"; then
            echo "error: $gone is on a --rom image; the library must come from the board ROM" >&2
            exit 1
        fi
    done
    echo "==>   confirmed: no Libs/pcie.library or Libs/bcmpcie.library on the image"
fi
verify C/PCIEProbe "$PROBE_SRC"
verify S/Startup-Sequence "$STARTUP_NEW"
[ "$(head -1 "$TMP/readback")" = "C:PCIEProbe" ] || { echo "error: first startup line is not C:PCIEProbe" >&2; exit 1; }
cmp -s "$STARTUP_ORIG" <(tail -n +2 "$TMP/readback") || { echo "error: original Startup-Sequence not intact" >&2; exit 1; }
echo "==>   confirmed: S/Startup-Sequence = 'C:PCIEProbe' + original, intact"
echo "all checks passed"
