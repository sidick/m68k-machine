#!/usr/bin/env bash
# A USB stack on the Amiga side (docs/usb.md): Neptune and xhci.device, with usb = guest, on a
# controller of QEMU's. A stick with an Amiga partition, a keyboard and a mouse:
#   - the stack starts, and the Amiga restarts in the middle of a copy from the stick;
#   - then a file goes from the stick to RAM and back to the stick, and is compared here;
#   - keys and mouse of QEMU's arrive in a window, through USB and not through the host;
#   - a second stick is plugged in, read, and pulled out again.
#
#   scripts/build-usb.sh; scripts/test-q35-usb.sh
#
# ARCH=aarch64 for the ARM board. ACCEL=hvf. TIMEOUT= seconds. KEEP=DIR for the logs.
# USB=nec-usb-xhci is another controller (default qemu-xhci). HUB=1 puts keyboard and mouse
# behind a USB 1.1 hub. UAS=1 has the stick speak UAS. CARDS=old: the PC's own interrupt lines.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
RDBTOOL="${RDBTOOL:-$(dirname "$(command -v "$XDFTOOL")")/rdbtool}"

USB="${USB:-qemu-xhci}" KIT=nondistribution/usb
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
for f in "$ROM" nondistribution/m68k-machine.hdf "$RDBTOOL" $KIT/{xhci.device,UsbTest,Neptune/C/USBStart}; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-usb.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= # a socket's name has to be short
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

cat >"$TMP/startup" <<'END'
FailAt 30
Makedir RAM:T RAM:Env RAM:Env/Sys
Assign T: RAM:T
Assign ENV: RAM:Env
Assign ENVARC: SYS:Prefs/Env-Archive
C:USBStart >SYS:start.log xhci.device 1
Lab stick
Wait 1
Assign >NIL: UsbStick: EXISTS
If WARN
Skip BACK stick
EndIf
If NOT EXISTS SYS:again
Echo >SYS:again "yes"
Run >NIL: Execute S:copying
Wait 1
SYS:UsbTest reboot
Echo >S:notreset "yes"
EndIf
Date >SYS:copy.log
Copy UsbStick:data RAM:data
Date >>SYS:copy.log
Copy RAM:data UsbStick:back
Date >>SYS:copy.log
C:USBList >SYS:list.log
SYS:UsbTest input 60 >SYS:input.log
SYS:UsbTest mark "plug it in"
Lab second
Wait 1
Assign >NIL: Second: EXISTS
If WARN
Skip BACK second
EndIf
Copy Second:hello SYS:hello
SYS:UsbTest mark "pull it out"
Lab gone
Wait 1
Assign >NIL: Second: EXISTS
If NOT WARN
Skip BACK gone
EndIf
C:USBErrorlog >SYS:errors.log
Info >SYS:info.log
Echo >SYS:done "USB" "TEST" "OVER"
END
# Over and over, to be at it when the restart comes.
printf 'Lab again\nCopy UsbStick:data RAM:half\nSkip BACK again\n' >"$TMP/copying"
HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
add=()
for f in $KIT/Neptune/DEVS/USBClasses/*.usbclass; do add+=(+ write "$f" "Devs/USBClasses/${f##*/}"); done
for f in USBStart USBList USBErrorlog; do add+=(+ write "$KIT/Neptune/C/$f" "C/$f"); done
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence + write "$TMP/copying" S/copying \
    + makedir Devs/USBClasses + makedir Devs/USBHardware \
    + write $KIT/xhci.device Devs/USBHardware/xhci.device \
    + write $KIT/Neptune/LIBS/neptune.library Libs/neptune.library \
    + write $KIT/UsbTest UsbTest "${add[@]}" >/dev/null

stick() { # file cylinders device volume
    "$RDBTOOL" "$1" create chs="$2",4,32 + init + add start=2 end=$(($2 - 1)) name="$3" dostype=DOS3 >/dev/null
    "$XDFTOOL" "$1" open part="$3" + format "$4" ffs >/dev/null
}
stick "$TMP/one.hdf" 512 UST0 UsbStick
stick "$TMP/two.hdf" 128 UST1 Second
head -c 6000000 /dev/urandom >"$TMP/data"
echo "from the second stick" >"$TMP/hello"
"$XDFTOOL" "$TMP/one.hdf" open part=UST0 + write "$TMP/data" data
"$XDFTOOL" "$TMP/two.hdf" open part=UST1 + write "$TMP/hello" hello

