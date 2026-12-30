#!/usr/bin/env bash
# The USB image as its user has it, on a real x86-64 processor: a VM on a Proxmox server (tools/proxmox.py) starts from a USB
# stick, chosen in its firmware's boot menu, with a keyboard and a mouse. The Amiga drives all of them itself, and writes down on the stick
# which keys, buttons and movements it gets. tools/proxmox_usb.py is the stick, so the file is then here.
#
#   scripts/build-driver-rom.sh; scripts/build-amigaports-drivers.sh ps2.resource; scripts/test-proxmox-usb.sh
#
# FIRMWARE=uefi (board-qemu-q35) or bios (board-pc).
# INPUT=usb: keyboard and mouse on the stick's xHCI controller, and in the boot menu too, once it is open.
# INPUT=ps2: the PC's own, which Proxmox moves (`ps2 = guest` from UEFI).
# MENU= is the stick's number in SeaBIOS' boot menu (default 2). In UEFI's it is found.
# KEEP=DIR for the logs, events.log and menu.png. TIMEOUT= seconds.
#
# WHAT IT DOES TO THE VM: it is stopped, and sata0 is taken from it, which leaves an unused disk. Firmware, display, tablet and usb0 to usb2 are
# changed, and put back at the end. It needs a serial port and an EFI disk, as scripts/test-proxmox.sh says. Nothing is uploaded.
# Never run two tests on the VM at a time: that left it with firmware settings that UEFI no longer started with.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
FIRMWARE="${FIRMWARE:-uefi}" INPUT="${INPUT:-usb}" TIMEOUT="${TIMEOUT:-180}" LOGGER=nondistribution/emu68/EventLog
case "$FIRMWARE" in
    uefi) bios=ovmf ;;
    bios) bios=seabios MENU="${MENU:-2}" ;;
    *) echo "error: no FIRMWARE=$FIRMWARE" >&2; exit 1 ;;
esac
case "$INPUT" in
    usb) devices=(keyboard mouse) ;;
    ps2) devices=() ;;
    *) echo "error: no INPUT=$INPUT" >&2; exit 1 ;;
esac
PORT="$(python3 -c 'import socket; s = socket.create_server(("127.0.0.1", 0)); print(s.getsockname()[1])')"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-proxmox-usb.XXXXXX")" SERIAL='' VNC='' USB='' BEFORE=''
vm() { python3 tools/proxmox.py "$@"; }
finish() {
    for pid in $SERIAL $VNC $USB; do kill "$pid" 2>/dev/null || true; done
    if [ -n "$BEFORE" ]; then
        [ "$(vm status)" = stopped ] || vm stop || true
        put_back || echo "WARNING: the VM's settings are not as they were" >&2
    fi
    [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.png "$KEEP/" 2>/dev/null || true; }
    rm -rf "$TMP" "$HOME/.cache/m68k-proxmox-vnc-$PORT"
}
trap finish EXIT
# A boot order with a disk that is gone would be refused, and every other setting with it.
without_sata0() { sed -E -e '/^boot = order=/s/([=;])sata0(;|$)/\1/' -e '/^boot = /s/;$//' -e '/^boot = order=$/d'; }
put_back() {
    local key line settings=()
    for key in bios vga tablet boot usb0 usb1 usb2; do
        line="$(sed -n "s/^$key = //p" <<<"$BEFORE")"
        settings+=("$key=$line")
    done
    vm set "${settings[@]}"
}
fail() {
    echo "FAIL: $1 ($FIRMWARE, input by $INPUT)" >&2
    tail -4 "$TMP/usb.log" "$TMP/serial.log" 2>/dev/null | cut -c1-160 >&2 || true
    exit 1
}

HDF="$TMP/boot.hdf" STICK="$TMP/stick.img"
cp nondistribution/m68k-machine.hdf "$HDF"
printf '%s\n' 'FailAt 30' 'SYS:EventLog SYS:events.log 120 SERIAL' 'Echo >SYS:done "INPUT" "TEST" "OVER"' >"$TMP/startup"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence + write "$LOGGER" EventLog >/dev/null
{ cat vm/M68K-USB.CFG; [ "$FIRMWARE $INPUT" != "uefi ps2" ] || echo "ps2 = guest"; } >"$TMP/M68K.CFG"
OUT="$STICK" CONFIG="$TMP/M68K.CFG" HDF="$HDF" DRIVERS=nondistribution/DRIVERS.ROM \
    KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" scripts/build-usb-image.sh >/dev/null

