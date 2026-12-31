#!/usr/bin/env bash
# A blank disk, partitioned and formatted by the Amiga (docs/boot-modules.md section 4).
# Kickstart boots from one SATA disk with sata.device from the board ROM. A second disk on
# the same controller holds zeros. AmiPart, unmodified, finds it as unit 1 and gives it
# an RDB with three partitions; after a reset they have to be there without a mount:
#   BLA  FFS, formatted by AmiPart
#   BLB  FFS, formatted by Kickstart's Format after the reset
#   BLC  PFS3, whose file system sata.device has to load from the disk's RDB
# Each gets files, and after another reset they have to read back right.
#
# NAME=virtioblk.device: both disks are virtio-blk ones, each a PCI function of its own.
#
# Needs what test-q35-boot-module.sh needs, and AmiPart and pfs3aio in nondistribution/amipart/
# (scripts/fetch-amipart.sh has the first; passed with its 1.0 and 1.1 Beta1). Run by hand. ARCH=aarch64 needs
# DRIVER=, a sata.device with https://github.com/AmigaPorts/sata.device/pull/2.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
NAME="${NAME:-sata.device}"
DRIVER="${DRIVER:-nondistribution/emu68/$NAME}"
AMIPART=nondistribution/amipart/AmiPart
PFS3="${PFS3:-nondistribution/amipart/pfs3aio}"
IMAGE=nondistribution/m68k-machine.hdf
for f in "$ROM" "$DRIVER" "$AMIPART" "$PFS3" "$IMAGE"; do
    [ -f "$f" ] || { echo "error: $f not found" >&2; exit 1; }
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-blank-disk.XXXXXX")"
PID=
trap '[ -z "$PID" ] || kill "$PID" 2>/dev/null || true; rm -rf "$TMP"' EXIT
BLANK="${BLANK_IMG:-$TMP/blank.img}"
rm -f "$BLANK"
python3 -I -c 'import sys; open(sys.argv[1], "wb").truncate(96 << 20)' "$BLANK"

cat >"$TMP/script" <<'LINES'
OPEN DRIVERNAME 1
INIT NEW
ADDFS TYPE=PFS3 FILE=S:pfs3aio VERSION=0x00130002
ADDPART NAME=BLA LOW=START HIGH=+30M TYPE=DOS3 VOLNAME=ByAmiPart
ADDPART NAME=BLB LOW=START HIGH=+30M TYPE=DOS3
ADDPART NAME=BLC LOW=START HIGH=END TYPE=PFS3 VOLNAME=ByPfs
WRITE
CLOSE
LINES
UNIT=1
# ARM's EFI partition is on a virtio disk of its own, which is unit 0 then.
[ "$NAME" != virtioblk.device ] || [ "${ARCH:-}" != aarch64 ] || UNIT=2
sed -i.bak "s/DRIVERNAME 1/$NAME $UNIT/" "$TMP/script"
cp "$IMAGE" "$TMP/boot.hdf"
"$XDFTOOL" -r "$TMP/boot.hdf" read S/Startup-Sequence "$TMP/old" >/dev/null
cat - "$TMP/old" >"$TMP/new" <<'LINES'
FailAt 30
Stack 60000
C:Assign T: RAM:
If EXISTS SYS:two
  Echo >>SYS:blank.log "== third boot"
  C:List >>SYS:blank.log BLA:C BLB:C BLC:C P=Copy
  C:Copy BLC:C/Copy SYS:from-pfs
  C:Info >>SYS:blank.log
  Echo >SYS:done "done"
  C:Wait 600
EndIf
If EXISTS SYS:one
  Echo >>SYS:blank.log "== second boot"
  Echo >RAM:return ""
  SYS:System/Format <RAM:return >>SYS:blank.log DRIVE BLB: NAME ByFormat FFS INTL QUICK NOICONS
  C:Copy C: BLA:C ALL QUIET
  C:Copy C: BLB:C ALL QUIET
  C:Copy C: BLC:C ALL QUIET
  Echo >SYS:two "two"
  C:Wait 4
  C:Reboot
EndIf
Echo >SYS:blank.log "== first boot"
C:AmiPart >>SYS:blank.log LISTDEV UNITS
C:AmiPart >>SYS:blank.log SCRIPT S:blank.script FORCE
Echo >>SYS:blank.log "AmiPart returned $RC"
Echo >SYS:one "one"
C:Wait 4
C:Reboot
LINES
"$XDFTOOL" "$TMP/boot.hdf" delete S/Startup-Sequence + write "$TMP/new" S/Startup-Sequence \
    + write "$TMP/script" S/blank.script + write "$AMIPART" C/AmiPart + write "$PFS3" S/pfs3aio >/dev/null
cp "$DRIVER" "$TMP/$NAME"
{ cat vm/M68K.CFG; printf 'disk = guest\nmodule = \\%s\n' "$NAME"; } >"$TMP/M68K.CFG"

LOG="${SERIAL_LOG:-$TMP/serial.log}"
if [ "$NAME" = virtioblk.device ]; then
    # Slots of their own, in the order of the units.
    ATTACH=(-drive "if=none,id=boot,format=raw,file=$TMP/boot.hdf" -device virtio-blk-pci,drive=boot,addr=10
        -device virtio-blk-pci,drive=blank,addr=11)
else
    export SATA_IMG="$TMP/boot.hdf"
    ATTACH=(-device ide-hd,drive=blank,bus=sata1.1)
fi
BUILD_PROFILE=release ESP_FILE="$TMP/$NAME" M68K_CFG="$TMP/M68K.CFG" \
    KICKSTART_ROM="$ROM" ./scripts/run-qemu-q35.sh \
    -drive "if=none,id=blank,format=raw,file=$BLANK" "${ATTACH[@]}" \
    ${QEMU_EXTRA:-} >"$LOG" 2>&1 &
PID=$!
get() { "$XDFTOOL" -r "$TMP/boot.hdf" read "$1" "$TMP/$1" >/dev/null 2>&1; }
fail() {
    get blank.log && cat "$TMP/blank.log"
    grep -a "\[sata\|\[virtioblk" "$LOG" | sed 's/GUEST | //' | awk '!s[$0]++' | tail -20 || true
    echo "FAIL: $1" >&2
    exit 1
}
for _ in $(seq "${TIMEOUT:-240}"); do
    sleep 1
    kill -0 "$PID" 2>/dev/null || fail "QEMU ended early"
    get done && break
done
sleep 3 # the file systems write back
kill "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
PID=
get done || fail "the third boot did not get to its end"
get blank.log
cat "$TMP/blank.log"
# What the Amiga wrote, read by something else.
"$XDFTOOL" -r "$TMP/boot.hdf" read C/Copy "$TMP/copy" >/dev/null
get from-pfs || fail "nothing came back from the PFS3 volume"
cmp "$TMP/copy" "$TMP/from-pfs" || fail "the file on the PFS3 volume is not the one that went there"
for part in BLA BLB; do
    "$XDFTOOL" -r "$BLANK" open part="$part" + read C/Copy "$TMP/$part" >/dev/null || fail "cannot read $part"
    cmp "$TMP/copy" "$TMP/$part" || fail "the file on $part is not the one that went there"
done
echo "ALL PASS: a blank disk, partitioned and formatted by the Amiga, mounts by itself"