KEYS=1 MOUSE=4 hub=() # ports; the second stick takes 3
[ -z "${HUB:-}" ] || { hub=(-device usb-hub,bus=usb.0,port=1); KEYS=1.1 MOUSE=1.2; }
storage=(-device usb-storage,bus=usb.0,port=2,drive=one)
[ -z "${UAS:-}" ] || storage=(-device usb-uas,bus=usb.0,port=2,id=uas -device scsi-hd,bus=uas.0,drive=one)
LOG="$TMP/serial.log"
{ cat vm/M68K.CFG; echo "pci = pcie"; echo "usb = guest"; } >"$TMP/M68K.CFG"
[ "${CARDS:-}" != old ] || echo "interrupts = lines" >>"$TMP/M68K.CFG"
M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh \
    -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
    -device "$USB,id=usb" "${hub[@]+"${hub[@]}"}" \
    -device "usb-kbd,bus=usb.0,port=$KEYS" -device "usb-mouse,bus=usb.0,port=$MOUSE" \
    -drive "file=$TMP/one.hdf,if=none,id=one,format=raw" "${storage[@]}" \
    -drive "file=$TMP/two.hdf,if=none,id=two,format=raw" \
    -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    tail -15 "$LOG" | cut -c1-160 >&2
    exit 1
}
END_AT=$((SECONDS + ${TIMEOUT:-400}))
await() { # command... , with what is awaited in $WHAT
    until "$@"; do
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before: $WHAT"
        [ $SECONDS -lt $END_AT ] || fail "not in time: $WHAT"
        sleep 1
    done
}
says() { WHAT="$1" await grep -qa "USBTEST $1" "$LOG"; }

says "input ready"
python3 tools/qmp.py "$SOCKET" move:-3000,-3000 sleep:1 button:left move:100,50 sleep:1 button:right \
    key:u key:s key:b key:esc
says "plug it in"
python3 tools/qmp.py "$SOCKET" \
    'json:{"execute":"device_add","arguments":{"driver":"usb-storage","id":"stick2","bus":"usb.0","port":"3","drive":"two"}}' >/dev/null
says "pull it out"
python3 tools/qmp.py "$SOCKET" 'json:{"execute":"device_del","arguments":{"id":"stick2"}}' >/dev/null
WHAT="the end" await grep -qa "USB TEST OVER" "$HDF"
sleep 2
stop
wait "$QPID" 2>/dev/null || true

for f in start copy list input errors info hello; do
    "$XDFTOOL" -r "$HDF" read "$( [ $f = hello ] && echo hello || echo $f.log)" "$TMP/$f.log" >/dev/null 2>&1 ||
        fail "no $f on the guest's disk"
done
cat "$TMP/copy.log" "$TMP/input.log"
grep -a "Neptune DevID" "$TMP/list.log" || true
grep -a "interrupt(s)" "$LOG" | tail -1 || true
xdf_assert_absent "$HDF" S notreset >/dev/null || fail "the Amiga did not restart"
"$XDFTOOL" -r "$TMP/one.hdf" open part=UST0 + read back "$TMP/back" >/dev/null || fail "no copy on the stick"
cmp "$TMP/data" "$TMP/back" || fail "the copy on the stick is not the original"
cmp "$TMP/hello" "$TMP/hello.log" || fail "the second stick's file is not the original"
grep -q "^UsbStick \[Mounted\]" "$TMP/info.log" || fail "the first stick is not there at the end"
! grep -q "^Second " "$TMP/info.log" || fail "the second stick is still there"
for want in "button 68 at 0,0" "button e8 at 0,0" "key 16 " "key 96 " "key 21 " "key 35 " "key c5 " "input over"; do
    grep -qF "$want" "$TMP/input.log" || fail "input: no $want"
done
awk -F'[ ,]' '/^button 69/ {ok = $4 > 0 && $5 > 0} END {exit !ok}' "$TMP/input.log" || fail "the mouse did not move"
! grep -a "interactive: first \(key\|pointer\)" "$LOG" || fail "the host had the input, not USB"
! grep -aE "^[0-9:]+\| *(1[0-9]|20)-" "$TMP/errors.log" || fail "errors in the stack's log"
echo "ALL PASS: USB on the Amiga side, on QEMU's $USB${HUB:+, with a hub}${UAS:+, with UAS}"
