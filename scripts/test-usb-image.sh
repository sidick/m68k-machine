#!/usr/bin/env bash
# One image from scripts/build-usb-image.sh starts on both kinds of machine with UEFI (docs/usb-image.md; scripts/test-pc.sh has the BIOS): the
# same file is a USB stick, bigger than the image and the only disk to boot from, first for an x86 and
# then for an ARM machine. It has Kickstart, DRIVERS.ROM and an AmigaOS disk whose Startup-Sequence
# writes to it. AROS, the image for others, has to be looked at: SHOT=FILE.ppm ONLY=arch IMAGE=FILE.
#
#   scripts/build-driver-rom.sh; scripts/test-usb-image.sh
#
# CASE=other: no DRIVERS.ROM, and the computer has an Amiga disk of its own, which has to stay as it is
#             (disk_from = own). FROM=any is the counter-test: then that one is used, and the case fails.
# CASE=ehci:  the stick and the keyboard are on a USB 2.0 controller, which the Amiga has no driver for:
#             the host has to keep it and serve the disk.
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
    drivers=nondistribution/DRIVERS.ROM config=
    if [ "${CASE:-}" = other ]; then
        drivers= config="$TMP/M68K.CFG"
        { cat vm/M68K.CFG; echo "disk_from = ${FROM:-own}"; } >"$config"
    fi
    KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" HDF="$HDF" \
        DRIVERS="$drivers" CONFIG="$config" scripts/build-usb-image.sh
    IMAGE=target/usb/m68k-machine-usb-private.img
fi
for arch in ${ONLY:-x86_64 aarch64}; do
    LOG="$TMP/$arch.log" STICK="$TMP/stick.img" more=()
    cp "$IMAGE" "$STICK"
    python3 -c 'import os, sys; os.truncate(sys.argv[1], 2 << 30)' "$STICK"
    controller=qemu-xhci
    [ "${CASE:-}" != ehci ] || controller=usb-ehci
    if [ "${CASE:-}" = other ]; then
        # Firmware shows the board only the disks on its boot list, so this has to be on it.
        cp nondistribution/m68k-machine.hdf "$TMP/other.hdf"
        more+=(-drive "file=$TMP/other.hdf,if=none,id=other,format=raw" -device virtio-blk-pci,drive=other,bootindex=1)
    fi
    # ARM virt has no display of its own. hvf is for a Mac with an ARM processor.
    [ $arch != aarch64 ] || more+=(-device ramfb)
    accel=
    [ "$arch $(uname -sm)" != "aarch64 Darwin arm64" ] || accel=hvf
    ARCH=$arch ACCEL=$accel ESP_DISK=none BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh \
        -device $controller,id=usb -drive "file=$STICK,if=none,id=stick,format=raw" \
        -device usb-storage,bus=usb.0,drive=stick,removable=on,bootindex=0 \
        -device usb-kbd,bus=usb.0 -device usb-mouse,bus=usb.0 ${more[@]+"${more[@]}"} \
        -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
    QPID=$!
    if [ -n "${SHOT:-}" ]; then
        sleep "${TIMEOUT:-500}"
        python3 tools/qmp.py "$SOCKET" 'json:{"execute":"screendump","arguments":{"filename":"'"$SHOT"'"}}' >/dev/null
        echo "$arch: $SHOT"
    else
        # Only the image: grep takes half a minute for the zeros after it.
        SIZE=$(wc -c <"$IMAGE") END_AT=$((SECONDS + ${TIMEOUT:-500}))
        written() { python3 -c 'import sys; sys.exit(b"STICK WAS HERE" not in open(sys.argv[1], "rb").read(int(sys.argv[2])))' "$STICK" "$SIZE"; }
        while [ $SECONDS -lt $END_AT ]; do
            ! written || break
            kill -0 "$QPID" 2>/dev/null || break
            sleep 1
        done
        written || fail "$arch: the Amiga wrote nothing to the stick"
        if [ "${CASE:-}" = other ]; then
            cmp -s nondistribution/m68k-machine.hdf "$TMP/other.hdf" || fail "$arch: the other disk was written to"
            grep -qa "left alone (disk_from = own)" "$LOG" || fail "$arch: the other disk was not left alone"
        else
            grep -qa "a set of .* modules" "$LOG" || fail "$arch: DRIVERS.ROM was not taken"
            grep -qa "boot.modules: xhci.device: started" "$LOG" || fail "$arch: its drivers were not started"
            if [ "${CASE:-}" = ehci ]; then
                grep -qa "disk = guest: NOT done for that disk, as it is on a USB" "$LOG" || fail "$arch: disk"
                grep -qa "usb = guest: not for" "$LOG" || fail "$arch: the keyboard's controller was not kept"
                grep -qa "hostblk: unit 0 attached" "$LOG" || fail "$arch: the host did not serve the disk"
            else
                grep -qa "hostblk: no drive attached" "$LOG" || fail "$arch: the host served the disk"
            fi
        fi
        echo "PASS: $arch started from the stick"
    fi
    stop
    wait "$QPID" 2>/dev/null || true
    QPID=
done
[ -n "${SHOT:-}" ] || echo "ALL PASS: one image, ${ONLY:-x86_64 and aarch64}"
