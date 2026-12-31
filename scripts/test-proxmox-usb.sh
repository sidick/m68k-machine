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
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-proxmox-usb.XXXXXX")"
# shellcheck source=lib/proxmox-stick.sh
. scripts/lib/proxmox-stick.sh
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

start_with_stick
choose_stick

END_AT=$((SECONDS + TIMEOUT))
until listening; do
    ! stopped || fail "the board stopped"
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
