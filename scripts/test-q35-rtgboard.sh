#!/usr/bin/env bash
# The graphics board on a PC's display (docs/rtgboard-protocol.md section 7), with rtgboard.card from the disk:
# Workbench opens on it at the display's own size, screens of the chipset's take the display over and give
# it back, and the pointer is where the tablet points. ROTATE=90 (180, 270): the same on a panel mounted on its side.
#
#   scripts/build-rtgboard-card.sh; scripts/test-q35-rtgboard.sh
#
# ARCH=aarch64 [ACCEL=hvf] for the ARM board (ROTATE=180 only, as its display is small). BOARD=pc for board-pc, started from BIOS off a stick, without the
# pointer: that is the guest's own there. It needs scripts/build-driver-rom.sh too.
# Native code (docs/jit-plan.md) has to have run, as it does by default. JIT=check: and none of it wrong. JIT=off or CPU_CORE=m68k-rs: without.
# KEEP=DIR for the log and the pictures. TIMEOUT= seconds. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" SRC=nondistribution/m68k-machine.hdf ROTATE="${ROTATE:-0}"
CC="${M68K_CC:-/opt/amiga/bin/m68k-amigaos-gcc}"
for f in "$ROM" "$SRC" "$CC"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
# The panel, and what a user in front of it sees.
WIDTH=1280 HEIGHT=800
[ "${ARCH:-x86_64}" != aarch64 ] || { WIDTH=800 HEIGHT=600; }
case "$ROTATE" in
    0 | 180) W=$WIDTH H=$HEIGHT ;;
    90 | 270) W=$HEIGHT H=$WIDTH ;;
    *) echo "error: no ROTATE=$ROTATE" >&2; exit 1 ;;
esac