[ "$(vm status)" = stopped ] || vm stop
BEFORE="$(vm config)"
! grep -q '^sata0 ' <<<"$BEFORE" || { vm set sata0=; BEFORE="$(without_sata0 <<<"$BEFORE")"; }
vm set bios=$bios vga=qxl tablet=0 boot=order=usb0 usb0=spice,usb3=1 usb1=spice,usb3=1 usb2=spice,usb3=1
vm start
python3 tools/proxmox.py serial >>"$TMP/serial.log" 2>&1 & # at once: what is said before that is lost
SERIAL=$!
mkfifo "$TMP/commands"
python3 tools/proxmox_usb.py "stick=$STICK" ${devices[@]+"${devices[@]}"} <"$TMP/commands" >"$TMP/usb.log" 2>&1 &
USB=$!
exec 3>"$TMP/commands"
# In a shell of its own: with nobody at the other end it is killed, and this one still has to clean up.
say() { (printf '%s\n' "$@" >&3) || fail "the devices are gone"; }
for _ in $(seq 40); do [ "$(grep -c 'plugged in' "$TMP/usb.log")" = $((1 + ${#devices[@]})) ] && break; sleep 0.5; done
kill -0 $USB 2>/dev/null || fail "the devices were not plugged in"
password() { # of the next connection
    local file="$HOME/.cache/m68k-proxmox-vnc-$PORT"
    for _ in $(seq 100); do [ ! -s "$file" ] || break; sleep 0.1; done
    cat "$file"
}
screen() { VNC_PASSWORD="$(password)" python3 tools/rfb_client.py "$@" --to "127.0.0.1:$PORT" >/dev/null; }
open_screen() { # just before it is used: a password that waits too long is no longer taken
    [ -z "$VNC" ] || { kill "$VNC" 2>/dev/null || true; wait "$VNC" 2>/dev/null || true; }
    rm -f "$HOME/.cache/m68k-proxmox-vnc-$PORT"
    python3 -u tools/proxmox.py vnc "$PORT" >"$TMP/vnc.log" 2>&1 &
    VNC=$!
}
# Firmware looks for disks when it starts, and has to find them, so it starts again. UEFI not before it is done with its settings:
# they are on the EFI disk, and a reset while it writes there can leave a VM that never starts again.
said() { grep -qa "BdsDxe: " "$TMP/serial.log"; }
SILENT=0 # how often in a row
restart() {
    if [ "$FIRMWARE" = uefi ]; then
        for _ in $(seq 40); do said && break; sleep 1; done
        if said; then
            SILENT=0
        else # one in ten restarts of our VM ends so, at "Start boot option", and by now it writes nothing
            kill -0 $SERIAL 2>/dev/null || fail "the serial connection ended"
            SILENT=$((SILENT + 1))
            [ $SILENT -lt 3 ] ||
                fail "UEFI says nothing. If it does so every time, the VM needs a new EFI disk (the line is in scripts/test-proxmox.sh)"
            echo "(UEFI hangs, so once more)"
        fi
    else
        open_screen # before the menu, which does not wait long
        for _ in $(seq 20); do [ ! -s "$HOME/.cache/m68k-proxmox-vnc-$PORT" ] || break; sleep 0.5; done
    fi
    vm reset
    cat "$TMP/serial.log" >>"$TMP/before.log"
    : >"$TMP/serial.log" # what is asked of it from here on is about this start
}

# In time for the menu there is only the PC's keyboard: firmware looks for one on USB later.
menu() { # the keys that choose the stick, once the menu is open
    if [ "$FIRMWARE" = uefi ]; then
        # It is on the serial port as well, each character with its place.
        python3 -I - "$TMP/serial.log" <<'END'
import re, sys
text = open(sys.argv[1], "rb").read().decode("utf-8", "replace").rpartition('starting Boot0000 "BootManagerMenuApp"')[2]
rows = {}
for row, column, what in re.findall(r"\x1b\[(\d+);(\d+)H([^\x1b]+)", text):
    rows.setdefault(int(row), {})[int(column)] = what
lines = {row: "".join(parts[c] for c in sorted(parts)) for row, parts in rows.items()}
find = lambda name: next((row for row, line in lines.items() if name in line), None)
title, stick, end = find("Please select boot device"), find("m68k-machine stick"), find("ESC to exit")
if not (title and stick and end):
    sys.exit(1)
print("down " * (stick - title - 2) + "ret")  # a line is between them
END
        return
    fi
    # One more Esc would close SeaBIOS', so the lines of text on the screen say whether it is open.
    screen screenshot "$TMP/menu.ppm" 2>/dev/null || return 1
    python3 -I - "$TMP/menu.ppm" <<'END' || return 1
import sys
_, size, _, pixels = open(sys.argv[1], "rb").read().split(b"\n", 3)
w, h = map(int, size.split())
rows = [any(pixels[y * w * 3 : (y + 16) * w * 3]) for y in range(0, h - 15, 16)]
sys.exit(not (w == 720 and rows[:5] == [True, True, True, False, True] and sum(rows) >= 5))
END
    echo "$MENU"
}
# It asks for a moment only, and whoever misses it starts again. UEFI may start the stick by itself then, and has to be stopped
# before the Amiga writes to it. (SeaBIOS is busy with an empty disk and the network.)
passed_by() { grep -qa 'BdsDxe: loading .*m68k-machine stick' "$TMP/serial.log"; }
choice='' PATIENCE=20
[ "$FIRMWARE" = uefi ] || PATIENCE=30 # each look at its screen takes a new connection
for try in 1 2 3 4 5; do
    [ "$try" = 1 ] || echo "(no boot menu, so once more)"
    restart
    if [ "$FIRMWARE" = uefi ]; then
        for _ in $(seq 9); do passed_by || menu >/dev/null || vm keys esc esc esc; done
    fi
    MENU_BY=$((SECONDS + PATIENCE))
    until choice="$(menu)" || [ $SECONDS -ge $MENU_BY ] || passed_by; do
        if [ "$FIRMWARE" = bios ]; then vm keys esc; else sleep 1; fi
    done
    [ -z "$choice" ] || sleep 1 # for a last Esc, which closes the menu
    ! passed_by || choice=''
    [ -z "$choice" ] || break
done
[ -n "$choice" ] || fail "the boot menu does not open, or without the stick"
read -ra choice <<<"$choice"
if [ -n "${KEEP:-}" ] && command -v sips >/dev/null; then # only to look at, and it can come as the display changes its mode
    [ "$FIRMWARE" = bios ] || open_screen
    [ "$FIRMWARE" = bios ] || screen screenshot "$TMP/menu.ppm" 2>/dev/null || echo "(no picture of the menu)"
    [ ! -s "$TMP/menu.ppm" ] || sips -s format png "$TMP/menu.ppm" --out "$TMP/menu.png" >/dev/null
fi
if [ "$INPUT" = usb ]; then
    for key in "${choice[@]}"; do say "key ${key/ret/return}"; done
else
    vm keys "${choice[@]}"
fi

END_AT=$((SECONDS + TIMEOUT))
listening() { grep -qa "EventLog is listening" "$TMP/serial.log"; }
until listening; do
    ! grep -qa "BOARD-PC: \(PANIC\|STOPPED\)\|\[PANIC\]\|CPU HALTED CLEANLY\|X64 Exception Type" "$TMP/serial.log" || fail "the board stopped"
    { kill -0 $SERIAL && kill -0 $USB; } 2>/dev/null || fail "a connection ended"
    [ $SECONDS -lt $END_AT ] || fail "not in time: the Amiga"
    sleep 1
done
sleep 2
if [ "$INPUT" = usb ]; then
    say "key b" "key up" "key shift c" "move 40 20" "move -10 -5" "press left" "release left" "press right" "release right" \
        "press middle" "release middle" "key f10"
else
    vm keys b up shift-c
    open_screen
    VNC_PASSWORD="$(password)" PYTHONPATH=tools python3 - "$PORT" <<'END'
import sys, time
import rfb_client
s, *_ = rfb_client.connect("127.0.0.1", int(sys.argv[1]))
# The first says only where the pointer is. 8 and 16 are the wheel.
for x, y, buttons in [(100, 100, 0), (140, 120, 0), (130, 115, 0)] + [(130, 115, b) for b in (1, 0, 4, 0, 2, 0, 8, 0, 16, 0, 16, 0)]:
    rfb_client.send_pointer(s, x, y, buttons)
    time.sleep(0.2)
s.close()
END
    vm keys f10
fi
over() { grep -qa "INPUT TEST OVER" "$STICK"; }
until over; do [ $SECONDS -lt $((END_AT + 60)) ] || fail "not in time: the log on the stick"; sleep 1; done
sleep 3
say quit
wait $USB || fail "the devices"
USB=
grep -a "^usb: stick: " "$TMP/usb.log"

grep -qa "boot.modules: xhci.device: started" "$TMP/serial.log" || fail "the Amiga's USB driver was not started"
[ "$FIRMWARE" != uefi ] || grep -qa "hostblk: no drive attached" "$TMP/serial.log" || fail "the host served the stick"
[ "$INPUT" != ps2 ] || grep -qa "boot.modules: ps2.resource: started" "$TMP/serial.log" || fail "the Amiga's PS/2 driver was not started"
python3 -I - "$STICK" "$TMP/part.hdf" <<'END' || fail "no Amiga partition on the stick"
import struct, sys
data = open(sys.argv[1], "rb").read()
entries = [data[446 + i * 16 :][:16] for i in range(4)]
start, size = next(struct.unpack("<II", e[8:]) for e in entries if e[4] == 0x76)
whole = data[start * 512 : (start + size) * 512]
at = next(i for i in range(0, len(whole), 512) if whole[i : i + 4] == b"DOS\3")
open(sys.argv[2], "wb").write(whole[at:])
END
"$XDFTOOL" -r "$TMP/part.hdf" read events.log "$TMP/events.log" >/dev/null || fail "no events.log on the stick"
python3 -I - "$TMP/events.log" "$INPUT" <<'END' || { cat "$TMP/events.log" >&2; fail "the events are not as they should be"; }
import sys
lines = [line.split() for line in open(sys.argv[1], encoding="latin-1")]
assert lines.pop() == ["end"], "it ends too early"
usb = sys.argv[2] == "usb"
seen = [(int(c, 16), int(k, 16), int(q, 16), int(x), int(y)) for c, k, q, x, y in lines]
keys = [(k, q & 7) for c, k, q, _, _ in seen if c == 1 and k & 0x7F not in (0x7A, 0x7B)]
moves = [(x, y) for c, k, _, x, y in seen if c == 2 and k == 0xFF]
buttons = [k for c, k, _, _, _ in seen if c == 2 and k != 0xFF]
wheel = [k for c, k, _, _, _ in seen if c == 1 and k in (0x7A, 0x7B)]
bad = 0
for what, got, want in (
    ("keys", [(0xE0, 0) if key == (0x60, 0) and usb else key for key in keys], [(0x35, 0), (0xB5, 0), (0x4C, 0), (0xCC, 0), (0x60, 1), (0x33, 1), (0xB3, 1), (0xE0, 0), (0x59, 0), (0xD9, 0)]),
    ("movement", (sum(x for x, _ in moves), sum(y for _, y in moves)), (30, 15)),
    ("buttons", buttons, [0x68, 0xE8, 0x69, 0xE9, 0x6A, 0xEA]),
    ("wheel", wheel, [0x7A, 0x7B, 0x7B] if not usb else []),  # USB: the ROM's driver knows no wheel
):
    if got == want:
        print(f"{what}: right")
    else:
        bad += 1
        print(f"{what}: WRONG: {got}, not {want}")
if (0x60, 0) in keys and usb:
    print("(Shift is let go with the code for pressing it: a fault of Neptune's bootkeyboard.usbclass, docs/usb.md)")
sys.exit(bad != 0)
END
echo "ALL PASS: Proxmox, from a USB stick with $FIRMWARE, input by $INPUT"
