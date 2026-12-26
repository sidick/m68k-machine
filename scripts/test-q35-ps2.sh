#!/usr/bin/env bash
# The PC's PS/2 keyboard and mouse as the guest's own (`ps2 = guest`, docs/ps2.md), with ps2.resource
# started from the bridge's board ROM: the boot menu comes with both mouse buttons held and is answered
# with a key; the shell takes what is typed; and EventLog, on the Amiga, writes down keys, qualifiers,
# five buttons, wheel and movement. All after a restart as well, by Ctrl-Amiga-Amiga.
#
#   FROM=~/src scripts/build-amigaports-drivers.sh ps2.resource@main; scripts/test-q35-ps2.sh
#
# CASE=host: ps2 = host, the default. The same keys come by the `input` card, and the driver finds nothing.
# CASE=lines: the board without message interrupts.
# CASE=set: the driver from nondistribution/DRIVERS.ROM (scripts/build-driver-rom.sh), with all the others.
#
# TIMEOUT= seconds. KEEP=DIR for the logs. SHOT=FILE.png a picture of the boot menu.
# x86 only, as the ARM board has no such controller. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" CASE="${CASE:-guest}"
DRIVER="${DRIVER:-nondistribution/emu68/ps2.resource}" LOGGER=nondistribution/emu68/EventLog
for f in "$ROM" nondistribution/m68k-machine.hdf "$DRIVER" "$LOGGER"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
case "$CASE" in guest | host | lines | set) ;; *) echo "error: no CASE=$CASE" >&2; exit 1 ;; esac

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-ps2.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= LOG="$TMP/serial.log"
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
cat >"$TMP/startup" <<'END'
FailAt 30
If EXISTS SYS:one.log
SYS:EventLog SYS:two.log 120 SERIAL
Echo >SYS:done "PS2" "TEST" "OVER"
Else
SYS:EventLog SYS:one.log 120 SERIAL
EndIf
END
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence + write "$LOGGER" EventLog >/dev/null
{
    cat vm/M68K.CFG
    echo "pci = pcie"
    [ "$CASE" = set ] || echo 'module = \ps2.resource'
    [ "$CASE" = host ] || echo "ps2 = guest"
    [ "$CASE" != lines ] || echo "interrupts = lines"
} >"$TMP/M68K.CFG"
mkdir "$TMP/files"
LAST="ps2.resource: started" # what the boot menu comes after
if [ "$CASE" = set ]; then
    cp nondistribution/DRIVERS.ROM "$TMP/files/"
    LAST="usbromstart: its init returned"
else
    cp "$DRIVER" "$TMP/files/ps2.resource"