[ $W -ge 640 ] || { echo "error: Workbench is never narrower than 640, and this display is $W: use ROTATE=180" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-rtgboard.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= LOG="$TMP/serial.log"
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.png "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

# Workbench on the mode of the display's size, with 32 bits: the number is by the size (display_id in rtgboard_card.c).
ID="$(printf '0x%08X' $((0x60001303 | (1 + (W * 5 + H * 3) % 0xFFF) << 16)))"
HDF="$TMP/boot.hdf"
DISPLAY_ID="$ID" DEPTH=24 scripts/patch-rtgboard-hdf.sh "$SRC" "$HDF" >"$TMP/patch.log" 2>&1 || { tail -5 "$TMP/patch.log" >&2; exit 1; }
"$CC" -std=c99 -O2 -Wall -Wextra -Werror -mcpu=68020 -noixemul -o "$TMP/ScreenProbe" m68k/screenprobe/screenprobe.c \
    -L"$(dirname "$CC")/../m68k-amigaos/ndk/lib/libs" -l:debug.lib -lamiga
"$XDFTOOL" -r "$HDF" read S/User-Startup "$TMP/user" >/dev/null
echo 'Run >NIL: Execute S:probe' >>"$TMP/user"
printf 'Wait 15\nC:ScreenProbe\n' >"$TMP/probe"
"$XDFTOOL" "$HDF" delete S/User-Startup + write "$TMP/user" S/User-Startup + write "$TMP/probe" S/probe \
    + write "$TMP/ScreenProbe" C/ScreenProbe >/dev/null
[ "${BOARD:-}" != pc ] || [ "${CPU_CORE:-vp}" = vp ] || { echo "error: board-pc is only built with vp here" >&2; exit 1; }
jit="${JIT:+jit = $JIT}"
printf 'interactive = yes\ndisk = writable\ndrivers = no\nrotate = %s\n%s\n' "$ROTATE" "$jit" >"$TMP/M68K.CFG"

if [ "${BOARD:-}" = pc ]; then
    printf 'rotate = %s\n%s\n' "$ROTATE" "$jit" >"$TMP/M68K.CFG"
    OUT="$TMP/pc.img" HDF="$HDF" CONFIG="$TMP/M68K.CFG" LIMINE=yes DRIVERS=nondistribution/DRIVERS.ROM KICKSTART="$ROM" \
        scripts/build-usb-image.sh >/dev/null
    touch "$LOG"
    qemu-system-x86_64 -m 1024 -display none -vga std -M q35,i8042=off -device qemu-xhci -device usb-kbd \
        -drive "file=$TMP/pc.img,format=raw,if=none,id=b" -device usb-storage,drive=b,bootindex=0 \
        -serial "file:$LOG" -qmp "unix:$SOCKET,server=on,wait=off" 2>"$TMP/qemu.log" &
else
    M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
        ./scripts/run-qemu-q35.sh -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
            $([ "${ARCH:-x86_64}" != aarch64 ] || echo -device ramfb) -device virtio-tablet-pci \
            -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
fi
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    tr -d '\r' <"$LOG" | grep -a "interactive: \|rtgboard\|SCREENPROBE [^m]" | LC_ALL=C uniq | tail -20 | cut -c1-160 >&2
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
point() { # the tablet at a place, as the user sees the display
    python3 -I - "$1" "$2" "$ROTATE" $WIDTH $HEIGHT <<'END' | xargs -0 python3 tools/qmp.py "$SOCKET"
import json, sys

x, y, turn, width, height = map(int, sys.argv[1:])
x, y = {0: (x, y), 90: (width - 1 - y, x), 180: (width - 1 - x, height - 1 - y), 270: (y, height - 1 - x)}[turn]
axis = lambda name, v, size: {"type": "abs", "data": {"axis": name, "value": (2 * v + 1) * 32768 // (2 * size)}}
print("json:" + json.dumps({"execute": "input-send-event", "arguments": {"events": [axis("x", x, width), axis("y", y, height)]}}), end="")
END
}
shot() { # name, what is to be on it within some seconds, and where
    local n
    for n in 1 2 3 4 5 6 7 8 9 10 11 12; do
        look "$@" && { echo "picture $1: $2 ${*:3}"; return; }
        sleep 0.5
    done
    fail "picture $1 shows no $2 ${*:3}"
}
look() {
    python3 tools/qmp.py "$SOCKET" "json:{\"execute\":\"screendump\",\"arguments\":{\"filename\":\"$TMP/$1.png\",\"format\":\"png\"}}" \
        "json:{\"execute\":\"screendump\",\"arguments\":{\"filename\":\"$TMP/shot.ppm\"}}" >/dev/null
    python3 -I - "$TMP/shot.ppm" "$ROTATE" "${@:2}" <<'END'
import sys

data = open(sys.argv[1], "rb").read()
kind, size, _, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
turn, what, where = int(sys.argv[2]), sys.argv[3], list(map(int, sys.argv[4:]))
def at(x, y):
    x, y = {0: (x, y), 90: (width - 1 - y, x), 180: (width - 1 - x, height - 1 - y), 270: (y, height - 1 - x)}[turn]
    return tuple(pixels[3 * (y * width + x) :][:3])
w, h = (width, height) if turn in (0, 180) else (height, width)
near = lambda a, b: all(abs(x - y) <= 8 for x, y in zip(a, b))
grey = lambda x, y: near(at(x, y), (170, 170, 170))
if what == "workbench":
    # To all edges: the title above, the window's frame at the right, and grey in between.
    ok = near(at(w // 2 + 100, 2), (255, 255, 255)) and grey(w // 2, h // 2) and at(w - 2, h // 2) != (0, 0, 0)
    ok = ok and at(2, h - 3) != (0, 0, 0)
elif what == "red":
    # ScreenProbe's last: a screen of the chipset's, whose picture has a black frame.
    ok = near(at(w // 2, h // 2), (255, 0, 0)) and at(3, 3) == at(w - 4, h - 4) == (0, 0, 0)
    # Nor any of the log's text beside it, which firmware's console on ARM has drawn there.
    ok = ok and not any(any(at(x, y)) for y in range(h) for x in (*range(2, 20), *range(w - 20, w - 2)))
elif what == "pointer":
    x, y = where
    red = [(i, j) for j in range(h) for i in range(w) if at(i, j)[0] > 200 and max(at(i, j)[1:]) < 100]
    ok = bool(red) and all(x - 2 <= i <= x + 20 and y - 2 <= j <= y + 24 for i, j in red)
sys.exit(not ok)
END
}

await 1 "rtgboard: graphics board attached, for a display of ${W}x$H"
await 1 "graphics board ${W}x$H at 1x"
await 1 "rtgboard: SetGC ${W}x$H committed: APPLIED, depth 24\|rtgboard: SetGC ${W}x$H committed: APPLIED, depth 32"
await 1 "SCREENPROBE Workbench: id .* ${W}x$H depth .* on the card 1, switch 1"
shot 1-workbench workbench
await 1 "SCREENPROBE shown 4"
shot 2-chipset red
await 1 "SCREENPROBE done"
shot 3-workbench-again workbench
runs="${JIT:-on}"
[ "${CPU_CORE:-vp}" = vp ] || runs=off # the backup core has none
case "$runs" in
    on) await 1 "jit: [0-9]* blocks, [1-9][0-9.]*% of the instructions were native code" ;;
    check) await 1 "jit: [0-9]* blocks, [1-9].* checks and NONE WRONG" ;;
esac
! grep -a "BLOCKS WRONG" "$LOG" || fail "native code that does not do what the interpreter does"
grep -a "^jit: [0-9]" "$LOG" | tail -1 | tr -d '\r' || true
[ "${BOARD:-}" != pc ] || { echo "ALL PASS: graphics board, board-pc, rotate = $ROTATE"; exit; }
for place in "$((W / 2)) $((H / 2))" "$((W - 40)) $((H - 60))" "60 $((H - 90))"; do
    # shellcheck disable=SC2086
    set -- $place
    point "$1" "$2"
    shot "4-pointer-$1-$2" pointer "$1" "$2"
done
echo "ALL PASS: graphics board, ${ARCH:-x86_64}, rotate = $ROTATE"
