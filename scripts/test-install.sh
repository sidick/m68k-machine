#!/usr/bin/env bash
# The installer's work on a blank disk, from end to end (docs/install-to-disk.md): AmigaOS starts from a USB stick and
# prepares the disk. After a restart its virtual drive is there and empty; the test partitions it, copies Workbench there,
# and then the computer starts from that disk with the stick taken out.
#
#   scripts/build-driver-rom.sh; scripts/fetch-amipart.sh; scripts/test-install.sh
#
# SYSTEM=aros: the same with the image for everybody and the AROS on it, which is copied instead of Workbench. The questions as text are
# answered from a file. Needs no licensed media, but PARTS= (default target/nightly-parts), as scripts/build-usb-image.sh does.
#
# DISK=nvme (default), sata, virtio or usb: what the blank disk is on. SIZE= the Amiga's drive in MB (default REST).
# FIRMWARE=uefi (default) or bios: what starts the disk at the end.
# ARCH=aarch64: an ARM computer, which has UEFI only, and where sata.device finds no disk (docs/boot-modules.md section 5).
# CASE=refuse: disks with an MBR, a GPT (also in sectors of 4096 bytes), an RDB and a FAT file system, none of which may
# change by a byte.
# The Installer's windows (m68k/installer/Install-to-disk) are not in it: they need a mouse. TIMEOUT= seconds for each part.
# KEEP=DIR for the logs. With AmigaOS it needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
DISK="${DISK:-nvme}" SIZE="${SIZE:-REST}" CASE="${CASE:-install}" FIRMWARE="${FIRMWARE:-uefi}" ARCH="${ARCH:-x86_64}" SYSTEM="${SYSTEM:-amigaos}" MB=6144
case "$ARCH $FIRMWARE $DISK" in
    "aarch64 bios "* | "aarch64 "*" sata") echo "error: ARM has no FIRMWARE=bios and no DISK=sata" >&2; exit 1 ;;
    "x86_64 "* | "aarch64 "*) ;;
    *) echo "error: ARCH=$ARCH?" >&2; exit 1 ;;
esac
case "$SYSTEM $SIZE" in # the partition's size in MB, and where on the drive a file can be
    amigaos*) HD0=48 LOOK=64 ;;
    "aros REST") HD0=300 LOOK=512 GB="" ;;
    aros*) HD0=300 LOOK=512 GB=$((SIZE / 1024)); [ $((GB * 1024)) = "$SIZE" ] || { echo "error: its questions want whole GB" >&2; exit 1; } ;;
    *) echo "error: SYSTEM=$SYSTEM?" >&2; exit 1 ;;
