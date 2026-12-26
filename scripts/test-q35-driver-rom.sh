#!/usr/bin/env bash
# The set of drivers DRIVERS.ROM (docs/boot-modules.md section 3), all at once: the Amiga boots from
# a virtio disk and has one more on SATA, NVMe and USB, with a virtio, a Realtek and an Intel
# network card. No driver is on its disk, and the host serves none. Each disk gives a file that
# goes to RAM: and back, and SanaStress pings through each card. All of it twice, with a restart.
#
#   scripts/build-driver-rom.sh; scripts/test-q35-driver-rom.sh
#
# CASE=plain: none of that hardware is the guest's, and the host serves the disk: the set must do no harm.
# CASE=off: the same with drivers = no, so nothing is started.
# CASE=damaged: the set ends too early, and disk = guest: the host must serve the disk after all.
# CASE=empty: the same with an empty file.
#
# ARCH=aarch64 for the ARM board, where sata.device finds no disk (docs/boot-modules.md section 5), so
# that one is left out. ACCEL=hvf. TIMEOUT= seconds. KEEP=DIR for the logs. PINGS=100.
# Needs licensed media and tools CI does not have, so it is run by hand; also
# nondistribution/emu68/SanaStress-realteknet (scripts/build-amigaports-drivers.sh).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
RDBTOOL="${RDBTOOL:-$(dirname "$(command -v "$XDFTOOL")")/rdbtool}"

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" SET="${SET:-nondistribution/DRIVERS.ROM}"
STRESS=nondistribution/emu68/SanaStress-realteknet CASE="${CASE:-all}" PINGS="${PINGS:-100}"
for f in "$ROM" nondistribution/m68k-machine.hdf "$SET" "$STRESS" "$RDBTOOL"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
case "$CASE" in all | plain | off | damaged | empty) ;; *) echo "error: no CASE=$CASE" >&2; exit 1 ;; esac

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-driver-rom.XXXXXX")"
QPID=
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT

DISKS=() CARDS=()
if [ "$CASE" = all ]; then
    DISKS=(Sata Nvme Usb) CARDS=(virtionet realteknet intelgigabit)
    [ "${ARCH:-}" != aarch64 ] || DISKS=(Nvme Usb)
fi
{
    echo "FailAt 30"
    for d in ${DISKS[@]+"${DISKS[@]}"}; do
        printf 'Copy %s:data RAM:%s\nCopy RAM:%s %s:back\n' "$d" "$d" "$d" "$d"
    done
    for c in ${CARDS[@]+"${CARDS[@]}"}; do echo "SYS:SanaStress $c.device $PINGS >>SYS:$c.log"; done
    echo "Info >SYS:info.log"
    printf 'If NOT EXISTS SYS:again\nEcho >SYS:again "yes"\nWait 2\nReboot\nEndIf\n'
    echo 'Echo >SYS:done "SET" "TEST" "OVER"'
} >"$TMP/startup"
HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence + write "$STRESS" SanaStress >/dev/null
head -c 1500000 /dev/urandom >"$TMP/data"
for d in ${DISKS[@]+"${DISKS[@]}"}; do
    "$RDBTOOL" "$TMP/$d.hdf" create chs=128,4,32 + init + add start=2 end=127 name="${d}0" dostype=DOS3 >/dev/null
    "$XDFTOOL" "$TMP/$d.hdf" open part="${d}0" + format "$d" ffs + write "$TMP/data" data >/dev/null
done

