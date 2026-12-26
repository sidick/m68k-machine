#!/usr/bin/env bash
# Builds an image for a USB stick that starts on 64-bit PCs and on ARM machines, both with UEFI
# (docs/usb-image.md): target/usb/m68k-machine-usb.img, with vm/README-USB.TXT on it.
#
#   scripts/build-usb-image.sh [AROS userland tree]     (default nondistribution/aros/aros)
#
# Needs what build-vm-image.sh needs. For a stick of your own, NOT TO BE GIVEN TO ANYONE:
#
#   KICKSTART=FILE  your Kickstart ROM, started instead of AROS
#   HDF=FILE        your AmigaOS disk (a whole disk with an RDB) instead of AROS's
#   DRIVERS=FILE    nondistribution/DRIVERS.ROM (scripts/build-driver-rom.sh)
#   ISO=FILE        an AmigaOS CD to start from (AMIGA.ISO on the stick; needs KICKSTART and DRIVERS)
#   CONFIG=FILE     instead of vm/M68K.CFG
#
# With KICKSTART and DRIVERS, and no CONFIG, the Amiga gets USB and the disks (usb = guest, disk = guest):
# that is what makes a USB mouse work, as firmware may have no driver for one.
#
# With any of the first four the result is target/usb/m68k-machine-usb-private.img.
set -euo pipefail
cd "$(dirname "$0")/.."
TREE="${1:-nondistribution/aros/aros}"
PY="${AMIBAKE_PY:-$HOME/src/amibake/.venv/bin/python}"
OUT=target/usb/m68k-machine-usb.img
extra=()
for var in KICKSTART HDF DRIVERS ISO; do
    file="${!var:-}"
    [ -n "$file" ] || continue
    [ -f "$file" ] || { echo "error: $var: $file not found" >&2; exit 1; }
    OUT=target/usb/m68k-machine-usb-private.img
done
[ -z "${KICKSTART:-}" ] || extra+=(--extra "KICKSTART.ROM=$KICKSTART")
[ -z "${DRIVERS:-}" ] || extra+=(--extra "DRIVERS.ROM=$DRIVERS")
[ -z "${ISO:-}" ] || extra+=(--extra "AMIGA.ISO=$ISO")
[ -n "${HDF:-}" ] || [ -d "$TREE" ] || { echo "error: AROS tree $TREE not found" >&2; exit 1; }
mkdir -p target/usb
TMP="$(mktemp -d "${TMPDIR:-/tmp}/usb-image.XXXXXX")"; trap 'rm -rf "$TMP"' EXIT

cp "${CONFIG:-vm/M68K.CFG}" "$TMP/M68K.CFG"
[ -n "${CONFIG:-}" ] || printf '%s\n' "# disk_from = own: use only the Amiga disk on this stick; any: one in the computer first." \
    "disk_from = own" >>"$TMP/M68K.CFG"
if [ -n "${KICKSTART:-}" ] && [ -n "${DRIVERS:-}" ] && [ -z "${CONFIG:-}" ]; then
    printf '%s\n' "# The Amiga drives USB and the disks itself, with DRIVERS.ROM." "usb = guest" "disk = guest" >>"$TMP/M68K.CFG"
fi

# Room for a CD's image to be added later.
MB=256
[ -z "${ISO:-}" ] || MB=$((MB + ($(wc -c <"$ISO") >> 20) + 1))

BUILD="${CARGO_TARGET_DIR:-target}"
for triple in x86_64-unknown-uefi aarch64-unknown-uefi; do
    cargo build -q --release -p board-qemu-q35 --target $triple
done
if [ -z "${HDF:-}" ]; then
    HDF="$TMP/aros.hdf"
    "$PY" scripts/make-aros-image.py "$TREE" "$HDF" --size-mb 512 --wanderer-stack 65536
fi
python3 -I scripts/build-vm-image.py --visible \
    --efi-x64 "$BUILD/x86_64-unknown-uefi/release/board-qemu-q35.efi" \
    --efi-aa64 "$BUILD/aarch64-unknown-uefi/release/board-qemu-q35.efi" \
    --rdb "$HDF" --esp-mib $MB \
    --extra "M68K.CFG=$TMP/M68K.CFG" \
    --extra "README.TXT=vm/README-USB.TXT" \
    --extra "LICENSES/NOTICE.TXT=vm/NOTICE.TXT" \
    --extra "LICENSES/LICENSE-AROS.TXT=assets/aros/LICENSE" \
    --extra "LICENSES/LICENSE-MIT.TXT=LICENSE-MIT" \
    --extra "LICENSES/LICENSE-APACHE.TXT=LICENSE-APACHE" \
    ${extra[@]+"${extra[@]}"} "$OUT"
cp vm/README-USB.TXT target/usb/README.TXT
echo "==> $OUT"
[ "$OUT" = target/usb/m68k-machine-usb.img ] || echo "    has files of yours: do not give it to anyone"
