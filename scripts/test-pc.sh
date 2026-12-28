#!/usr/bin/env bash
# board-pc (docs/boot-without-uefi.md) in QEMU: started by Limine, it has to bring Kickstart to a shell from
# the Amiga's own disk, by the Amiga's own drivers, take a typed command that writes to that disk, restart by
# Ctrl-Amiga-Amiga, and take another.
#
#   scripts/build-driver-rom.sh; scripts/test-pc.sh
#
# FIRMWARE=bios|uefi; from UEFI a stick as it comes starts the other board. CASE=stick: all on one USB stick, bigger than the image, and a USB keyboard. CASE=sata: SATA disks and a PS/2 keyboard. CASE=usb: both disks and the keyboard on xHCI.
# CASE=old: a PC from before PCI Express (BIOS only), with a SATA card. CASE=none: one with no PCI at all, where the
# board has to say why the guest gets no cards.
# CASE=keep: as stick, with an NVMe and a SATA disk in the PC that AmigaOS starts from, and internal_disks = no. Not one
#   byte of them may change. SETTINGS=' ' is the counter-test, and fails.
# SETTINGS='interrupts = lines' (or others) in M68K.CFG. With that one the interrupts have to come by the PC's lines.
#   printf's escapes work in it: '# \\0351\ninternal_disks = no' is a file with a letter in Latin-1.
# KEEP=DIR for the log. TIMEOUT= seconds. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
FIRMWARE="${FIRMWARE:-bios}" CASE="${CASE:-stick}" SETTINGS="${SETTINGS:-}" KEPT=
if [ "$CASE" = keep ]; then CASE=stick KEPT=yes SETTINGS="${SETTINGS:-internal_disks = no}"; fi
for f in nondistribution/DRIVERS.ROM nondistribution/m68k-machine.hdf; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-pc.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= LOG="$TMP/serial.log" HDF="$TMP/boot.hdf" IMG="$TMP/pc.img"
stop() { [ -z "$QPID" ] || kill "$QPID" 2>/dev/null || true; }
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$LOG" "$KEEP/" || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

cp nondistribution/m68k-machine.hdf "$HDF"
printf '%s\n' 'If EXISTS SYS:first' 'Echo >SYS:second here' 'Else' 'Echo >SYS:first here' 'EndIf' >"$TMP/startup"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null
printf '%b\n' "$SETTINGS" >"$TMP/M68K.CFG"
on_image=none
[ "$CASE" != stick ] || on_image="$HDF"
OUT="$IMG" HDF="$on_image" CONFIG="$TMP/M68K.CFG" LIMINE=yes DRIVERS=nondistribution/DRIVERS.ROM \
    KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" scripts/build-usb-image.sh >/dev/null
[ "$CASE" != stick ] || python3 -c 'import os, sys; os.truncate(sys.argv[1], 2 << 30)' "$IMG"

args=(-m 1024 -display none -vga std -serial "file:$LOG" -qmp "unix:$SOCKET,server=on,wait=off")
case "$FIRMWARE" in
    bios) ;;
    uefi)
        code="${OVMF_CODE:-}"
        for f in /opt/homebrew/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd; do
            [ -n "$code" ] || [ ! -f "$f" ] || code="$f"
        done
        [ -n "$code" ] || { echo "error: no OVMF found; set OVMF_CODE" >&2; exit 1; }
        args+=(-drive "if=pflash,format=raw,readonly=on,file=$code")
        ;;
    *) echo "error: no FIRMWARE=$FIRMWARE" >&2; exit 1 ;;
esac
boot="file=$IMG,format=raw,snapshot=on" disk="file=$HDF,format=raw"
case "$CASE" in
    stick) args+=(-M q35,i8042=off -device qemu-xhci -device usb-kbd -drive "file=$IMG,format=raw,if=none,id=b"
        -device usb-storage,drive=b,bootindex=0) ;;
    sata) args+=(-M q35 -drive "$boot,index=0,media=disk" -drive "$disk,index=1,media=disk") ;;
    usb) args+=(-M q35,i8042=off -device qemu-xhci -device usb-kbd -drive "$boot,if=none,id=b" -drive "$disk,if=none,id=d"
        -device usb-storage,drive=b,bootindex=0 -device usb-storage,drive=d) ;;
    old) args+=(-M pc -device ich9-ahci,id=sata -drive "$boot,index=0,media=disk" -drive "$disk,if=none,id=d"
        -device ide-hd,drive=d,bus=sata.0) ;;
    none) args+=(-M isapc -cpu qemu64 -drive "$boot,index=0,media=disk") ;;
    *) echo "error: no CASE=$CASE" >&2; exit 1 ;;
