#!/usr/bin/env bash
# AmigaOS on the boards takes the date from the computer's clock, and sets it (docs/clock-protocol.md).
#
#   scripts/build-driver-rom.sh; scripts/test-clock.sh
#
# BOARD=pc (default) or q35. FIRMWARE=bios|uefi for pc; ARCH=aarch64 and ACCEL=hvf for q35.
# TIMEOUT= seconds. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
BOARD="${BOARD:-pc}" ROM=nondistribution/A1200.47.115.rom
for f in "$ROM" nondistribution/DRIVERS.ROM nondistribution/m68k-machine.hdf; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-clock.XXXXXX")" QPID=
LOG="$TMP/serial.log" HDF="$TMP/boot.hdf"
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; rm -rf "$TMP"' EXIT
cat nondistribution/m68k-machine.hdf >"$HDF"
cat >"$TMP/startup" <<'END'
FailAt 30
SetClock LOAD
Date >DH0:date1
Date 25-Dec-33 12:34:56
SetClock SAVE
Date 01-Jan-80 00:00:00
SetClock LOAD
Date >DH0:date2
Echo >DH0:done "CLOCK" "TEST" "OVER"
END
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null
touch "$LOG" "$TMP/M68K.CFG"
rtc=(-rtc base=2031-05-06T07:08:09)
if [ "$BOARD" = pc ]; then
    OUT="$TMP/pc.img" HDF=none KICKSTART="$ROM" CONFIG="$TMP/M68K.CFG" LIMINE=yes \
        DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh >/dev/null
    args=()
    if [ "${FIRMWARE:-bios}" = uefi ]; then
        code="${OVMF_CODE:-}"
        for f in /opt/homebrew/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd; do
            [ -n "$code" ] || [ ! -f "$f" ] || code="$f"
        done
        args=(-drive "if=pflash,format=raw,readonly=on,file=$code")
    fi
    qemu-system-x86_64 -M q35 -m 1024 -display none -vga std -serial "file:$LOG" -device qemu-xhci "${rtc[@]}" \
        -drive "file=$TMP/pc.img,format=raw,if=none,id=b" -device usb-storage,drive=b,bootindex=0 \
        -drive "file=$HDF,format=raw,index=1,media=disk" ${args[@]+"${args[@]}"} 2>"$TMP/qemu.log" &
else
    { cat vm/M68K.CFG; echo "pci = pcie"; echo "disk = guest"; } >"$TMP/all.cfg"
    mkdir "$TMP/files"
    cp nondistribution/DRIVERS.ROM "$TMP/files/"
    ESP_FILE="$TMP/files" M68K_CFG="$TMP/all.cfg" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
        ./scripts/run-qemu-q35.sh -m 1024 "${rtc[@]}" -drive "file=$HDF,if=none,id=boot,format=raw" \
        -device virtio-blk-pci,drive=boot >"$LOG" 2>&1 &
fi
QPID=$!
for _ in $(seq "${TIMEOUT:-300}"); do
    ! grep -qa "CLOCK TEST OVER" "$HDF" || break
    kill -0 "$QPID" 2>/dev/null || break
    sleep 1
done
sleep 2
stop
wait "$QPID" 2>/dev/null || true
grep -a "clock: " "$LOG" || true
fail() { echo "FAIL: $1 ($BOARD)" >&2; tail -20 "$LOG" | cut -c1-160 >&2; exit 1; }
grep -qa "CLOCK TEST OVER" "$HDF" || fail "the script did not get to its end"
read="$("$XDFTOOL" -r "$HDF" type date1)" set="$("$XDFTOOL" -r "$HDF" type date2)"
echo "read: $read; set, and read again: $set"
[[ "$read" == *06-May-31\ 07:* ]] || fail "not the computer's date"
[[ "$set" == *25-Dec-33\ 12:3* ]] || fail "the clock was not set"
echo "ALL PASS: clock on $BOARD"
