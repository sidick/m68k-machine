#!/usr/bin/env bash
# fat95 from DRIVERS.ROM (docs/boot-modules.md section 3): PC disks appear by themselves on an AmigaOS
# that has no fat95 in L:. Two USB sticks, FAT32 in a partition and FAT16 on the whole stick, an NVMe
# disk with a GPT, and a third stick that is plugged in once AmigaOS runs. From each a file goes to RAM: and
# back, into a new drawer, under a long name; then this computer reads it, and checks the file systems.
# The EFI system partition on the NVMe disk has to stay out of sight.
#
#   scripts/build-driver-rom.sh; scripts/test-q35-fat.sh
#
# ARCH=aarch64 for the ARM board. ACCEL=hvf. TIMEOUT= seconds. KEEP=DIR for the logs. SET= another DRIVERS.ROM.
# Needs mtools and licensed media, so it is run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" SET="${SET:-nondistribution/DRIVERS.ROM}"
for f in "$ROM" nondistribution/m68k-machine.hdf "$SET"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
command -v mformat >/dev/null || { echo "error: mtools not found" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-fat.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= # a socket's name has to be short
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

# One file for each volume: its name, the image that it is in, and at which byte.
VOLUMES="PARTED:parted.img:1048576 WHOLE:whole.img:0 PCDATA:nvme.img:68157440 LATER:later.img:0"
head -c 1500000 /dev/urandom >"$TMP/data"
python3 -I - "$TMP" <<'END'
import struct, sys, uuid, zlib
tmp, mib = sys.argv[1], 2048
def image(name, blocks):
    f = open(f"{tmp}/{name}", "wb"); f.truncate(blocks * 512); return f
def mbr(kind, first, count):
    return bytes(446) + struct.pack("<B3sB3sII", 0, b"\0\2\0", kind, b"\xff" * 3, first, count) + bytes(48) + b"\x55\xaa"
image("whole.img", 32 * mib).close()
image("later.img", 100 * mib).close()
with image("parted.img", 101 * mib) as f:
    f.write(mbr(0x0C, mib, 100 * mib))
total = 166 * mib
with image("nvme.img", total) as f:
    def entry(kind, first, count, name):
        return uuid.UUID(kind).bytes_le + uuid.uuid4().bytes_le + struct.pack("<QQQ", first, first + count - 1, 0) \
            + name.encode("utf-16le").ljust(72, b"\0")
    table = (entry("C12A7328-F81F-11D2-BA4B-00A0C93EC93B", mib, 64 * mib, "EFI")
             + entry("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", 65 * mib, 100 * mib, "data")).ljust(128 * 128, b"\0")
    disk = uuid.uuid4().bytes_le
    def header(here, other, entries):
        def h(crc): return struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, crc, 0, here, other, 34, total - 34,
                                       disk, entries, 128, 128, zlib.crc32(table))
        return h(zlib.crc32(h(0))).ljust(512, b"\0")
    f.write(mbr(0xEE, 1, total - 1) + header(1, total - 1, 2) + table)
    f.seek((total - 33) * 512)
    f.write(table + header(total - 1, 1, total - 33))
END
mformat -i "$TMP/parted.img@@1M" -T 204800 -h 64 -s 32 -F -v PARTED ::
mformat -i "$TMP/whole.img" -T 65536 -h 64 -s 32 -v WHOLE ::
mformat -i "$TMP/later.img" -T 204800 -h 64 -s 32 -F -v LATER ::
mformat -i "$TMP/nvme.img@@1M" -T 131072 -h 64 -s 32 -F -v EFISYS ::
mformat -i "$TMP/nvme.img@@65M" -T 204800 -h 64 -s 32 -F -v PCDATA ::
for v in $VOLUMES; do
    IFS=: read -r _ file at <<<"$v"
    mcopy -i "$TMP/$file@@$at" "$TMP/data" ::/data
done

