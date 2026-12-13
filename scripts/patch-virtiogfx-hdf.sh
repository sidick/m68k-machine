#!/usr/bin/env bash
# Patches an already-built amibake HDF so Picasso96 drives QEMU's virtio-gpu
# through AmigaPorts' UNMODIFIED virtiogfx.card (MPL-2.0, run as-is; see
# nondistribution/amigaports/virtiogfx-PROVENANCE.txt) on this project's
# pcie.library -- the UEFI board's quickest route to RTG under QEMU
# (docs/combined-roadmap.md, Phase 4, "RTG on the UEFI board").
#
# Installs: Libs/Picasso96/virtiogfx.card; a Devs/Monitors/VirtioGFX monitor
# (the image's own Graffity stub, cloned -- the same reasoning as
# patch-rtgboard-hdf.sh -- with our icon carrying BOARDTYPE=virtiogfx);
# removes the Graffity monitor, which would otherwise probe for a card that
# is not there. pcie.library itself comes from the board ROM (the UEFI
# board attaches the ROM-carrying pcie personality), so no library files.
# The driver builds its one mode from the GPU's EDID, so no settings file
# entries are needed. Prefs/Env-Archive/Sys/ScreenMode.prefs (absent from the
# amibake image) is written naming that mode, so Workbench opens on the virtio-gpu head without a
# trip through ScreenMode: the bytes ScreenMode itself saved on this image
# (mode $50001303 -- P96 numbers it from the board and mode order, both
# fixed here -- 32-bit depth, default size, autoscroll). Without the GPU the
# mode does not exist and Workbench falls back to its default.
#
# The image is an RDB disk (one partition, DH0), so the UEFI board serves it
# as is: AMIGA_HDF=<out> vm/run-*.sh, or a -drive on scripts/run-qemu-q35.sh.
#
# Usage: patch-virtiogfx-hdf.sh [src.hdf] [out.hdf]
# Requires xdftool (amitools) and python3. Build the card first with
# scripts/build-virtiogfx-card.sh.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC="${1:-${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}}"
OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-virtiogfx.hdf}"
CARD_SRC="$REPO_ROOT/nondistribution/amigaports/virtiogfx.card"

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ -f "$CARD_SRC" ] || {
    echo "error: $CARD_SRC not found (run scripts/build-virtiogfx-card.sh)" >&2
    exit 1
}

echo "==> src:  $SRC"
echo "==> out:  $OUT"
echo "==> card: $CARD_SRC"
cp "$SRC" "$OUT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-virtiogfx-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

STUB="$TMP/Graffity"
INFO="$TMP/VirtioGFX.info"
python3 "$REPO_ROOT/tools/rtgboard/make_monitor_info.py" "$INFO" virtiogfx
SCRM="$TMP/ScreenMode.prefs"
# FORM PREF { PRHD (version 0), SCRM { 16 reserved bytes, DisplayID,
# Width/Height $FFFF (default), Depth 24, Control 1 (autoscroll) } }.
python3 - "$SCRM" <<'PY'
import struct, sys
prhd = b"PRHD" + struct.pack(">I", 6) + bytes(6)
scrm = b"SCRM" + struct.pack(">I", 28) + bytes(16) + struct.pack(">IHHHH", 0x50001303, 0xFFFF, 0xFFFF, 24, 1)
body = b"PREF" + prhd + scrm
open(sys.argv[1], "wb").write(b"FORM" + struct.pack(">I", len(body)) + body)
PY

"$XDFTOOL" "$OUT" \
    write "$CARD_SRC" Libs/Picasso96/virtiogfx.card \
    + read Devs/Monitors/Graffity "$STUB" \
    + write "$STUB" Devs/Monitors/VirtioGFX \
    + write "$INFO" Devs/Monitors/VirtioGFX.info \
    + delete Devs/Monitors/Graffity \
    + delete Devs/Monitors/Graffity.info \
    + write "$SCRM" Prefs/Env-Archive/Sys/ScreenMode.prefs

# Verify positively: every written path read back byte for byte, and the
# Graffity monitor really gone.
echo "==> verifying image contents"
verify() { xdf_verify "$OUT" "$1" "$2" "$TMP"; }
verify Libs/Picasso96/virtiogfx.card "$CARD_SRC"
verify Devs/Monitors/VirtioGFX "$STUB"
verify Devs/Monitors/VirtioGFX.info "$INFO"
verify Prefs/Env-Archive/Sys/ScreenMode.prefs "$SCRM"
if "$XDFTOOL" -r "$OUT" list Devs/Monitors | grep -qi graffity; then
    echo "error: a Graffity monitor entry is still on the image" >&2
    exit 1
fi
echo "==>   confirmed: no Graffity monitor entries remain under Devs/Monitors"
echo "all checks passed"
