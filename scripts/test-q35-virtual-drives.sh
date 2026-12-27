#!/usr/bin/env bash
# Amiga disks in the partitions of a PC's disk ("virtual drives", docs/virtual-drives.md). Each of the
# four disk drivers gets two disks, one with an MBR and one with a GPT, and each disk has a partition
# of the PC's and two virtual drives. AmigaOS has to mount the volumes of all of them and write to them,
# and no virtual drive may reach past its partition. The drivers are their authors', and
# differ in what they let through on the unit of the whole disk: VDTest (m68k/vdtest) tries, and the
# summary at the end says it, for the table in docs/virtual-drives.md. That is no pass or fail.
#
#   scripts/build-driver-rom.sh; scripts/test-q35-virtual-drives.sh
#
# ONLY="Nvme Usb": only those. ARCH=aarch64 for the ARM board, where sata.device finds no disk (docs/boot-modules.md
# section 5) and is left out. ACCEL=hvf. TIMEOUT= seconds. KEEP=DIR for the logs. SET= another DRIVERS.ROM.
# Needs licensed media, so it is run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
RDBTOOL="${RDBTOOL:-$(dirname "$(command -v "$XDFTOOL")")/rdbtool}"
CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" SET="${SET:-nondistribution/DRIVERS.ROM}"
for f in "$ROM" nondistribution/m68k-machine.hdf "$SET" "$RDBTOOL" "$CC"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
if [ -z "${ONLY:-}" ]; then
    ONLY="Sata Virtio Nvme Usb"
    [ "${ARCH:-}" != aarch64 ] || ONLY="Virtio Nvme Usb"
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-virtual-drives.XXXXXX")"
QPID=
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT
"$CC" -m68040 -mcrt=nix20 -Os -Wall -Wextra m68k/vdtest/vdtest.c -o "$TMP/VDTest"

# Disks are named after driver and table (NvmeGpt), volumes after the disk and the place on it (NvmeGpt1).
DISKS=()
for d in $ONLY; do DISKS+=("${d}Mbr" "${d}Gpt"); done
head -c 300000 /dev/urandom >"$TMP/data"
for d in "${DISKS[@]}"; do
    for n in 1 2; do
        "$RDBTOOL" "$TMP/$d$n.rdb" create chs=128,4,32 + init + add start=2 end=120 name="$d$n" dostype=DOS3 >/dev/null
        "$XDFTOOL" "$TMP/$d$n.rdb" open part="$d$n" + format "$d$n" ffs + write "$TMP/data" data >/dev/null
    done
done
cat >"$TMP/disks.py" <<'PY'
"""disks.py make|check DIR DISK...: the images of the test, and what is in them afterwards."""
import struct, sys, uuid, zlib
mode, tmp, names = sys.argv[1], sys.argv[2], sys.argv[3:]
MIB, DRIVE = 2048, 128 * 4 * 32               # blocks
PARTS = [(MIB, MIB), (2 * MIB, DRIVE), (2 * MIB + DRIVE, DRIVE)]
TOTAL = 4 * MIB + 2 * DRIVE
AMIGA = "3F82EEBC-87C9-4097-8165-89D6540557C0"  # docs/boot-modules.md section 3
LINUX = "0FC63DAF-8483-4772-8E79-3D69D8477DE4"

def table(name):
    """What the blocks of the partition table hold: {first block: bytes}."""
    def mbr(entries):
        return bytes(446) + b"".join(struct.pack("<B3sB3sII", 0, b"\0\2\0", kind, b"\xff" * 3, first, count)
                                     for kind, first, count in entries).ljust(64, b"\0") + b"\x55\xaa"
    if name.endswith("Mbr"):
        return {0: mbr([(0x83, *PARTS[0]), (0x76, *PARTS[1]), (0x76, *PARTS[2])])}
    ident = lambda n: uuid.uuid5(uuid.NAMESPACE_DNS, name + str(n)).bytes_le
    entries = b"".join(uuid.UUID(kind).bytes_le + ident(n) + struct.pack("<QQQ", first, first + count - 1, 0) + bytes(72)
                       for n, (kind, (first, count)) in enumerate(zip([LINUX, AMIGA, AMIGA], PARTS))).ljust(128 * 128, b"\0")
    def header(here, other, at):
        def h(crc):
            return struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, crc, 0, here, other, 34, TOTAL - 34,
                               ident(9), at, 128, 128, zlib.crc32(entries))
        return h(zlib.crc32(h(0))).ljust(512, b"\0")
    return {0: mbr([(0xEE, 1, TOTAL - 1)]) + header(1, TOTAL - 1, 2) + entries,
            TOTAL - 33: entries + header(TOTAL - 1, 1, TOTAL - 33)}

for name in names:
    with open(f"{tmp}/{name}.img", "w+b" if mode == "make" else "rb") as f:
        def at(block, count=1):
            f.seek(block * 512)
            return f.read(count * 512)
        if mode == "make":
            f.truncate(TOTAL * 512)
            for block, data in table(name).items():
                f.seek(block * 512)
                f.write(data)
            f.seek(MIB * 512)
            f.write(b"VDTEST-WHOLE".ljust(16, b"\0") + name.encode().ljust(16, b"\0") + struct.pack(">I", sum(PARTS[1]) - 5))
            for n in (1, 2):
                first, count = PARTS[n]
                f.seek(first * 512)
                f.write(open(f"{tmp}/{name}{n}.rdb", "rb").read())
                f.seek((first + count - 1) * 512)
                f.write(b"VDTEST-DRIVE".ljust(16, b"\0") + f"{name}{n}".encode())
            continue
        marked = lambda block: at(block).startswith(b"VDTEST-MARK")
        print(name, "other", int(marked(MIB + 1)))
        print(name, "drive", int(marked(sum(PARTS[1]) - 5)))
        print(name, "scsi", int(marked(sum(PARTS[1]) - 4)))
        print(name, "table", int(at(0) != table(name)[0][:512]))
        for n in (1, 2):
            first, count = PARTS[n]
            print(f"{name}{n}", "own", int(marked(first + count - 2)))
            open(f"{tmp}/{name}{n}.rdb", "wb").write(at(first, count))
