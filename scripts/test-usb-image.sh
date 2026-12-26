#!/usr/bin/env bash
# One image from scripts/build-usb-image.sh starts on both kinds of machine (docs/usb-image.md): the
# same file is a USB stick, bigger than the image and the only disk to boot from, first for an x86 and
# then for an ARM machine. It has Kickstart, DRIVERS.ROM and an AmigaOS disk whose Startup-Sequence
# writes to it. AROS, the image for others, has to be looked at: SHOT=FILE.ppm ONLY=arch IMAGE=FILE.
#
#   scripts/build-driver-rom.sh; scripts/test-usb-image.sh
#
# ONLY=x86_64 or aarch64 for one of them. TIMEOUT= seconds for each (default 500; also how long SHOT waits).
# Needs licensed media and tools CI does not have, so it is run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-usb-image.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= # a socket's name has to be short
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; rm -rf "$TMP" "$SOCKET"' EXIT
fail() { echo "FAIL: $1" >&2; tail -5 "$LOG" | cut -c1-160 >&2; exit 1; }

if [ -z "${IMAGE:-}" ]; then
    HDF="$TMP/boot.hdf"
    cp nondistribution/m68k-machine.hdf "$HDF"
    printf 'Echo >SYS:done "STICK" "WAS" "HERE"\n' >"$TMP/startup"
    "$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null
    KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" HDF="$HDF" \
        DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh
    IMAGE=target/usb/m68k-machine-usb-private.img
fi
for arch in ${ONLY:-x86_64 aarch64}; do
    LOG="$TMP/$arch.log" STICK="$TMP/stick.img" more=()
    cp "$IMAGE" "$STICK"
    python3 -c 'import os, sys; os.truncate(sys.argv[1], 2 << 30)' "$STICK"
    # ARM virt has no display of its own. hvf is for a Mac with an ARM processor.
    [ $arch != aarch64 ] || more=(-device ramfb)
    accel=
    [ "$arch $(uname -sm)" != "aarch64 Darwin arm64" ] || accel=hvf
    ARCH=$arch ACCEL=$accel ESP_DISK=none BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh \
        -device qemu-xhci,id=usb -drive "file=$STICK,if=none,id=stick,format=raw" \
        -device usb-storage,bus=usb.0,drive=stick,removable=on,bootindex=0 \
        -device usb-kbd,bus=usb.0 -device usb-mouse,bus=usb.0 ${more[@]+"${more[@]}"} \
        -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
    QPID=$!
    if [ -n "${SHOT:-}" ]; then
        sleep "${TIMEOUT:-500}"
        python3 tools/qmp.py "$SOCKET" 'json:{"execute":"screendump","arguments":{"filename":"'"$SHOT"'"}}' >/dev/null
        echo "$arch: $SHOT"
    else
        for _ in $(seq "${TIMEOUT:-500}"); do
            ! grep -qa "STICK WAS HERE" "$STICK" || break
            kill -0 "$QPID" 2>/dev/null || break
            sleep 1
        done
        grep -qa "STICK WAS HERE" "$STICK" || fail "$arch: the Amiga wrote nothing to the stick"
        grep -qa "a set of .* modules" "$LOG" || fail "$arch: DRIVERS.ROM was not taken"
        grep -qa "boot.modules: xhci.device: started" "$LOG" || fail "$arch: its drivers were not started"
        grep -qa "hostblk: no drive attached" "$LOG" || fail "$arch: the host served the disk"
        echo "PASS: $arch started from the stick"
    fi
    stop
    wait "$QPID" 2>/dev/null || true
    QPID=
done
[ -n "${SHOT:-}" ] || echo "ALL PASS: one image, ${ONLY:-x86_64 and aarch64}"
