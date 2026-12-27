#!/usr/bin/env bash
# The display's card as the guest's own (`display = guest`, docs/pcie-library.md section 14.8), with
# AmigaPorts' virtiogfx.card on the only display there is: the board shows the boot until the driver
# claims the card, Workbench opens on it, and after a restart the board has the display again until
# the driver comes back.
#
#   scripts/build-virtiogfx-card.sh; scripts/patch-virtiogfx-hdf.sh; scripts/test-q35-display.sh
#
# ARCH=aarch64 [ACCEL=hvf] for the ARM board. GPU=virtio-vga: the same card as a VGA too.
# CASE=host: without the setting, where the driver must find no card.
# CASE=vga: a card whose firmware driver goes on, as with any real one: QEMU's standard VGA. PCIEProbe
# claims it, sets a mode of its own, and gives the card back in it. x86 only.
# CASE=two: another display beside it, so that the board must keep to what it has without the setting.
# KEEP=DIR for the log and the pictures.
# TIMEOUT= seconds. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" CASE="${CASE:-guest}" GPU="${GPU:-virtio-gpu-pci}"
[ "$CASE" != vga ] || GPU=VGA
SRC=nondistribution/m68k-machine-virtiogfx.hdf
for f in "$ROM" "$SRC"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
case "$CASE" in guest | host | vga | two) ;; *) echo "error: no CASE=$CASE" >&2; exit 1 ;; esac

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-display.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= LOG="$TMP/serial.log"
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.png "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

HDF="$TMP/boot.hdf"
cp "$SRC" "$HDF"
cat >"$TMP/again" <<'END'
If NOT EXISTS SYS:once
  Echo >SYS:once "once"
  Wait 25
  Reboot
EndIf
END
"$XDFTOOL" -r "$HDF" read S/User-Startup "$TMP/user" >/dev/null
if [ "$CASE" = vga ]; then echo 'C:PCIEProbe DISPLAY'; else echo 'Run >NIL: Execute S:again'; fi >>"$TMP/user"
"$XDFTOOL" "$HDF" delete S/User-Startup + write "$TMP/user" S/User-Startup + write "$TMP/again" S/again \
    + write m68k/pcie-library/PCIEProbe C/PCIEProbe ||
    { echo "error: the test's files could not be put on the image" >&2; exit 1; }
{
    cat vm/M68K.CFG
    echo "drivers = no"
    [ "$CASE" = host ] || echo "display = guest"
} >"$TMP/M68K.CFG"

vga=()
[ "${ARCH:-x86_64}" = aarch64 ] || vga=(-vga none)
[ "$CASE" != two ] || if [ "${ARCH:-x86_64}" = aarch64 ]; then vga=(-device ramfb); else vga=(); fi
M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh ${vga[@]+"${vga[@]}"} -device "$GPU" \
        -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
        -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    tr -d '\r' <"$LOG" | grep -a "display\|virtiogfx\|keeps\|says nothing" | LC_ALL=C uniq | tail -15 | cut -c1-160 >&2
    tail -3 "$LOG" | cut -c1-160 >&2
    exit 1
}
END_AT=$((SECONDS + ${TIMEOUT:-600}))
await() { # times, text
    until [ "$(tr -d '\r' <"$LOG" | LC_ALL=C uniq | grep -ac "$2")" -ge "$1" ]; do
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before: $2"
        [ $SECONDS -lt $END_AT ] || fail "not in time: $2"
        sleep 0.2
    done
}
shot() { # name, what is to be on it within some seconds: "board", "workbench", or a size
    local n
    for n in 1 2 3 4 5 6 7 8 9 10 11 12; do
        look "$1" "$2" && return
        sleep 0.5
    done
    fail "picture $1 is not of the $2"
}
look() {
    python3 tools/qmp.py "$SOCKET" "json:{\"execute\":\"screendump\",\"arguments\":{\"filename\":\"$TMP/$1.png\",\"format\":\"png\"}}" >/dev/null
    python3 tools/qmp.py "$SOCKET" "json:{\"execute\":\"screendump\",\"arguments\":{\"filename\":\"$TMP/shot.ppm\"}}" >/dev/null
    python3 -I - "$TMP/shot.ppm" "$1" "$2" <<'END'
import sys

data = open(sys.argv[1], "rb").read()
kind, size, _, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
at = lambda x, y: tuple(pixels[3 * (y * width + x) :][:3])
# The board's picture has a black frame. Workbench is grey to the edges, with a white title.
edge = {at(x, y) for x in (20, width - 40) for y in range(height // 4, height * 3 // 4)}
middle = {at(x, height // 2 + 40) for x in range(width // 3, width * 2 // 3)}
seen = f"{width}x{height}"
if edge == {(0, 0, 0)} and middle != {(0, 0, 0)}:
    seen = "board"
elif (0, 0, 0) not in edge and at(width // 2, 3) != at(width // 2, height // 2):
    seen = "workbench"
print(f"picture {sys.argv[2]}: {seen}")
sys.exit(seen != sys.argv[3])
END
}

await 1 "interactive: display"
if [ "$CASE" = host ]; then
    await 1 "frame 3000,"
    shot 1-boot board
    ! grep -qa "claims" "$LOG" || fail "the driver got the card"
elif [ "$CASE" = two ]; then
    await 1 "display = guest: NOT done, as there"
    await 1 "frame 1000,"
    ! grep -qa "claims" "$LOG" || fail "the display was given all the same"
elif [ "$CASE" = vga ]; then
    await 1 "PCIEPROBE display: claimed"
    grep -qa "is the guest's (firmware's driver is not called" "$LOG" || fail "the board did not let go"
    sleep 1
    shot 1-claimed 320x200
    await 1 "PCIEPROBE display: released"
    sleep 1
    shot 2-released board
else
    await 1 "is the guest's (firmware"
    sleep 15
    shot 1-workbench workbench
    await 1 "is the board's again"
    shot 2-restarted board
    await 2 "is the guest's (firmware"
    sleep 20
    shot 3-workbench-again workbench
fi
echo "ALL PASS: display, case $CASE, $GPU"