copies() { printf 'Copy %s:data RAM:%s\nMakeDir %s:made/\nCopy RAM:%s "%s:made/Copied by the Amiga.data"\n' "$1" "$1" "$1" "$1" "$1"; }
{
    echo "FailAt 30"
    for v in PARTED WHOLE PCDATA; do copies "$v"; done
    printf 'Echo >SYS:ready "PLUG" "IT" "IN"\nLab again\nWait 1\nAssign >NIL: LATER: EXISTS\nIf WARN\nSkip again BACK\nEndIf\n'
    copies LATER
    printf 'Info >SYS:info.log\nAssign >SYS:volumes.log VOLS\nWait 8\nEcho >SYS:done "FAT" "TEST" "OVER"\n'
} >"$TMP/startup"
HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
[ -z "$("$XDFTOOL" "$HDF" list L | grep -i "fat95")" ] || { echo "error: the test disk has fat95 in L: already" >&2; exit 1; }
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null

{ cat vm/M68K.CFG; printf 'pci = pcie\ndisk = guest\nusb = guest\n'; } >"$TMP/M68K.CFG"
mkdir "$TMP/files"
cp "$SET" "$TMP/files/DRIVERS.ROM"
LOG="$TMP/serial.log"
ESP_FILE="$TMP/files" M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
    -drive "file=$TMP/nvme.img,if=none,id=nv,format=raw" -device nvme,drive=nv,serial=1 -device qemu-xhci,id=usb \
    -drive "file=$TMP/parted.img,if=none,id=s1,format=raw" -device usb-storage,bus=usb.0,drive=s1 \
    -drive "file=$TMP/whole.img,if=none,id=s2,format=raw" -device usb-storage,bus=usb.0,drive=s2 \
    -drive "file=$TMP/later.img,if=none,id=s3,format=raw" \
    -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
QPID=$!
fail() { echo "FAIL: $1" >&2; tr -d '\r' <"$LOG" | grep -a "boot.modules\|storage:" | tail -25 | cut -c1-150 >&2; exit 1; }
await() { # text what
    for _ in $(seq "${TIMEOUT:-300}"); do
        ! grep -qa "$1" "$HDF" || return 0
        kill -0 "$QPID" 2>/dev/null || break
        sleep 1
    done
    fail "$2"
}
await "PLUG IT IN" "AmigaOS did not get through the first three volumes"
python3 tools/qmp.py "$SOCKET" 'json:{"execute":"device_add","arguments":{"driver":"usb-storage","bus":"usb.0","drive":"s3","id":"stick3"}}' >/dev/null
await "FAT TEST OVER" "the stick that was plugged in later did not appear"
sleep 2
stop
wait "$QPID" 2>/dev/null || true

for l in info volumes; do "$XDFTOOL" -r "$HDF" read "$l.log" "$TMP/$l.log" >/dev/null; done
cat "$TMP/info.log" "$TMP/volumes.log"
grep -qa "boot.modules: fat95: started" "$LOG" || fail "fat95 was not started"
for v in $VOLUMES; do
    IFS=: read -r name file at <<<"$v"
    rm -f "$TMP/back"
    mcopy -i "$TMP/$file@@$at" "::/made/Copied by the Amiga.data" "$TMP/back" || fail "$name: no copy"
    cmp "$TMP/data" "$TMP/back" || fail "$name: the copy is not the original"
    if [ -x /sbin/fsck_msdos ]; then
        tail -c "+$((at + 1))" "$TMP/$file" >"$TMP/part"
        /sbin/fsck_msdos -n "$TMP/part" >"$TMP/fsck-$name.log" 2>&1 || { cat "$TMP/fsck-$name.log" >&2; fail "$name: damaged file system"; }
    fi
done
! grep -qi EFISYS "$TMP/volumes.log" || fail "AmigaOS shows the EFI system partition"
echo "PASS: fat95 from DRIVERS.ROM, ${ARCH:-x86_64}: a partition, a whole stick, a GPT disk, and a stick plugged in later"
