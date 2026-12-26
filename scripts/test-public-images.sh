#!/usr/bin/env bash
# The images for everybody (docs/nightly-images.md), as they are and as USB sticks in QEMU, without licensed files:
#
#   uefi-x86_64, uefi-aarch64   m68k-machine-usb.img has to reach AROS's desktop, by the picture on the screen
#   pc-bios, pc-uefi            m68k-machine-pc.img has to start, find its drivers' file and ask for a Kickstart
#
#   PARTS=target/parts scripts/build-usb-image.sh; PARTS=target/parts scripts/build-pc-image.sh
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

[ $# -gt 0 ] || set -- uefi-x86_64 uefi-aarch64 pc-bios pc-uefi
for case in "$@"; do
    LOG="$TMP/$case.log" STICK="$TMP/stick.img" IMAGE=target/usb/m68k-machine-usb.img
    [[ "$case" != pc-* ]] || IMAGE=target/pc/m68k-machine-pc.img
    [ -f "$IMAGE" ] || { echo "error: $IMAGE not found; see the top of $0" >&2; exit 1; }
    # Nothing of anybody's. A Kickstart would also make the test another one.
    files="$(MTOOLS_SKIP_CHECK=1 mdir -b -i "$IMAGE@@1M" ::/)" || { echo "FAIL: $case: $IMAGE cannot be looked into" >&2; exit 1; }
    for f in DRIVERS.ROM M68K.CFG README.TXT; do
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
    case "$case" in
    uefi-*)
        more=() accel=
        [ "$case" != uefi-aarch64 ] || more=(-device ramfb) accel="${ACCEL:-}" # virt has no display of its own
        ARCH=${case#uefi-} ACCEL=$accel ESP_DISK=none BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh \
            -device qemu-xhci,id=usb -drive "file=$STICK,if=none,id=stick,format=raw" \
            -device usb-storage,bus=usb.0,drive=stick,removable=on,bootindex=0 -device usb-kbd,bus=usb.0 \
            ${more[@]+"${more[@]}"} -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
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
        grep -qa "a set of .* modules" "$LOG" || fail "DRIVERS.ROM was not taken"
        ;;
    pc-*)
        fw=()
        if [ "$case" = pc-uefi ]; then
            code="${OVMF_CODE:-}"
            for f in /opt/homebrew/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd; do
                [ -n "$code" ] || [ ! -f "$f" ] || code="$f"
            done
            [ -n "$code" ] || { echo "error: no OVMF found; set OVMF_CODE" >&2; exit 1; }
            fw=(-drive "if=pflash,format=raw,readonly=on,file=$code")
        fi
        qemu-system-x86_64 -M q35 -m 1024 -display none -vga std -serial "file:$LOG" -device qemu-xhci \
            -drive "file=$STICK,format=raw,if=none,id=b" -device usb-storage,drive=b,bootindex=0 ${fw[@]+"${fw[@]}"} &
        QPID=$!
        why="$([ "$case" = pc-bios ] && echo "started from BIOS" || echo "started from 64-bit UEFI")"
        until grep -qa "BOARD-PC: STOPPED, as there is no KICKSTART.ROM" "$LOG"; do
            kill -0 "$QPID" 2>/dev/null || fail "QEMU ended"
            [ $SECONDS -lt $END_AT ] || fail "it did not ask for a Kickstart in time"
            sleep 1
        done
        grep -qa "$why" "$LOG" || fail "not $why"
        ;;
    *) echo "error: no case $case" >&2; exit 1 ;;
    esac
    stop
    echo "PASS: $case: $why"
done
echo "ALL PASS: $*"
