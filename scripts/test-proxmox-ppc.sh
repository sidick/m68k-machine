#!/usr/bin/env bash
# The PowerPC beside the 68k on a real x86-64 processor: the USB image with `ppc = yes` in a VM on a Proxmox server (tools/proxmox.py), as
# its SATA disk. PPCProbe and then volamos' switchprobe run at the start of AmigaOS and have to pass.
#
#   scripts/build-driver-rom.sh; scripts/fetch-powerpc-library.sh; scripts/ppc-soak-images.sh; scripts/test-proxmox-ppc.sh
#
# From UEFI the PowerPC has to run on a processor of its own, as the VM has two, unless SETTINGS='ppc_thread = no'.
#
# FIRMWARE=uefi (board-qemu-q35), bios or limine (board-pc, from UEFI in the last). SETTINGS='...' more lines for M68K.CFG.
# HDF=FILE: another disk, whose last words are AWAIT, as for scripts/test-q35-ppc.sh.
# KEEP=DIR for serial.log. TIMEOUT= seconds.
#
# WHAT IT DOES TO THE VM: it is stopped, and sata0 is DELETED and then the image. At the end that is deleted too, and firmware and boot order are as
# before. Its other disks are not written to, also unused ones. The image has your Kickstart and AmigaOS in it, and a copy stays on the storage
# UPLOAD (default local, which needs the content type "Import"); each run replaces it. DISKS= is where sata0 goes (default local-lvm).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
FIRMWARE="${FIRMWARE:-uefi}" UPLOAD="${UPLOAD:-local}" DISKS="${DISKS:-local-lvm}" TIMEOUT="${TIMEOUT:-400}"
NAME=m68k-machine-test.raw LIMINE='' bios=ovmf
case "$FIRMWARE" in
    uefi) ;;
    bios) bios=seabios ;;
    limine) LIMINE=yes ;;
    *) echo "error: no FIRMWARE=$FIRMWARE" >&2; exit 1 ;;
esac
export LIMINE
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-proxmox-ppc.XXXXXX")" SERIAL='' CHANGED='' old_boot='' old_bios=''
vm() { python3 tools/proxmox.py "$@"; }
setting() { vm config | sed -n "s/^$1 = //p"; }
# It is an unused disk once it is taken out, and only that one goes.
drop_sata0() {
    local disk unused
    disk="$(setting sata0 | cut -d, -f1)"
    [ -n "$disk" ] || return 0
    vm set sata0=
    unused="$(vm config | DISK="$disk" awk '$1 ~ /^unused[0-9]+$/ && $3 == ENVIRON["DISK"] { print $1 }')"
    [ -z "$unused" ] || vm set "$unused="
}
finish() {
    [ -z "$SERIAL" ] || kill "$SERIAL" 2>/dev/null || true
    if [ -n "$CHANGED" ]; then
        [ "$(vm status)" = stopped ] || vm stop || true
        drop_sata0 || echo "warning: the test's disk may still be in the VM" >&2
        vm set "boot=$old_boot" "bios=$old_bios" || echo "warning: the VM's firmware and boot order are not as before" >&2
    fi
    [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP/serial.log" "$KEEP/" 2>/dev/null || true; }
    rm -rf "$TMP"
}
trap finish EXIT
fail() {
    echo "FAIL: $1 ($FIRMWARE)" >&2
    grep -a "^ppc\|PPC\|PANIC" "$TMP/serial.log" 2>/dev/null | tail -12 | cut -c1-160 >&2 || true
    exit 1
}

{ grep -v '^#' vm/M68K-USB.CFG; printf '%b\n' "${SETTINGS:-}"; } >"$TMP/M68K.CFG"
OUT="$TMP/image.raw" CONFIG="$TMP/M68K.CFG" HDF="${HDF:-nondistribution/ppc-soak/switch.hdf}" PPC="${PPC:-nondistribution/ppc}" \
    DRIVERS=nondistribution/DRIVERS.ROM KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" \
    scripts/build-usb-image.sh >/dev/null
vm upload "$TMP/image.raw" "$UPLOAD" import "$NAME"
rm "$TMP/image.raw"
old_boot="$(setting boot)" old_bios="$(setting bios)"
CHANGED=yes
[ "$(vm status)" = stopped ] || vm stop
drop_sata0
vm set "sata0=$DISKS:0,import-from=$UPLOAD:import/$NAME" boot=order=sata0 bios=$bios
vm start
export LC_ALL=C
vm serial $((TIMEOUT + 90)) >"$TMP/serial.log" 2>&1 &
SERIAL=$!
says() { grep -qa -- "$1" "$TMP/serial.log"; }
END_AT=$((SECONDS + TIMEOUT))
AWAIT="${AWAIT:-switchprobe: return code 0}"
until says "$AWAIT"; do
    { kill -0 "$SERIAL" 2>/dev/null && [ $SECONDS -lt $END_AT ]; } || fail "not in time: $AWAIT"
    ! says "BOARD-PC: \(PANIC\|STOPPED\)\|\[PANIC\]\|CPU HALTED CLEANLY\|X64 Exception Type\|PPC | Exception\|ppc: STUCK" || fail "the board stopped"
    sleep 1
done
HOW="in turns with"
case "$FIRMWARE ${SETTINGS:-}" in *"ppc_thread = no"*) ;; uefi*) HOW="on a processor of its own" ;; esac
says "ppc: .*$HOW" || fail "the PowerPC does not run $HOW"
grep -a "ppc: .*$HOW" "$TMP/serial.log" | head -1 | tr -d '\r'
[ -n "${HDF:-}" ] || says "PPCPROBE result: ALL PASS" || fail "PPCProbe"
[ "$(grep -ac "Booting Emu68-PowerPC Kernel" "$TMP/serial.log")" = 1 ] || fail "its kernel was started more than once"
for _ in $(seq 20); do says "^ppc: [0-9]* instructions.* jit: [1-9]" && break; sleep 1; done
says "^ppc: [0-9]* instructions.* jit: [1-9]" || fail "no native code of the PowerPC's"
grep -a "^ppc: [0-9]* instructions" "$TMP/serial.log" | tail -1 | tr -d '\r'
echo "ALL PASS: PowerPC ${HOW% with}, Proxmox, $FIRMWARE"