esac
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-install.XXXXXX")" QPID=
SOCKET="/tmp/${TMP##*/}.qmp" # a socket's name has to be short
stop() {
    [ -n "$QPID" ] || return 0
    kill "$QPID" 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true
    QPID=
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.txt "$TMP"/*.ppm "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP" "$SOCKET"' EXIT
STICK="$TMP/stick.img" TARGET="$TMP/target.img" STICK_AT=$((256 << 20))
case "$DISK" in # what the Amiga calls it, and the drive in its partition. The stick is on USB, so it is unit 0 there.
    nvme) DEV="nvme.device 0" VDEV="nvmevd.device 0" ;;
    sata) DEV="sata.device 0" VDEV="sata.device 1" ;;
    virtio) DEV="virtioblk.device 0" VDEV="virtioblk.device 1" ;;
    usb) DEV="usbscsi.device 1" VDEV="usbscsivd.device 10" ;;
    *) echo "error: DISK=$DISK?" >&2; exit 1 ;;
esac

if [ "$CASE" = refuse ]; then DEV="nvme.device 0"; fi
cat >"$TMP/script.txt" <<END
OPEN $VDEV
INIT NEW
ADDPART NAME=HD0 LOW=START HIGH=+${HD0}M TYPE=DOS3 BOOTPRI=0 BOOTABLE VOLNAME=Workbench
WRITE
CLOSE
END
printf '1\n%s\nYES\nN\n' "${GB:-}" >"$TMP/answers.txt"
PREPARE="DiskWork >SYS:prepare.txt PREPARE $DEV $SIZE"
if [ "$SYSTEM" = aros ]; then PARTS="${PARTS:-target/nightly-parts}" SOURCE="$PARTS/aros-disk.hdf"; else SOURCE=nondistribution/m68k-machine.hdf; fi
[ "$SYSTEM $CASE" != "aros install" ] || PREPARE="DiskWork >SYS:prepare.txt <S:answers ASK"
# After the system's own user startup, if it has one. On the new disk it finds the copy's mark.
{
    "$XDFTOOL" -r "$SOURCE" type S/User-Startup 2>/dev/null || true
    cat <<END
FailAt 30
If EXISTS SYS:installed
  Echo >SYS:third "STARTED" "WITHOUT" "THE" "STICK"
  Wait 9999
EndIf
If EXISTS SYS:prepared
  M68K:INSTALL/AmiPart >SYS:info.txt DEV=${VDEV/ /:} INFO
  M68K:INSTALL/DiskWork >SYS:scan3.txt SCAN
  Copy ENV:M68KI_Count SYS:count-after.txt
  M68K:INSTALL/AmiPart >SYS:part.txt SCRIPT S:test-script FORCE
  Wait 5
  Copy SYS: Workbench: ALL CLONE QUIET
  Echo >Workbench:installed "\$RC"
  Info >SYS:volumes.txt
  Wait 15
  Echo >SYS:second "SECOND" "PART" "OVER"
  Wait 9999
EndIf
M68K:INSTALL/DiskWork >SYS:scan1.txt SCAN
Copy ENV:M68KI_#? SYS:scan
M68K:INSTALL/$PREPARE
Copy ENV:M68KI_Result SYS:result.txt
Copy ENV:M68KI_Drive SYS:drive.txt
Copy T:Install-to-disk.log SYS:install.log
Wait 3
END
    if [ "$CASE" = refuse ]; then
        for unit in 1 2 3 4; do
            echo "M68K:INSTALL/DiskWork PREPARE nvme.device $unit REST"
            echo "Copy ENV:M68KI_Result SYS:result$unit.txt"
        done
        printf 'Wait 5\nEcho >SYS:second "SECOND" "PART" "OVER"\nWait 9999\n'
    else
        # AROS's file system takes more than 5 seconds to write back, and a start from a disk that is not all written can crash.
        printf 'Echo >SYS:prepared "x"\nWait 15\nC:Reboot\n'
    fi
} >"$TMP/startup.txt"
sed -i.bak '/^AMIGA/d' "$TMP/startup.txt"
cp "$SOURCE" "$TMP/live.hdf"
"$XDFTOOL" "$TMP/live.hdf" delete S/User-Startup >/dev/null 2>&1 || true
"$XDFTOOL" "$TMP/live.hdf" write "$TMP/startup.txt" S/User-Startup + write "$TMP/answers.txt" S/answers \
    + write "$TMP/script.txt" S/test-script + makedir scan >/dev/null
if [ "$SYSTEM" = aros ]; then
    mkdir "$TMP/parts"
    cp "$PARTS"/{DRIVERS.ROM,DRIVERS-LICENSES.TXT,AmiPart,AmiPart.info,AMIPART-LICENSES.TXT} "$TMP/parts/"
    mv "$TMP/live.hdf" "$TMP/parts/aros-disk.hdf"
    PARTS="$TMP/parts" OUT="$STICK" scripts/build-usb-image.sh >/dev/null
else
    [ -f nondistribution/amipart/AmiPart ] || { echo "error: no AmiPart (scripts/fetch-amipart.sh)" >&2; exit 1; }
    KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" HDF="$TMP/live.hdf" \
        DRIVERS=nondistribution/DRIVERS.ROM OUT="$STICK" scripts/build-usb-image.sh >/dev/null
fi

blank() { rm -f "$1"; python3 -I -c 'import os, sys; open(sys.argv[1], "wb").truncate(int(sys.argv[2]) << 20)' "$1" "$2"; }
# Waits until the text is on that image from the place on, in the first LOOK MB. So the test's partition is a small one.
wait_for_text() { # image place text
    local end=$((SECONDS + ${TIMEOUT:-300}))
    while [ $SECONDS -lt $end ]; do
        python3 -I -c 'import sys
f = open(sys.argv[1], "rb"); f.seek(int(sys.argv[2])); sys.exit(sys.argv[3].encode() not in f.read(int(sys.argv[4]) << 20))' "$@" $LOOK && return 0
        kill -0 "$QPID" 2>/dev/null || return 1
        sleep 2
    done
    return 1
}
live() { "$XDFTOOL" -r "$TMP/live-now.hdf" "$@"; }
look() { dd if="$STICK" of="$TMP/live-now.hdf" bs=1048576 skip=256 2>/dev/null; }
fail() {
    [ -z "$QPID" ] || python3 tools/qmp.py "$SOCKET" 'json:{"execute":"screendump","arguments":{"filename":"'"$TMP/screen.ppm"'"}}' >/dev/null || true
    look
    for part in scan1 prepare scan3 result part; do echo "$part: $(live type "$part.txt" 2>/dev/null || true)"; done
    live list scan || true
    live type install.log >"$TMP/install-log.txt" 2>/dev/null && grep -v " blocks)" "$TMP/install-log.txt" | tail -40 || true
    echo "FAIL: $1" >&2
    exit 1
}
OVMF="${OVMF_CODE:-/opt/homebrew/share/qemu/edk2-$ARCH-code.fd}"
start() { # firmware log, then the disks
    local firmware="$1" log="$2" how=()
    shift 2
    if [ "$ARCH" = aarch64 ]; then
        how=(-M virt -cpu cortex-a76 -bios "$OVMF" -device ramfb)
        [ "$(uname -sm)" != "Darwin arm64" ] || how=(-M virt -accel hvf -cpu host -bios "$OVMF" -device ramfb)
    else
        how=(-M q35 -vga std)
        [ "$firmware" = bios ] || how+=(-drive "if=pflash,format=raw,readonly=on,file=$OVMF")
    fi
    "qemu-system-$ARCH" -m 1024 -display none -net none -serial "file:$log" "${how[@]}" \
        -qmp "unix:$SOCKET,server=on,wait=off" -device qemu-xhci,id=usb -device usb-kbd,bus=usb.0 "$@" &
    QPID=$!
}
stick=(-drive "file=$STICK,if=none,id=stick,format=raw" -device usb-storage,bus=usb.0,port=2,drive=stick,removable=on,bootindex=0)
disk=(-drive "file=$TARGET,if=none,id=target,format=raw")
case "$DISK" in
    nvme) disk+=(-device nvme,drive=target,serial=1,bootindex=1) ;;
    sata) disk+=(-device ide-hd,bus=ide.1,drive=target,bootindex=1) ;;
    virtio) disk+=(-device virtio-blk-pci,drive=target,bootindex=1) ;;
    usb) disk+=(-device usb-storage,bus=usb.0,port=3,drive=target,bootindex=1) ;;
esac

if [ "$CASE" = refuse ]; then
    disk=(-device nvme,id=nv,serial=1)
    python3 -I - "$TMP" <<'END'
import struct, sys
MB = 1 << 20
def make(n, parts):
    with open(f"{sys.argv[1]}/used{n}.img", "wb") as f:
        f.truncate(2048 * MB)
        for at, data in parts:
            f.seek(at)
            f.write(data)
def entry(kind, first, count): return struct.pack("<B3sB3sII", 0, b"\0\2\0", kind, b"\xff\xff\xff", first, count)
make(0, [(446, entry(0x83, 2048, 1 << 20)), (510, b"\x55\xaa")])
make(4, [(446, entry(0xEE, 1, (2048 * MB >> 12) - 1)), (510, b"\x55\xaa"), (4096, b"EFI PART")])
make(1, [(446, entry(0xEE, 1, (2048 * MB >> 9) - 1)), (510, b"\x55\xaa"), (512, b"EFI PART")])
END
    for n in 2 3; do blank "$TMP/used$n.img" 2048; done
    "$(dirname "$(command -v "$XDFTOOL")")/rdbtool" "$TMP/used2.img" init + add size=100MiB name=OLD >/dev/null
    mformat -i "$TMP/used3.img" -F -T $((2048 * 2048)) -h 255 -s 63 ::
    for n in 0 1 2 3 4; do
        cp "$TMP/used$n.img" "$TMP/before$n.img"
        disk+=(-drive "file=$TMP/used$n.img,if=none,id=used$n,format=raw")
        [ $n = 0 ] || disk+=(-device "nvme,drive=used$n,serial=$n")
    done
    disk[${#disk[@]}-1]+=",logical_block_size=4096,physical_block_size=4096"
    disk[1]="nvme,drive=used0,serial=0"
    # From a BIOS: QEMU's UEFI writes its settings, a file NvVars, to every FAT disk that it finds.
    firmware=bios
    [ "$ARCH" = x86_64 ] || firmware=uefi
    start $firmware "$TMP/first.log" "${stick[@]}" "${disk[@]}"
    wait_for_text "$STICK" "$STICK_AT" "SECOND PART OVER" || fail "the Amiga did not get to the end"
    sleep 3
    stop
    look
    [ "$(live type scan/M68KI_Count)" = 0 ] || fail "$(live type scan/M68KI_Count) of them count as empty"
    for n in "" 1 2 3 4; do
        answer="$(live type "result$n.txt")"
        echo "disk ${n:-0}: $answer"
        [[ "$answer" == *"is not an empty disk. Nothing was changed." ]] || fail "disk ${n:-0} was not refused for what is on it"
    done
    live type install.log >"$TMP/install-log.txt"
    grep -q "nvme.device unit 4: .*sectors of 4096 bytes" "$TMP/install-log.txt" || fail "disk 4 was refused for something else"
    for n in 0 1 2 3 4; do cmp -l "$TMP/before$n.img" "$TMP/used$n.img" >"$TMP/changed$n.txt" || fail "disk $n has changed"; done
    echo "ALL PASS: disks with an MBR, a GPT, an RDB, FAT and 4096-byte sectors are refused, and have not changed ($ARCH)"
    exit 0
fi

blank "$TARGET" $MB
# What an erased disk can still have: the RDB of the Amiga drive that was in the same place.
blank "$TMP/old.img" 64
"$(dirname "$(command -v "$XDFTOOL")")/rdbtool" "$TMP/old.img" init + add size=16MiB name=OLD >/dev/null
dd if="$TMP/old.img" of="$TARGET" bs=1048576 seek=256 conv=notrunc 2>/dev/null
# And where it starts with the biggest cylinders: 33 of 255 heads and 63 sectors.
dd if="$TMP/old.img" of="$TARGET" bs=512 seek=530145 count=64 conv=notrunc 2>/dev/null
start uefi "$TMP/first.log" "${stick[@]}" "${disk[@]}"
wait_for_text "$STICK" "$STICK_AT" "SECOND PART OVER" || fail "the second part did not get to its end"
sleep 5
stop
look
echo "found: $(live type scan/M68KI_Disk0); $(live type scan/M68KI_Others) others"
if [ "$SYSTEM" = aros ]; then
    live type prepare.txt >"$TMP/questions.txt"
    grep -q "The disk is ready" "$TMP/questions.txt" && grep -q "^  ${VDEV/ / unit }\$" "$TMP/questions.txt" || fail "the questions did not end with $VDEV"
    # AROS has 40 characters to a line, of which the window's borders take one.
    ! grep -E '.{40}' "$TMP/questions.txt" || fail "a line is too long for its window"
else
    [ "$(live type result.txt)" = "OK PREPARE" ] || fail "PREPARE: $(live type result.txt)"
    echo "drive: $(live type drive.txt)"
    [ "$(live type drive.txt)" = "${VDEV/ / unit }" ] || fail "that is not $VDEV"
fi
live type info.txt
live type info.txt | grep -q "No valid RDB found" || fail "the new drive was not empty"
live type install.log >"$TMP/install-log.txt"
[ "$(live type count-after.txt)" = 0 ] || fail "the new drive is offered as an empty disk"
# The partition table, by something else: FAT from 1 MiB, and the Amiga's behind it, of the size asked for.
python3 -I - "$TARGET" "$SIZE" <<'END' || fail "the partition table is wrong"
import os, struct, sys
path, size = sys.argv[1:]
end = os.path.getsize(path) >> 9
data = open(path, "rb").read(512)
parts = [struct.unpack("<B3xB3xII", data[446 + 16 * i:462 + 16 * i]) for i in range(4)]
print(parts, "of", end)
assert data[510:] == b"\x55\xaa" and parts[0] == (0x80, 0x0C, 2048, 522240) and parts[2:] == [(0, 0, 0, 0)] * 2
active, kind, first, count = parts[1]
assert (active, kind) == (0, 0x76) and 524288 <= first < 524288 + 16384 and first + count <= end
want = end - first if size == "REST" else int(size) << 11
assert want - 16384 < count <= want, (want, count)
END
python3 -I -c 'import sys
f = open(sys.argv[1], "rb"); f.seek(530145 << 9); sys.exit(any(f.read(64 << 9)))' "$TARGET" || fail "an old RDB is left behind the start"
export MTOOLS_SKIP_CHECK=1
kickstart=KICKSTART.ROM
[ "$SYSTEM" = amigaos ] || kickstart=
for f in M68K.CFG $kickstart DRIVERS.ROM BOARD-PC limine-bios.sys limine.conf EFI/BOOT/BOOTX64.EFI EFI/BOOT/BOOTAA64.EFI EFI/BOOT/BOOTIA32.EFI; do
    for i in "$STICK" "$TARGET"; do mcopy -n -o -i "$i@@1M" "::/$f" "$TMP/$(basename "$i").file"; done
    cmp "$TMP/stick.img.file" "$TMP/target.img.file" || fail "$f is not the same on the disk"
done

start "$FIRMWARE" "$TMP/disk.log" "${disk[@]}"
wait_for_text "$TARGET" "$STICK_AT" "STARTED WITHOUT THE STICK" || fail "the computer does not start from the disk"
echo "ALL PASS: a blank $DISK disk is prepared by the Amiga with $SYSTEM, and starts from $FIRMWARE without the stick ($ARCH)"