args=(-drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot)
{ cat vm/M68K.CFG; echo "pci = pcie"; } >"$TMP/M68K.CFG"
mkdir "$TMP/files"
cp "$SET" "$TMP/files/DRIVERS.ROM"
case "$CASE" in
    all)
        printf 'disk = guest\nusb = guest\n' >>"$TMP/M68K.CFG"
        [ ! -f "$TMP/Sata.hdf" ] || export SATA_IMG="$TMP/Sata.hdf"
        args+=(-drive "file=$TMP/Nvme.hdf,if=none,id=nv,format=raw" -device nvme,drive=nv,serial=1
            -device qemu-xhci,id=usb -drive "file=$TMP/Usb.hdf,if=none,id=us,format=raw" -device usb-storage,bus=usb.0,drive=us
            -netdev user,id=n1 -device virtio-net-pci,netdev=n1,romfile=
            -netdev user,id=n2 -device rtl8139,netdev=n2,romfile=
            -netdev user,id=n3 -device e1000e,netdev=n3,romfile=) ;;
    off) echo "drivers = no" >>"$TMP/M68K.CFG" ;;
    damaged | empty)
        echo "disk = guest" >>"$TMP/M68K.CFG"
        : >"$TMP/files/DRIVERS.ROM"
        [ "$CASE" = empty ] || head -c 300000 "$SET" >"$TMP/files/DRIVERS.ROM" ;;
esac
LOG="$TMP/serial.log"
ESP_FILE="$TMP/files" M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh "${args[@]}" >"$LOG" 2>&1 &
QPID=$!
for _ in $(seq "${TIMEOUT:-400}"); do
    ! grep -qa "SET TEST OVER" "$HDF" || break
    kill -0 "$QPID" 2>/dev/null || break
    sleep 1
done
sleep 2
stop
wait "$QPID" 2>/dev/null || true

guest() { tr -d '\r' <"$LOG" | LC_ALL=C uniq | sed -n 's/^GUEST | boot.modules: //p'; }
fail() { echo "FAIL: $1" >&2; grep -a "storage:\|M68K.CFG\|hostblk" "$LOG" | cut -c1-150 >&2; guest | tail -20 >&2; exit 1; }
"$XDFTOOL" -r "$HDF" read info.log "$TMP/info.log" >/dev/null 2>&1 || fail "nothing booted"
cat "$TMP/info.log"
grep -qa "SET TEST OVER" "$HDF" || fail "the test did not end"
if [ "$CASE" != all ] && [ "$CASE" != plain ]; then
    [ -z "$(guest)" ] || fail "a driver was started"
else
    # usbromstart and ODFileSystem have nothing to return, and the log says so. ps2.resource has no controller here.
    guest | grep "NOT started" && fail "a driver did not start"
    python3 tools/driver-rom.py list "$SET" | awk '$2 != "in" {print $2}' >"$TMP/names"
    while read -r name; do
        # Whether that one works is seen from a CD: kickstart_3_2_2_a1200_boots_from_an_iso.
        [ "$name" = ODFileSystem ] || [ "$name" = usbromstart ] || [ "$name" = ps2.resource ] || [ "$(guest | grep -cxF "$name: started")" = 2 ] || fail "$name did not start twice"
    done <"$TMP/names"
fi
if [ "$CASE" = all ]; then
    grep -qa "hostblk: no drive attached" "$LOG" || fail "the host served a disk"
else
    grep -qa "hostblk: unit 0 attached" "$LOG" || fail "the host did not serve the disk"
fi
[[ "$CASE" != damaged && "$CASE" != empty ]] || grep -qa "NOT loaded: it is a damaged set" "$LOG" || fail "the board did not say that the set is damaged"
for d in ${DISKS[@]+"${DISKS[@]}"}; do
    "$XDFTOOL" -r "$TMP/$d.hdf" open part="${d}0" + read back "$TMP/back" >/dev/null || fail "$d: no copy"
    cmp "$TMP/data" "$TMP/back" || fail "$d: the copy is not the original"
    rm "$TMP/back"
done
for c in ${CARDS[@]+"${CARDS[@]}"}; do
    "$XDFTOOL" -r "$HDF" read "$c.log" "$TMP/$c.log" >/dev/null 2>&1 || fail "$c: no log"
    [ "$(grep -c "^pings ok $PINGS of $PINGS, failed 0" "$TMP/$c.log")" = 2 ] || { cat "$TMP/$c.log" >&2; fail "$c: not every ping was answered, twice"; }
done
echo "ALL PASS: DRIVERS.ROM, case $CASE${DISKS[*]:+, disks: virtio ${DISKS[*]}}${CARDS[*]:+, network: ${CARDS[*]}}"
