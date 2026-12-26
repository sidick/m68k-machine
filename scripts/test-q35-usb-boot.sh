#!/usr/bin/env bash
# The Amiga boots from a USB stick with its own driver (docs/usb.md section 2): Neptune and
# xhci.device from the board ROM, usb = guest and disk = guest. The host serves no disk and no input.
#   - Both buttons of the USB mouse, held at start, open Kickstart's boot menu.
#   - The USB keyboard chooses "Boot With No Startup-Sequence", and types two commands in the shell.
#   - The Amiga restarts from there, and boots as usual. Keys and mouse arrive in a window.
#   - USBStart takes over with the classes on the disk, and they arrive again.
#
#   scripts/build-usb.sh; scripts/test-q35-usb-boot.sh
#
# ARCH=aarch64 for the ARM board. ACCEL=hvf. TIMEOUT= seconds. KEEP=DIR for the logs.
# USB=nec-usb-xhci is another controller. HUB=1: everything behind a USB 1.1 hub but the stick.
# DISK=one: the PC starts from the same stick, which has the EFI partition with the board, the ROM and
# the drivers on it, and the Amiga's partition. Needs mtools and qemu-img. Not with UAS=1.
# UAS=1 has the stick speak UAS, which firmware does not, so it cannot see the disk. CARDS=old: the PC's own interrupt lines.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

USB="${USB:-qemu-xhci}" KIT=nondistribution/usb
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
for f in "$ROM" nondistribution/m68k-machine.hdf $KIT/{UsbTest,boot/xhci.device,boot/usbromstart,Neptune/C/USBStart}; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-usb-boot.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= # a socket's name has to be short
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

cat >"$TMP/startup" <<'END'
FailAt 30
SYS:UsbTest input 60 >SYS:before.log
Makedir RAM:T RAM:Env RAM:Env/Sys
Assign T: RAM:T
Assign ENV: RAM:Env
Assign ENVARC: SYS:Prefs/Env-Archive
C:USBStart >SYS:start.log xhci.device 1
Wait 3
SYS:UsbTest input 60 >SYS:after.log
C:USBList >SYS:list.log
C:USBErrorlog >SYS:errors.log
Info >SYS:info.log
Echo >SYS:done "USB" "BOOT" "OVER"
END
HDF="$TMP/boot.hdf" LOG="$TMP/serial.log"
cp nondistribution/m68k-machine.hdf "$HDF"
add=()
for f in $KIT/Neptune/DEVS/USBClasses/*.usbclass; do add+=(+ write "$f" "Devs/USBClasses/${f##*/}"); done
for f in USBStart USBList USBErrorlog; do add+=(+ write "$KIT/Neptune/C/$f" "C/$f"); done
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence \
    + makedir Devs/USBClasses + makedir Devs/USBHardware \
    + write $KIT/xhci.device Devs/USBHardware/xhci.device \
    + write $KIT/Neptune/LIBS/neptune.library Libs/neptune.library \
    + write $KIT/UsbTest UsbTest "${add[@]}" >/dev/null

KEYS=1 MOUSE=4 hub=()
[ -z "${HUB:-}" ] || { hub=(-device usb-hub,bus=usb.0,port=1); KEYS=1.1 MOUSE=1.2; }
storage=(-device usb-storage,bus=usb.0,port=2,drive=boot)
[ -z "${UAS:-}" ] || storage=(-device usb-uas,bus=usb.0,port=2,id=uas -device scsi-hd,bus=uas.0,drive=boot)
{
    cat vm/M68K.CFG
    printf 'pci = pcie\nusb = guest\ndisk = guest\n'
    for f in neptune.library {hub,hubss,massstorage,bootmouse,bootkeyboard}.usbclass xhci.device usbromstart; do
        printf 'module = \\%s\n' "$f"
    done
    [ "${CARDS:-}" != old ] || echo "interrupts = lines"
} >"$TMP/M68K.CFG"
IMAGE="$HDF" AT=0
if [ "${DISK:-}" = one ]; then
    IMAGE="$TMP/one.img" AT=
    case "${ARCH:-x86_64}" in aarch64) triple=aarch64-unknown-uefi ;; *) triple=x86_64-unknown-uefi ;; esac
    cargo build -q --release -p board-qemu-q35 --target $triple
    efi="${CARGO_TARGET_DIR:-target}/$triple/release/board-qemu-q35.efi"
    extra=(--extra "M68K.CFG=$TMP/M68K.CFG" --extra "KICKSTART.ROM=$ROM")
    for f in $KIT/boot/*; do extra+=(--extra "${f##*/}=$f"); done
    python3 -I scripts/build-vm-image.py --efi-x64 "$efi" --efi-aa64 "$efi" --rdb "$HDF" "${extra[@]}" "$TMP/one.qcow2" >/dev/null
    qemu-img convert -O raw "$TMP/one.qcow2" "$IMAGE"
    # The first sector of the second partition: byte 32 of its entry in the table at LBA 2.
    AT="$(python3 -I -c 'import struct,sys; f=open(sys.argv[1],"rb"); f.seek(1024+128+32); print(struct.unpack("<Q",f.read(8))[0])' "$IMAGE")"
    export ESP_DISK=none
    storage=(-device usb-storage,bus=usb.0,port=2,drive=boot,bootindex=0)