esac
if [ -n "$KEPT" ]; then
    cp "$HDF" "$TMP/before.hdf"
    for bus in nvme sata; do cp "$HDF" "$TMP/$bus.img"; done
    args+=(-drive "file=$TMP/nvme.img,format=raw,if=none,id=nvme" -device nvme,drive=nvme,serial=1
        -drive "file=$TMP/sata.img,format=raw,index=1,media=disk")
fi
touch "$LOG"
qemu-system-x86_64 "${args[@]}" 2>"$TMP/qemu.log" &
QPID=$!

fail() {
    echo "FAIL: $1 ($FIRMWARE, $CASE)" >&2
    cat "$TMP/qemu.log" >&2
    tr -d '\r' <"$LOG" | grep -a "BOARD-PC\|PCI:\|NOT\|NONE" | cut -c1-160 >&2 || true
    tail -4 "$LOG" | cut -c1-160 >&2
    exit 1
}
END_AT=$((SECONDS + ${TIMEOUT:-400}))
await() { # what, command...
    local what="$1"; shift
    until "$@"; do
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before: $what"
        ! grep -qa "BOARD-PC: \(PANIC\|STOPPED\)" "$LOG" || fail "the board stopped before: $what"
        [ $SECONDS -lt $END_AT ] || fail "not in time: $what"
        sleep 1
    done
}
says() { grep -qa "$1" "$LOG"; }
on_disk() {
    # The partition of the stick, as the disk that it is.
    [ "$CASE" != stick ] || dd if="$IMG" of="$HDF" bs=1048576 skip=256 count=$(($(wc -c <nondistribution/m68k-machine.hdf) >> 20)) 2>/dev/null
    "$XDFTOOL" -r "$HDF" list 2>/dev/null | grep -q "^ *$1 "
}
typed() { # a directory for the shell to make
    python3 tools/qmp.py "$SOCKET" key:m key:a key:k key:e key:d key:i key:r key:spc "key:$1" key:"$1" key:ret >/dev/null
    sleep 4
    on_disk "$1$1"
}

if [ "$FIRMWARE" = bios ]; then await "the start" says "started from BIOS"; else await "the start" says "started from 64-bit UEFI"; fi
if [ "$CASE" = none ]; then
    await "the reason" says "PCI: the guest gets NONE, as there is no PCI"
    await "Kickstart running all the same" says "progress: frame 500,"
    echo "ALL PASS: board-pc, $FIRMWARE, $CASE"
    exit
fi
untouched() { [ -z "$KEPT" ] || { cmp -s "$TMP/before.hdf" "$TMP/nvme.img" && cmp -s "$TMP/before.hdf" "$TMP/sata.img"; }; }
await "the first shell" on_disk first
await "a typed command" typed a
python3 tools/qmp.py "$SOCKET" 'json:{"execute":"input-send-event","arguments":{"events":[{"type":"key","data":{"down":true,"key":{"type":"qcode","data":"ctrl"}}},{"type":"key","data":{"down":true,"key":{"type":"qcode","data":"meta_l"}}},{"type":"key","data":{"down":true,"key":{"type":"qcode","data":"meta_r"}}}]}}' \
    sleep:0.3 'json:{"execute":"input-send-event","arguments":{"events":[{"type":"key","data":{"down":false,"key":{"type":"qcode","data":"ctrl"}}},{"type":"key","data":{"down":false,"key":{"type":"qcode","data":"meta_l"}}},{"type":"key","data":{"down":false,"key":{"type":"qcode","data":"meta_r"}}}]}}' >/dev/null
await "the shell after a restart" on_disk second
await "a typed command after the restart" typed b
untouched || fail "the PC's own disks have changed"
if [[ "$SETTINGS" == *lines* ]]; then
    says ", [1-9][0-9]* by line" || fail "no interrupt came by the PC's lines"
elif [ "$CASE" = usb ] || [ "$CASE" = stick ]; then
    says "interrupts: [1-9]" || fail "no interrupt came by message"
fi
echo "ALL PASS: board-pc, $FIRMWARE, $CASE${KEPT:+, and the disks of the PC are as they were}"
