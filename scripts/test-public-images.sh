#!/usr/bin/env bash
# The image for everybody (docs/nightly-images.md), as it is and as a USB stick in QEMU, without licensed files. From
# each of these it has to reach AROS's desktop, by the picture on the screen, with the Amiga's own USB driver:
#
#   uefi-x86_64, uefi-aarch64, bios, and uefi-ia32: a 64-bit PC whose UEFI is a 32-bit one (not in CI: Ubuntu has no such firmware.
#   OVMF32_CODE=FILE, one without Secure Boot; Homebrew's QEMU brings it)
#
#   PARTS=target/parts scripts/build-usb-image.sh
#   scripts/test-public-images.sh [CASE...]
#
# What a Kickstart does with them is tested by hand: IMAGE= scripts/test-iso.sh.
# TIMEOUT= seconds for each (default 900). KEEP=DIR for the logs and pictures. ACCEL=hvf for the ARM one, on a Mac.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-public.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= # a socket's name has to be short
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; wait "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
    QPID=
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.{log,ppm} "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT
fail() { echo "FAIL: $case: $1" >&2; tr -d '\r' <"$LOG" | grep -av "progress:" | tail -25 | cut -c1-160 >&2; exit 1; }

[ $# -gt 0 ] || set -- uefi-x86_64 uefi-aarch64 bios uefi-ia32
for case in "$@"; do
    LOG="$TMP/$case.log" STICK="$TMP/stick.img" IMAGE=target/usb/m68k-machine-usb.img
    [ -f "$IMAGE" ] || { echo "error: $IMAGE not found; see the top of $0" >&2; exit 1; }
    # Nothing of anybody's. A Kickstart would also make the test another one.
    files="$(MTOOLS_SKIP_CHECK=1 mdir -b -i "$IMAGE@@1M" ::/)" || { echo "FAIL: $case: $IMAGE cannot be looked into" >&2; exit 1; }
    files+=$'\n'"$(MTOOLS_SKIP_CHECK=1 mdir -b -i "$IMAGE@@1M" ::/INSTALL ::/LICENSES)" || { echo "FAIL: $case: no installer on $IMAGE" >&2; exit 1; }
    for f in DRIVERS.ROM M68K.CFG README.TXT INSTALL/{BOOT.IMG,Prepare-disk,Prepare-disk.info,Install-to-disk,DiskWork,AmiPart} LICENSES/{DRIVERS,AMIPART}.TXT; do
        grep -q "/$f\$" <<<"$files" || { echo "FAIL: $case: no $f on $IMAGE" >&2; exit 1; }
    done
    if grep -i "KICKSTART.ROM\|AMIGA.ISO" <<<"$files"; then
        echo "FAIL: $case: $IMAGE is not for everybody" >&2; exit 1
    fi
    cp "$IMAGE" "$STICK"
    # A stick is bigger than the image.
    python3 -c 'import os, sys; os.truncate(sys.argv[1], 2 << 30)' "$STICK"
    : >"$LOG"
    END_AT=$((SECONDS + ${TIMEOUT:-900}))
    # With an NVMe disk, as most PCs have: its driver starts too.
    usb=(-blockdev driver=null-co,node-name=nvme0,size=1073741824,read-zeroes=on -device nvme,drive=nvme0,serial=nvme0
        -drive "file=$STICK,if=none,id=stick,format=raw" -device usb-storage,bus=usb.0,drive=stick,removable=on,bootindex=0
        -device usb-kbd,bus=usb.0 -device usb-mouse,bus=usb.0 -qmp "unix:$SOCKET,server=on,wait=off")
    case "$case" in
    uefi-x86_64 | uefi-aarch64)
        more=() accel=
        [ "$case" != uefi-aarch64 ] || more=(-device ramfb) accel="${ACCEL:-}" # virt has no display of its own
        ARCH=${case#uefi-} ACCEL=$accel ESP_DISK=none BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh \
            -device qemu-xhci,id=usb "${usb[@]}" ${more[@]+"${more[@]}"} >"$LOG" 2>&1 &
        started="disk = guest" drivers="a set of .* modules"
        ;;
    bios | uefi-ia32)
        fw=() started="started from BIOS" drivers="DRIVERS.ROM: .* modules"
        if [ "$case" = uefi-ia32 ]; then
            code="${OVMF32_CODE:-}"
            for f in /opt/homebrew/share/qemu/edk2-i386-code.fd; do
                [ -n "$code" ] || [ ! -f "$f" ] || code="$f"
            done
            [ -n "$code" ] || { echo "error: no 32-bit OVMF found; set OVMF32_CODE" >&2; exit 1; }
            fw=(-drive "if=pflash,format=raw,readonly=on,file=$code")
            started="started from 32-bit UEFI"
        fi
        qemu-system-x86_64 -M q35,i8042=off -m 1024 -display none -vga std -serial "file:$LOG" -device qemu-xhci,id=usb \
            "${usb[@]}" ${fw[@]+"${fw[@]}"} &
        ;;
    *) echo "error: no case $case" >&2; exit 1 ;;
    esac
    QPID=$!
    why="nothing yet"
    while :; do
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended"
        [ $SECONDS -lt $END_AT ] || fail "no desktop in time: $why"
        sleep 10
        python3 tools/qmp.py "$SOCKET" 'json:{"execute":"screendump","arguments":{"filename":"'"$TMP/$case.ppm"'"}}' >/dev/null 2>&1 || continue
        sleep 1
        ! why="$(python3 -I tools/is-aros-desktop.py "$TMP/$case.ppm" 2>&1)" || break
    done
    grep -qa "$started" "$LOG" || fail "not $started"
    grep -qa "$drivers" "$LOG" || fail "DRIVERS.ROM was not taken"
    grep -qa "boot.modules: nvme.device: started" "$LOG" || fail "its NVMe driver was not started"
    # That the Amiga has the stick by its own driver, and not from the host.
    grep -qa "boot.modules: xhci.device: started" "$LOG" || fail "its USB driver was not started"
    ! grep -qa "hostblk: unit 0 attached" "$LOG" || fail "the host served the disk"
    # AROS using a lock that is freed. It mostly gets away with it, and else crashes on some later night.
    ! grep -qa "BAD handler port" "$LOG" || fail "AROS sent a packet to a handler that is none"
    stop
    echo "PASS: $case: $why"
done
echo "ALL PASS: $*"