fi
ESP_FILE="$TMP/files" M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
        -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    tr -d '\r' <"$LOG" | grep -a "ps2\|boot.modules\|NOT" | LC_ALL=C uniq | tail -15 | cut -c1-160 >&2
    tail -3 "$LOG" | cut -c1-160 >&2
    exit 1
}
END_AT=$((SECONDS + ${TIMEOUT:-500}))
await() { # command... , with what is awaited in $WHAT
    until "$@"; do
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before: $WHAT"
        [ $SECONDS -lt $END_AT ] || fail "not in time: $WHAT"
        sleep 0.2
    done
}
count() { [ "$(tr -d '\r' <"$LOG" | LC_ALL=C uniq | grep -ac "$2")" -ge "$1" ]; }
qmp() { python3 tools/qmp.py "$SOCKET" "$@" >/dev/null; }
on_disk() { "$XDFTOOL" -r "$HDF" list 2>/dev/null | grep -q "^ *$1 "; }
hold() { # down kind name...
    local down="$1" kind="$2" events= name
    shift 2
    for name in "$@"; do
        if [ "$kind" = btn ]; then
            events+=",{\"type\":\"btn\",\"data\":{\"down\":$down,\"button\":\"$name\"}}"
        else
            events+=",{\"type\":\"key\",\"data\":{\"down\":$down,\"key\":{\"type\":\"qcode\",\"data\":\"$name\"}}}"
        fi
    done
    qmp "json:{\"execute\":\"input-send-event\",\"arguments\":{\"events\":[${events#,}]}}"
}
say() { # text on the US keyboard, then Return
    local text="$1" keys=() i c
    for ((i = 0; i < ${#text}; i++)); do
        c="${text:i:1}"
        [ "$c" != " " ] || c=spc
        keys+=("key:$c")
    done
    qmp "${keys[@]}" key:ret
}
events() { # which log, times
    WHAT="EventLog number $1" await count "$1" "EventLog is listening"
    sleep 1
    if [ "$CASE" != host ]; then
        qmp move:40,20 sleep:0.3 move:-10,-5 sleep:0.3 button:left button:right button:middle button:side button:extra \
            button:wheel-up button:wheel-down button:wheel-down
        hold true key ctrl
        qmp button:wheel-up
        hold false key ctrl
    fi
    qmp key:b key:up key:kp_8 key:print key:pause key:meta_l key:home key:compose key:f11 key:num_lock
    hold true key shift
    qmp key:c
    hold false key shift
    qmp key:caps_lock key:d key:caps_lock
    hold true key e
    sleep 2
    hold false key e
    qmp key:f10
}
reset() {
    hold true key ctrl meta_l meta_r
    sleep 0.3
    hold false key ctrl meta_l meta_r
}

if [ "$CASE" != host ]; then
    # QEMU drops what comes before the guest listens to the mouse, so press until the menu must be there.
    WHAT="QEMU" await [ -S "$SOCKET" ]
    held() { hold true btn left right; count 1 "$LAST"; }
    WHAT="the driver's start" await held
    grep -qa "ps2 = guest: ports 0x60" "$LOG" || fail "the board did not give the controller"
    menu() {
        sleep 4
        hold false btn left right
        [ -z "${SHOT:-}" ] || [ -f "$SHOT" ] || qmp "json:{\"execute\":\"screendump\",\"arguments\":{\"filename\":\"$SHOT\",\"format\":\"png\"}}"
        qmp key:s sleep:2
        count 2 "$LAST"
    }
    WHAT="the restart after a choice in the boot menu" await menu
    typed() { sleep 5; say "makedir typed"; sleep 3; on_disk typed; }
    WHAT="the command typed in the shell" await typed
    ! count 1 "EventLog is listening" || fail "Startup-Sequence ran after all"
    reset
fi
events 1
WHAT="the first log" await on_disk one.log
sleep 3
if [ "$CASE" = host ]; then say reboot; else reset; fi
events 2
over() { grep -qa "PS2 TEST OVER" "$HDF"; }
WHAT="the end" await over
sleep 2
stop
wait "$QPID" 2>/dev/null || true

for f in one two; do
    "$XDFTOOL" -r "$HDF" read $f.log "$TMP/$f.log" >/dev/null 2>&1 || fail "no $f.log on the guest's disk"
done
if [ "$CASE" = host ]; then
    grep -qa "ps2.resource: its init returned 0" "$LOG" || fail "the driver did not decline"
fi
python3 -I - "$CASE" "$TMP/one.log" "$TMP/two.log" <<'END' || fail "the events are not as they should be"
import sys

case, *files = sys.argv[1:]
bad = 0
for name in files:
    lines = [line.split() for line in open(name, encoding="latin-1")]
    assert lines.pop() == ["end"], f"{name} ends too early"
    seen = [(int(c, 16), int(k, 16), int(q, 16), int(x), int(y)) for c, k, q, x, y in lines]
    keys = [(k, q & 0x3FF) for c, k, q, _, _ in seen if c == 1]
    print(name, len(seen), "events, keys:", " ".join(f"{k:02x}/{q:x}" for k, q in keys))

    def want(what, true):
        global bad
        if not true:
            bad += 1
            print(f"{name}: WRONG: {what}")

    def tapped(key, qualifiers=0):
        return (key, qualifiers) in keys and (key | 0x80, qualifiers) in keys

    want("b", tapped(0x35))
    want("cursor up", tapped(0x4C))
    want("Shift and c", (0x60, 1) in keys and tapped(0x33, 1) and (0xE0, 0) in keys)
    if case == "host":
        continue
    want("8 on the keypad", tapped(0x3E, 0x100))
    want("( on the keypad", tapped(0x5A, 0x100))
    for key, what in ((0x6D, "Print Screen"), (0x6E, "Pause"), (0x70, "Home"), (0x5F, "F11, Help")):
        want(what, tapped(key))
    want("left Amiga", (0x66, 0x40) in keys and (0xE6, 0) in keys)
    want("Menu as right Amiga", (0x67, 0x80) in keys and (0xE7, 0) in keys)
    want("Caps Lock", (0x62, 4) in keys and tapped(0x22, 4) and (0xE2, 0) in keys)
    want("a held key repeats, and is let go", sum(k == (0x12, 0x200) for k in keys) >= 3 and (0x92, 0) in keys)
    moves = [(x, y) for c, k, _, x, y in seen if c == 2 and k == 0xFF]
    want(f"movement, {moves}", sum(x for x, _ in moves) == 30 and sum(y for _, y in moves) == 15)
    buttons = [(k, q) for c, k, q, _, _ in seen if c == 2 and k != 0xFF]
    want(f"three buttons, {buttons}", [k for k, _ in buttons] == [0x68, 0xE8, 0x69, 0xE9, 0x6A, 0xEA]
         and [q & 0x7000 for _, q in buttons] == [0x4000, 0, 0x2000, 0, 0x1000, 0])
    for group in (1, 0x16):
        got = [k for c, k, _, _, _ in seen if c == group and k & 0x7F in (0x7A, 0x7B, 0x7E)]
        want(f"fourth button and wheel as class {group:#x}, {[hex(k) for k in got]}",
             got == [0x7E, 0xFE, 0x7A, 0xFA, 0x7B, 0xFB, 0x7B, 0xFB, 0x7A, 0xFA])
    want("Ctrl with the wheel", (0x16, 0x7A, 8) in [(c, k, q & 0xFF) for c, k, q, _, _ in seen])
sys.exit(bad != 0)
END
echo "ALL PASS: PS/2, case $CASE"