PY
python3 -I "$TMP/disks.py" make "$TMP" "${DISKS[@]}"

{
    echo "FailAt 30"
    for d in "${DISKS[@]}"; do for n in 1 2; do printf 'Copy %s:data RAM:x\nCopy RAM:x %s:back\n' "$d$n" "$d$n"; done; done
    printf 'Info >SYS:info.log\nWait 5\n'
    for d in $ONLY; do
        case "$d" in
            Sata) echo "SYS:VDTest sata.device 15 >>SYS:vdtest.log" ;;
            Virtio) echo "SYS:VDTest virtioblk.device 15 >>SYS:vdtest.log" ;;
            Nvme) printf 'SYS:VDTest nvmevd.device 29 >>SYS:vdtest.log\nSYS:VDTest nvme.device 3 >>SYS:vdtest.log\n' ;;
            Usb) printf 'SYS:VDTest usbscsivd.device 29 >>SYS:vdtest.log\nSYS:VDTest usbscsi.device 3 >>SYS:vdtest.log\n' ;;
        esac
    done
    printf 'Wait 2\nEcho >SYS:done "DRIVE" "TEST" "OVER"\n'
} >"$TMP/startup"
HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence + write "$TMP/VDTest" VDTest >/dev/null

{ cat vm/M68K.CFG; printf 'pci = pcie\ndisk = guest\nusb = guest\n'; } >"$TMP/M68K.CFG"
mkdir "$TMP/files"
cp "$SET" "$TMP/files/DRIVERS.ROM"
args=(-drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot)
[[ "$ONLY" != *Usb* ]] || args+=(-device qemu-xhci,id=usb)
port=1
for d in "${DISKS[@]}"; do
    args+=(-drive "file=$TMP/$d.img,if=none,id=$d,format=raw")
    case "$d" in
        Sata*) args+=(-device "ide-hd,drive=$d,bus=sata1.$port"); port=$((port + 1)) ;;
        Virtio*) args+=(-device "virtio-blk-pci,drive=$d") ;;
        Nvme*) args+=(-device "nvme,drive=$d,serial=$d") ;;
        Usb*) args+=(-device "usb-storage,bus=usb.0,drive=$d") ;;
    esac
done
LOG="$TMP/serial.log"
ESP_FILE="$TMP/files" M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh "${args[@]}" >"$LOG" 2>&1 &
QPID=$!
for _ in $(seq "${TIMEOUT:-400}"); do
    ! grep -qa "DRIVE TEST OVER" "$HDF" || break
    kill -0 "$QPID" 2>/dev/null || break
    sleep 1
done
sleep 2
stop
wait "$QPID" 2>/dev/null || true

FAILED=0
bad() { echo "FAIL: $1" >&2; FAILED=1; }
for l in info vdtest; do "$XDFTOOL" -r "$HDF" read "$l.log" "$TMP/$l.log" >/dev/null 2>&1 || bad "no $l.log"; done
grep -qa "DRIVE TEST OVER" "$HDF" || bad "the test did not end"
[ "$FAILED" = 0 ] || { tr -d '\r' <"$LOG" | grep -a "boot.modules\|storage:" | tail -25 | cut -c1-150 >&2; exit 1; }
cat "$TMP/info.log" "$TMP/vdtest.log"
python3 -I "$TMP/disks.py" check "$TMP" "${DISKS[@]}" >"$TMP/images.log"

error() { awk -v n="$1" -v w="$2" '$1 == n && $4 == w {print $5}' "$TMP/vdtest.log"; }
written() { grep -qx "$1 $2 1" "$TMP/images.log"; }
summary=
for d in "${DISKS[@]}"; do
    for n in 1 2; do
        "$XDFTOOL" -r "$TMP/$d$n.rdb" open part="$d$n" + read back "$TMP/back" >/dev/null 2>&1 && cmp "$TMP/data" "$TMP/back" ||
            bad "$d$n: no good copy on the volume"
        rm -f "$TMP/back"
        [ "$(error "$d$n" own)" = 0 ] && written "$d$n" own || bad "$d$n: its own unit cannot write"
        [ "$(error "$d$n" beyond)" = 1 ] || bad "$d$n: its unit goes past the partition"
    done
    for what in other drive scsi table; do
        case "$(error "$d" "$what")" in
            "") bad "$d: the test did not get to \"$what\"" ;;
            0) written "$d" "$what" || bad "$d: \"$what\" was reported as written, and was not" ;;
            *) ! written "$d" "$what" || bad "$d: \"$what\" was refused, and yet written" ;;
        esac
    done
    [ "$(error "$d" other)" = 0 ] || bad "$d: the rest of the disk cannot be written to"
    summary+="$(printf '%-10s virtual drives %-13s partition table %s' "$d" \
        "$(written "$d" drive || written "$d" scsi && echo writable || echo protected)," "$(written "$d" table && echo writable || echo protected)")"$'\n'
done
printf 'Through the unit of the whole disk:\n%s' "$summary"
[ "$FAILED" = 0 ] || exit 1
echo "ALL PASS: virtual drives, ${ARCH:-x86_64}: ${DISKS[*]}"