fi
SECTORS=$(($(wc -c <"$HDF") / 512))
look() { # brings $HDF up to date
    [ "$IMAGE" = "$HDF" ] || dd if="$IMAGE" of="$HDF" bs=512 skip="$AT" count="$SECTORS" 2>/dev/null
}
ESP_FILE=$KIT/boot M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh -device "$USB,id=usb" "${hub[@]+"${hub[@]}"}" \
    -device "usb-kbd,bus=usb.0,port=$KEYS" -device "usb-mouse,bus=usb.0,port=$MOUSE" \
    -drive "file=$IMAGE,if=none,id=boot,format=raw" "${storage[@]}" \
    -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    grep -a "boot.modules\|storage:\|NOT" "$LOG" | tail -12 | cut -c1-160 >&2
    tail -3 "$LOG" | cut -c1-160 >&2
    exit 1
}
END_AT=$((SECONDS + ${TIMEOUT:-400}))
await() { # command... , with what is awaited in $WHAT
    until "$@"; do
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before: $WHAT"
        [ $SECONDS -lt $END_AT ] || fail "not in time: $WHAT"
        sleep 0.2
    done
}
# times text. The x86 board's log has each of the guest's lines twice, one after the other.
count() { [ "$(LC_ALL=C uniq "$LOG" | grep -ac "$2")" -ge "$1" ]; }
buttons() { # down
    python3 tools/qmp.py "$SOCKET" 'json:{"execute":"input-send-event","arguments":{"events":[
        {"type":"btn","data":{"down":'"$1"',"button":"left"}},{"type":"btn","data":{"down":'"$1"',"button":"right"}}]}}' >/dev/null
}
# QEMU drops what comes before the guest listens to the mouse, so press until the menu must be there.
held() { buttons true; count 1 "usbromstart: its init returned"; }
WHAT="the USB stack's start" await count 1 "usbromstart: .* starting"
WHAT="the end of the USB stack's start" await held
# Kickstart restarts by itself when the menu is left, and goes by the choice after that.
menu() { sleep 3; buttons false; python3 tools/qmp.py "$SOCKET" key:s sleep:2; count 2 "usbromstart: .* starting"; }
WHAT="the restart after a choice in the boot menu" await menu
WHAT="the USB stack's second start" await count 2 "usbromstart: its init returned"
typed() {
    sleep 5
    python3 tools/qmp.py "$SOCKET" key:ret key:m key:a key:k key:e key:d key:i key:r key:spc key:t key:y key:p key:e key:d key:ret
    sleep 3
    look
    "$XDFTOOL" -r "$HDF" list 2>/dev/null | grep -q "^ *typed "
}
WHAT="the command typed in the shell" await typed
! count 1 "USBTEST" || fail "Startup-Sequence ran after all"
python3 tools/qmp.py "$SOCKET" key:r key:e key:b key:o key:o key:t key:ret
WHAT="the restart from the shell" await count 3 "usbromstart: .* starting"

input() { # time
    WHAT="input window $1" await count "$1" "USBTEST input ready"
    python3 tools/qmp.py "$SOCKET" move:-3000,-3000 sleep:1 button:left move:100,50 sleep:1 button:right \
        key:u key:s key:b key:esc
}
input 1
input 2
over() { look; grep -qa "USB BOOT OVER" "$HDF"; }
WHAT="the end" await over
sleep 2
stop
wait "$QPID" 2>/dev/null || true
look

for f in before after start list errors info; do
    "$XDFTOOL" -r "$HDF" read $f.log "$TMP/$f.log" >/dev/null 2>&1 || fail "no $f on the guest's disk"
done
cat "$TMP/before.log" "$TMP/after.log"
grep -a "interrupt(s)" "$LOG" | tail -1 || true
for f in before after; do
    for want in "button 68 at 0,0" "button e8 at 0,0" "key 16 " "key 96 " "key 21 " "key 35 " "key c5 " "input over"; do
        grep -qF "$want" "$TMP/$f.log" || fail "input $f USBStart: no $want"
    done
    awk -F'[ ,]' '/^button 69/ {ok = $4 > 0 && $5 > 0} END {exit !ok}' "$TMP/$f.log" || fail "the mouse did not move $f USBStart"
done
! grep -a "hostblk: unit" "$LOG" || fail "the host served a disk"
! grep -a "interactive: first \(key\|pointer\)" "$LOG" || fail "the host had the input, not USB"
grep -qa "hid.usbclass: Bound .*Keyboard" "$TMP/errors.log" || fail "the class on the disk did not take over the keyboard"
# usbromstart looks for a Raspberry Pi's own port as unit 0, and for one unit more than there are.
! grep -aE "^[0-9:]+\| *(1[0-9]|20)-" "$TMP/errors.log" | grep -av "Opening xhci.device unit [02] failed" ||
    fail "errors in the stack's log"
echo "ALL PASS: ${DISK:+the PC and }the Amiga booted from USB, on QEMU's $USB${HUB:+, with a hub}${UAS:+, with UAS}"
