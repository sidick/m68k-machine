#!/usr/bin/env bash
# A SANA-II driver for a PCI network card on the UEFI board, without a TCP/IP stack
# (docs/realtek-network.md, docs/intel-network.md): SanaStress of AmigaPorts' drivers pings QEMU's gateway with frames of all
# sizes and goes offline and online between them, unloads the driver and starts again. Before
# that it restarts the Amiga with the card receiving, which has to be harmless. Then
# sana2loop's SanaConform asks the driver everything the standard has. test-q35-prismnet.sh is
# the one with TCP/IP.
#
#   test-q35-sana.sh [DRIVER_FILE [QEMU_CARD [INFO_PROGRAM]]]
#   default: nondistribution/emu68/realteknet.device rtl8139 nondistribution/emu68/RealtekNetInfo
#   e1000, e1000e and igb are for nondistribution/emu68/intelgigabit.device and IntelGigabitInfo
#
# Needs licensed media and tools CI does not have, so it is run by hand: a Kickstart ROM
# ($KICKSTART_ROM), nondistribution/m68k-machine.hdf, nondistribution/emu68/
# (scripts/build-amigaports-drivers.sh), SanaConform ($SANACONFORM, default
# ~/src/sana2loop/build/SanaConform), xdftool, QEMU, OVMF.
#
# SANASTRESS= another SanaStress than the one built with the driver, which is beside it.
# ARCH=aarch64 for the ARM board. PINGS=600. TIMEOUT=400. CARDS=old: as if the card were from
# before PCI 2.3 (docs/pcie-library.md section 14.7), x86 only.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

DRIVER="${1:-nondistribution/emu68/realteknet.device}" CARD="${2:-rtl8139}"
INFO="${3:-nondistribution/emu68/RealtekNetInfo}"
CONFORM="${SANACONFORM:-$HOME/src/sana2loop/build/SanaConform}"
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" PINGS="${PINGS:-600}"
NAME="${DRIVER##*/}"
STRESS="${SANASTRESS:-$(dirname "$DRIVER")/SanaStress-${NAME%.device}}" # the driver's own
for f in "$ROM" nondistribution/m68k-machine.hdf "$DRIVER" "$INFO" "$STRESS" "$CONFORM"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-sana.XXXXXX")"
QPID=
# run-qemu-q35.sh builds first, so there may be no QEMU yet, or a cargo below it.
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT

# The end marker is not in the script as such, to be found in the image only when written.
cat >"$TMP/startup" <<END
FailAt 30
If NOT EXISTS SYS:again
Echo >SYS:again "yes"
SYS:SanaStress $NAME reboot >SYS:reboot.log
Echo >S:notreset "yes"
EndIf
SYS:Info >SYS:sana.log
SYS:SanaStress $NAME $PINGS >>SYS:sana.log
SYS:SanaStress $NAME unload >>SYS:sana.log
SYS:SanaStress $NAME $PINGS >>SYS:sana.log
SYS:SanaConform 0 DEVICE $NAME CONFIG ONLINE >>SYS:sana.log
SYS:Info >>SYS:sana.log
Echo >SYS:done "SANA" "TEST" "OVER"
END
HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence \
    + write "$DRIVER" "Devs/$NAME" + write "$INFO" Info + write "$STRESS" SanaStress \
    + write "$CONFORM" SanaConform >/dev/null

LOG="$TMP/serial.log"
cp vm/M68K.CFG "$TMP/M68K.CFG"
echo "pci = pcie" >>"$TMP/M68K.CFG"
[ "${CARDS:-}" != old ] || echo "interrupts = lines" >>"$TMP/M68K.CFG"
M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh \
    -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
    -netdev user,id=net -device "$CARD,netdev=net,romfile=" >"$LOG" 2>&1 &
QPID=$!
for _ in $(seq "${TIMEOUT:-400}"); do
    ! grep -qa "SANA TEST OVER" "$HDF" || break
    kill -0 "$QPID" 2>/dev/null || break
    sleep 1
done
sleep 2
stop
wait "$QPID" 2>/dev/null || true

fail() { echo "FAIL: $1" >&2; exit 1; }
"$XDFTOOL" -r "$HDF" read sana.log "$TMP/sana.log" >/dev/null 2>&1 || { tail -5 "$LOG" >&2; fail "no sana.log on the guest's disk"; }
"$XDFTOOL" -r "$HDF" read reboot.log "$TMP/reboot.log" >/dev/null 2>&1 || fail "no reboot.log on the guest's disk"
cat "$TMP/reboot.log" "$TMP/sana.log"
grep -q "^ping before reboot ok" "$TMP/reboot.log" || fail "no ping before the restart"
xdf_assert_absent "$HDF" S notreset >/dev/null || fail "the Amiga did not restart"
grep -qa "SANA TEST OVER" "$HDF" || fail "the test did not end"
[ "$(grep -c "^pings ok $PINGS of $PINGS, failed 0" "$TMP/sana.log")" = 2 ] || fail "not every ping was answered, twice"
[ "$(grep -c "^read ordering ok" "$TMP/sana.log")" = 2 ] || fail "reads ended in the wrong order"
grep -q "^$NAME: expunged" "$TMP/sana.log" || fail "the driver did not unload"
for line in "OpenDevice: OK" "CONFIG: configured" "S2_ONLINE: OK" "S2_DEVICEQUERY: MTU=1500"; do
    grep -qF "$line" "$TMP/sana.log" || fail "SanaConform did not say \"$line\""
done
# SanaStress goes on after these, and counts the cycle.
! grep -E "^(offline|online|config|special statistics) error" "$TMP/sana.log" || fail "a command of SanaStress failed"
! sed -n '/^SanaConform:/,$p' "$TMP/sana.log" | grep -E "FAIL|MISMATCH|WARNING|completed with an error|io_Error=" || fail "SanaConform found a fault"
echo "ALL PASS: $NAME on QEMU's $CARD"
