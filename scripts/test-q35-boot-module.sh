#!/usr/bin/env bash
# Kickstart boots from a SATA disk with no disk driver of the host's (docs/boot-modules.md):
# the PCI bridge's board ROM starts the UNMODIFIED AmigaPorts sata.device, which mounts
# the partition. The UEFI board has disk = guest, so there is no hostblk drive to boot from.
# Startup-Sequence then writes a file and resets the machine, and adds to the file when it
# boots again. The file must be on the disk afterwards.
#
# DISK=one: a PC with one disk. The EFI partition, with the board, the ROM and the driver on
# it, and the Amiga's partition are both on that. Needs mtools and qemu-img.
# WRONG=baddriver has a file that is no driver: then nothing may boot.
# WRONG=nomodule leaves the driver out, and WRONG=onemissing has another module instead: then
# the host has to serve the disk after all.
#
# Needs what test-q35-sata.sh needs. Run by hand. x86 only: on QEMU's ARM board the driver
# finds no disk (docs/boot-modules.md).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
[ -f "$ROM" ] || { echo "error: Kickstart ROM $ROM not found" >&2; exit 1; }
DRIVER=nondistribution/emu68/sata.device
[ -f "$DRIVER" ] || ./scripts/build-emu68-sata.sh

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-boot-module.XXXXXX")"
QPID=
trap '[ -z "$QPID" ] || kill "$QPID" 2>/dev/null || true; rm -rf "$TMP"' EXIT

LAYOUT="${DISK:-two}"
DISK="$TMP/boot.hdf"
cp "${M68K_TEST_HDF:-nondistribution/m68k-machine.hdf}" "$DISK"
"$XDFTOOL" -r "$DISK" read S/Startup-Sequence "$TMP/old" >/dev/null
STAMP="booted-$RANDOM$RANDOM"
cat - "$TMP/old" >"$TMP/new" <<LINES
If EXISTS SYS:boot.log
  Echo >>SYS:boot.log "again-$STAMP"
Else
  Echo >SYS:boot.log "$STAMP"
  C:Info >>SYS:boot.log
  C:Wait 3
  C:Reboot
EndIf
LINES
"$XDFTOOL" "$DISK" delete S/Startup-Sequence + write "$TMP/new" S/Startup-Sequence >/dev/null
xdf_assert_absent "$DISK" Devs sata.device

{ cat vm/M68K.CFG; echo "disk = guest"; } >"$TMP/M68K.CFG"
[ "${WRONG:-}" = nomodule ] || echo 'module = \sata.device' >>"$TMP/M68K.CFG"
if [ "${WRONG:-}" = onemissing ]; then
    sed -i.bak 's/sata\.device/sata.devcie/' "$TMP/M68K.CFG"
    echo 'module = \sata.device' >>"$TMP/M68K.CFG" # stands for one for something else
fi
if [ "${WRONG:-}" = baddriver ]; then
    DRIVER="$TMP/sata.device"
    echo "no driver" >"$DRIVER"
fi

LOG="${SERIAL_LOG:-$TMP/serial.log}"
export BUILD_PROFILE=release
AT=0
if [ "$LAYOUT" = one ]; then
    EFI="${CARGO_TARGET_DIR:-target}/x86_64-unknown-uefi/release/board-qemu-q35.efi"
    cargo build -q --release -p board-qemu-q35 --target x86_64-unknown-uefi
    python3 -I scripts/build-vm-image.py --efi-x64 "$EFI" --efi-aa64 "$EFI" --rdb "$DISK" \
        --extra "M68K.CFG=$TMP/M68K.CFG" --extra "KICKSTART.ROM=$ROM" --extra "sata.device=$DRIVER" \
        "$TMP/one.qcow2" >/dev/null
    qemu-img convert -O raw "$TMP/one.qcow2" "$TMP/one.img"
    # The first sector of the second partition: byte 32 of its entry in the table at LBA 2.
    AT="$(python3 -I -c 'import struct,sys; f=open(sys.argv[1],"rb"); f.seek(1024+128+32); print(struct.unpack("<Q",f.read(8))[0])' "$TMP/one.img")"
    ESP_DISK="$TMP/one.img" ./scripts/run-qemu-q35.sh ${QEMU_EXTRA:-} >"$LOG" 2>&1 &
else
    ESP_FILE="$DRIVER" SATA_IMG="$DISK" M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" \
        ./scripts/run-qemu-q35.sh ${QEMU_EXTRA:-} >"$LOG" 2>&1 &
fi
QPID=$!
# The guest's log, off its disk.
SECTORS=$(($(wc -c <"$DISK") / 512))
read_log() {
    [ "$LAYOUT" != one ] || dd if="$TMP/one.img" of="$DISK" bs=512 skip="$AT" count="$SECTORS" 2>/dev/null
    "$XDFTOOL" -r "$DISK" read boot.log "$TMP/boot.log" >/dev/null 2>&1
}
fail() { echo "FAIL: $1" >&2; grep -aE "storage:|hostblk|boot.modules|\[sata|module" "$LOG" | tail -30 >&2; exit 1; }
for _ in $(seq "${TIMEOUT:-120}"); do
    sleep 1
    kill -0 "$QPID" 2>/dev/null || fail "QEMU ended early"
    read_log && grep -q "again-$STAMP" "$TMP/boot.log" && break
done
sleep 3 # the file system writes back
kill "$QPID" 2>/dev/null || true
wait "$QPID" 2>/dev/null || true
QPID=

grep -aE "boot.modules|\[sata|storage:|hostblk:" "$LOG" | sed 's/GUEST | //' | cut -c1-150 | awk '!s[$0]++'
read_log || fail "nothing booted"
echo "--- the guest"; cat "$TMP/boot.log"; echo "---"
grep -q "^$STAMP" "$TMP/boot.log" || fail "the file is not this run's"
grep -q "^again-$STAMP" "$TMP/boot.log" || fail "it did not boot again after the reset"
if [ "${WRONG:-}" = nomodule ] || [ "${WRONG:-}" = onemissing ]; then
    grep -qa "disk = guest: NOT done" "$LOG" || fail "the board did not say that it serves the disk"
    echo "ALL PASS: no driver, so the host served the disk"
    exit 0
fi
grep -qa "hostblk: no drive attached" "$LOG" || fail "the host served a disk"
grep -qa "boot.modules: sata.device: started" "$LOG" || fail "sata.device is not from the board ROM"
echo "ALL PASS: Kickstart booted from a SATA disk, twice, with sata.device from the board ROM"
