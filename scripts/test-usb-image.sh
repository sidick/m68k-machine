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
# CASE=keep:  the setting that keeps the Amiga away from the computer's disks (internal_disks = no; vm/README-USB.TXT,
#             "Keep it away from them"), with an NVMe and a SATA disk that AmigaOS starts from, and then writes to. Not one
#             write may reach them, and the Amiga has to drive the stick itself. The counter-test is CASE=reach: the
#             settings as they come, and then something has to be written there.
# CASE=nodrivers: the same with no drivers at all (drivers = no), so the host serves the stick.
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

HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
printf 'Echo >SYS:done "STICK" "WAS" "HERE"\n' >"$TMP/startup"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null
if [ -z "${IMAGE:-}" ]; then
    drivers=nondistribution/DRIVERS.ROM config=
    if [ "${CASE:-}" = other ]; then
        drivers= config="$TMP/M68K.CFG"
        { cat vm/M68K.CFG; echo "disk_from = ${FROM:-own}"; } >"$config"
    elif [ "${CASE:-}" = keep ]; then
        config="$TMP/M68K.CFG"
        sed 's/^#internal_disks = no$/internal_disks = no/' vm/M68K-USB.CFG >"$config"
        grep -q '^internal_disks = no$' "$config" || { echo "error: vm/M68K-USB.CFG has changed" >&2; exit 1; }
    elif [ "${CASE:-}" = nodrivers ]; then
        config="$TMP/M68K.CFG"
        sed -e '/^usb = guest$/d' -e '/^disk = guest$/d' -e 's/^#drivers = no$/drivers = no/' vm/M68K-USB.CFG >"$config"
        [ "$(grep -c '= guest$' "$config") $(grep -c '^drivers = no$' "$config")" = "0 1" ] || { echo "error: vm/M68K-USB.CFG has changed" >&2; exit 1; }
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
    if [[ "${CASE:-}" =~ ^(keep|nodrivers|reach)$ ]]; then
        for bus in nvme sata; do cp "$HDF" "$TMP/$bus.img"; done
        more+=(-drive "file=$TMP/nvme.img,if=none,id=own-nvme,format=raw" -device nvme,drive=own-nvme,serial=1,bootindex=1
            -device ich9-ahci,id=own -drive "file=$TMP/sata.img,if=none,id=own-sata,format=raw" -device ide-hd,bus=own.0,drive=own-sata,bootindex=2)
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
    # Reads and writes that QEMU has seen, of the computer's own two disks: "own-nvme 5 0 own-sata 5 0".
    use() {
        python3 tools/qmp.py "$SOCKET" 'json:{"execute":"query-blockstats"}' | python3 -c 'import json, sys
for d in json.load(sys.stdin):
    if d.get("device", "").startswith("own-"):
        print(d["device"], d["stats"]["rd_operations"], d["stats"]["wr_operations"], end=" ")' | sed 's/ $//'
    }
    if [ -n "${SHOT:-}" ]; then
        sleep "${TIMEOUT:-500}"
        python3 tools/qmp.py "$SOCKET" 'json:{"execute":"screendump","arguments":{"filename":"'"$SHOT"'"}}' >/dev/null
        echo "$arch: $SHOT; reads and writes: $(use)"
    else
        # Only the image: grep takes half a minute for the zeros after it.
        SIZE=$(wc -c <"$IMAGE") END_AT=$((SECONDS + ${TIMEOUT:-500}))
        written() { python3 -c 'import sys; sys.exit(b"STICK WAS HERE" not in open(sys.argv[1], "rb").read(int(sys.argv[2])))' "$STICK" "$SIZE"; }
        while [ $SECONDS -lt $END_AT ]; do
            ! written || break
            [ "${CASE:-}" != reach ] || [ $((SECONDS % 5)) != 0 ] || [[ ! "$(use 2>/dev/null)" =~ \ [1-9][0-9]*(\ own|$) ]] || break
            kill -0 "$QPID" 2>/dev/null || break
            sleep 1
        done
        if [ "${CASE:-}" = reach ]; then
            seen="$(use)"
            echo "$arch: reads and writes: $seen"
            [[ "$seen" =~ \ [1-9][0-9]*(\ own|$) ]] || fail "$arch: nothing was written to the computer's disks"
            stop
            wait "$QPID" 2>/dev/null || true
            QPID=
            continue
        fi
        written || fail "$arch: the Amiga wrote nothing to the stick"
        if [[ "${CASE:-}" =~ ^(keep|nodrivers)$ ]]; then
            sleep 30 # for something late
            seen="$(use)"
            echo "$arch: reads and writes: $seen"
            [[ "$seen" =~ ^own-nvme\ [0-9]+\ 0\ own-sata\ [0-9]+\ 0$ ]] || fail "$arch: the computer's disks were written to"
            for bus in nvme sata; do cmp -s "$HDF" "$TMP/$bus.img" || fail "$arch: the $bus disk has changed"; done
            if [ "$CASE" = keep ]; then
                grep -qa "internal_disks = no: [2-9] controller" "$LOG" || fail "$arch: the controllers were not kept"
                grep -qa "boot.modules: xhci.device: started" "$LOG" || fail "$arch: the Amiga has no USB"
                grep -qa "hostblk: no drive attached" "$LOG" || fail "$arch: the host served the stick"
            else
                grep -qa "hostblk: unit 0 attached" "$LOG" || fail "$arch: the host did not serve the stick"
                ! grep -a "boot.modules: .* started" "$LOG" || fail "$arch: a driver was started"
            fi
        elif [ "${CASE:-}" = other ]; then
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
[ "${CASE:-}" != reach ] || { echo "AS EXPECTED: with the settings as they come the Amiga writes to the computer's disks"; exit 0; }
[ -n "${SHOT:-}" ] || echo "ALL PASS: one image, ${ONLY:-x86_64 and aarch64}"
