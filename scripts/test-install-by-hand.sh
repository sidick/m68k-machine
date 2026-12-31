#!/usr/bin/env bash
# The commands of docs/install-by-hand.md, taken from there and run as they are, in a real Linux on a virtual PC. Then the Amiga starts from what
# they made: first with the USB stick, from which it partitions its drive and copies Workbench there, and then without.
#
#   scripts/build-driver-rom.sh; scripts/fetch-amipart.sh; scripts/test-install-by-hand.sh
#
# CASE=beside (default): a disk with a GPT and a Linux that starts from it with GRUB. It has to start as before, with no file
#   changed; the Amiga starts from the firmware's menu, and then from GRUB's.
# CASE=gpt or mbr: a disk of its own. FIRMWARE=uefi (default) or bios.
# DISK=nvme (default) or sata. KEEP=DIR for the logs. TIMEOUT= seconds for each part.
# Needs Docker, to make that Linux once (target/by-hand-linux), and licensed media: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
CASE="${CASE:-beside}" FIRMWARE="${FIRMWARE:-uefi}" DISK="${DISK:-nvme}" DOC=docs/install-by-hand.md
LINUX=target/by-hand-linux QEMU_SHARE="${QEMU_SHARE:-/opt/homebrew/share/qemu}"
case "$DISK" in
    nvme) VDEV="nvmevd.device 0" NAME=/dev/nvme0n1 P=p STICK_NAME=/dev/sda1 ;;
    sata) VDEV="sata.device 1" NAME=/dev/sda P='' STICK_NAME=/dev/sdb1 ;;
    *) echo "error: no DISK=$DISK" >&2; exit 1 ;;
esac
case "$CASE $FIRMWARE" in
    "beside uefi") BOOT=3 AMIGA=5 ;; # the other system has 1, 2 and 4
    "gpt uefi" | "gpt bios") BOOT=2 AMIGA=3 ;;
    "mbr uefi" | "mbr bios") BOOT=1 AMIGA=2 ;;
    *) echo "error: no CASE=$CASE with FIRMWARE=$FIRMWARE" >&2; exit 1 ;;
esac
if [ ! -s "$LINUX/initrd" ] || [ tools/by-hand-linux/init -nt "$LINUX/initrd" ] || [ tools/by-hand-linux/build.sh -nt "$LINUX/initrd" ]; then
    mkdir -p "$LINUX"
    docker run --rm -v "$PWD/$LINUX:/w" -v "$PWD/tools/by-hand-linux:/src:ro" alpine:3.22 sh /src/build.sh >/dev/null
fi
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-by-hand.XXXXXX")" QPID=
stop() { [ -z "$QPID" ] || { kill "$QPID" 2>/dev/null || true; wait "$QPID" 2>/dev/null || true; QPID=; }; }
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.txt "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $1 ($CASE, $DISK, $FIRMWARE)" >&2; tail -25 "$LOG" | tr -d '\r' | cut -c1-200 >&2; exit 1; }
STICK="$TMP/stick.img" TARGET="$TMP/target.img" VARS="$TMP/vars.fd" LOG=/dev/null
blank() { python3 -I -c 'import sys; open(sys.argv[1], "wb").truncate(int(sys.argv[2]) << 20)' "$1" "$2"; }
# The commands below that mark in the document.
from_doc() {
    python3 -I - "$DOC" "$1" <<'END'
import re, sys
found = re.findall(r"<!-- test: %s -->\n```\w*\n(.*?)```" % re.escape(sys.argv[2]), open(sys.argv[1]).read(), re.S)
assert len(found) == 1, (sys.argv[2], len(found))
print(found[0], end="")
END
}

# ---- the stick ----
cat >"$TMP/script.amipart" <<END
OPEN $VDEV
INIT NEW
ADDPART NAME=HD0 LOW=START HIGH=+48M TYPE=DOS3 BOOTPRI=0 BOOTABLE VOLNAME=Workbench
WRITE
CLOSE
END
{
    "$XDFTOOL" -r nondistribution/m68k-machine.hdf type S/User-Startup | sed '/^AMIGA/d'
    cat <<END
FailAt 30
If EXISTS SYS:installed
  Echo >SYS:third "STARTED" "WITHOUT" "THE" "STICK"
  Info >SYS:volumes.txt
  Wait 9999
EndIf
Install/AmiPart >SYS:info.txt DEV=${VDEV/ /:} INFO
Install/AmiPart >SYS:part.txt SCRIPT S:test-script FORCE
Wait 5
Copy SYS: Workbench: ALL CLONE QUIET
Echo >Workbench:installed "\$RC"
Info >SYS:volumes.txt
Wait 5
Echo >SYS:second "SECOND" "PART" "OVER"
Wait 9999
END
} >"$TMP/startup"
scripts/patch-install-hdf.sh nondistribution/m68k-machine.hdf "$TMP/live.hdf" >/dev/null
"$XDFTOOL" "$TMP/live.hdf" delete S/User-Startup + write "$TMP/startup" S/User-Startup + write "$TMP/script.amipart" S/test-script >/dev/null
KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" HDF="$TMP/live.hdf" \
    DRIVERS=nondistribution/DRIVERS.ROM OUT="$STICK" scripts/build-usb-image.sh >/dev/null

# ---- the computer ----
cp "$QEMU_SHARE/edk2-i386-vars.fd" "$VARS"
chmod u+w "$VARS"
blank "$TARGET" 12288
machine() { # firmware, log, further arguments
    local how=()
    LOG="$TMP/$2.log"
    [ "$1" = bios ] || how=(-drive "if=pflash,format=raw,readonly=on,file=$QEMU_SHARE/edk2-x86_64-code.fd" -drive "if=pflash,format=raw,file=$VARS")
    shift 2
    case "$DISK" in
        nvme) how+=(-device nvme,drive=target,serial=1,bootindex=1) ;;
        sata) how+=(-device ide-hd,bus=ide.1,drive=target,bootindex=1) ;;
    esac
    # bootindex would change UEFI's own order, which is what CASE=beside is about.
    [ "$CASE" != beside ] || how[${#how[@]}-1]="${how[${#how[@]}-1]%,bootindex=1}"
    qemu-system-x86_64 -M q35 -cpu max -m 2048 -display none -vga std -net none -serial "file:$LOG" ${how[@]+"${how[@]}"} \
        -drive "file=$TARGET,if=none,id=target,format=raw" -device qemu-xhci,id=usb -device usb-kbd,bus=usb.0 "$@" &
    QPID=$!
}
stick=(-drive "file=$STICK,if=none,id=stick,format=raw" -device usb-storage,bus=usb.0,port=2,drive=stick,removable=on)
MTOOLS_SKIP_CHECK=1
export MTOOLS_SKIP_CHECK
blank "$TMP/files.img" 80
mformat -i "$TMP/files.img" -F ::
mcopy -s -i "$TMP/files.img" "$LINUX/vmlinuz" "$LINUX/initrd" "$LINUX/grubx64.efi" "$LINUX/grubmods" ::/
# Commands in Linux, from standard input. It is started by QEMU, or by what is on the disk.
linux() { # by what (qemu, disk), log
    { echo 'sudo() { "$@"; }; set -ex'; echo "DISK=$NAME STICK=$STICK_NAME BOOT=$NAME$P$BOOT AMIGA=$NAME$P$AMIGA PART=$BOOT AMIGA_PART=$AMIGA P=$NAME$P"; cat; } >"$TMP/job"
    python3 -I -c 'import sys; data = open(sys.argv[1], "rb").read(); open(sys.argv[2], "wb").write(data.ljust(1 << 20, b"\0"))' "$TMP/job" "$TMP/job.img"
    local how=(-drive "file=$TMP/job.img,if=none,id=job,format=raw" -device virtio-blk-pci,drive=job
        -drive "file=$TMP/files.img,if=none,id=files,format=raw" -device virtio-blk-pci,drive=files)
    [ "$1" = disk ] || how+=(-kernel "$LINUX/vmlinuz" -initrd "$LINUX/initrd" -append "console=ttyS0 quiet from=qemu")
    machine uefi "$2" "${stick[@]}" "${how[@]}"
    local end=$((SECONDS + ${TIMEOUT:-300}))
    while kill -0 "$QPID" 2>/dev/null; do
        [ $SECONDS -lt $end ] || { stop; fail "Linux did not end: $2"; } # mostly in a subshell, whose QPID the trap does not know
        sleep 1
    done
    QPID=
    grep -qa "^JOB ENDED 0" "$LOG" || fail "a command in Linux failed: $2"
}
amiga() { # image, place, text
    local end=$((SECONDS + ${TIMEOUT:-300}))
    until python3 -I -c 'import sys
f = open(sys.argv[1], "rb"); f.seek(int(sys.argv[2])); sys.exit(sys.argv[3].encode() not in f.read(64 << 20))' "$@"; do
        [ $SECONDS -lt $end ] || fail "not in time: $3"
        kill -0 "$QPID" 2>/dev/null || fail "QEMU ended"
        sleep 2
    done
    sleep 4
    stop
}

# ---- the work ----
if [ "$CASE" = beside ]; then
    linux qemu 0-other-system <<'END'
sgdisk -n 1:0:+200M -t 1:EF00 -c 1:ESP -n 2:0:+1G -t 2:8300 -c 2:Linux -n 4:0:+64M -t 4:8300 -c 4:Data $DISK
partx -u $DISK || true
sleep 2
mkfs.fat -F 32 -n ESP ${P}1
mkfs.ext4 -q -L linux ${P}2
mkfs.ext4 -q -L data ${P}4
mkdir -p /mnt/f /mnt/e /mnt/l
mount /dev/vdb /mnt/f; mount ${P}1 /mnt/e; mount ${P}2 /mnt/l
mkdir -p /mnt/e/EFI/other /mnt/e/grub/x86_64-efi
cp /mnt/f/grubx64.efi /mnt/e/EFI/other/
cp /mnt/f/grubmods/* /mnt/e/grub/x86_64-efi/
cp /mnt/f/vmlinuz /mnt/f/initrd /mnt/l/
cat >/mnt/e/grub/grub.cfg <<'CFG'
set timeout=2
set default=0
menuentry "Linux" {
    search --no-floppy --label linux --set=root
    linux /vmlinuz console=ttyS0 quiet from=disk
    initrd /initrd
}
CFG
dd if=/dev/urandom of=/mnt/l/data bs=1M count=200
cd /mnt/l; sha256sum data vmlinuz initrd >/mnt/l/sums
cd /mnt/e; find EFI grub/x86_64-efi -type f | xargs sha256sum >/mnt/l/esp-sums
cd /
umount /mnt/e /mnt/l
efibootmgr -c -d $DISK -p 1 -L Linux -l '\EFI\other\grubx64.efi'
END
    {
        # As on a computer that is in use: the system's disk is, and the desktop has opened the stick.
        echo 'grep from=disk /proc/cmdline; cd /tmp; mkdir -p /mnt/root /mnt/desktop; mount ${P}2 /mnt/root; mount $STICK /mnt/desktop'
        from_doc gpt-beside
        echo 'sleep 2; sgdisk -p $DISK; ls -l $BOOT $AMIGA'
        from_doc close-stick
        from_doc files
        echo '[ $? = 0 ]; umount /mnt/root'
        from_doc menu
        echo '[ $? = 0 ]; FIRST=$NEW'
        from_doc menu # a second time: another line, and the first is as it was
        echo '[ $? = 0 ]; [ -n "$FIRST" ]; [ "$FIRST" != "$NEW" ]; [ $(efibootmgr | grep -c "m68k Machine") = 2 ]; efibootmgr'
        echo 'case $(efibootmgr | sed -n "s/^BootOrder: //p") in "$ORDER,$NEW") ;; *) exit 1 ;; esac'
        echo 'mkdir -p /mnt/e; mount ${P}1 /mnt/e'
        echo "cat >>/mnt/e/grub/grub.cfg <<'CFG'"
        from_doc grub
        echo 'CFG'
        echo 'umount /mnt/e; efibootmgr --delete-bootnum --bootnum $FIRST; efibootmgr --bootnext $NEW'
    } | linux disk 1-by-hand
else
    { from_doc "$CASE-whole"; echo 'sleep 2; sfdisk -d $DISK; ls -l $BOOT $AMIGA'; from_doc files; echo '[ $? = 0 ]'; } | linux qemu 1-by-hand
    if [ "$FIRMWARE" = bios ]; then # by the same program, but on the image
        commands="$(from_doc bios)"
        grep -q "/v12.12.0/" "$DOC" && grep -q "^VERSION=12.12.0 " scripts/build-usb-image.sh || fail "the document has another Limine than the stick"
        (sudo() { "$@"; }; DISK="$TARGET"; cd target/usb/limine-12.12.0; eval "$commands") || fail "limine"
    fi
fi
AT="$(python3 -I - "$TARGET" "$AMIGA" <<'END'
import struct, sys
f, n = open(sys.argv[1], "rb"), int(sys.argv[2]) - 1
data = f.read(34 * 512)
if data[512:520] == b"EFI PART":
    entry = data[1024 + 128 * n :][:128]
    assert entry[:16].hex() == "bcee823fc9879740816589d6540557c0", entry[:16].hex()
    print(struct.unpack_from("<Q", entry, 32)[0] * 512)
else:
    entry = data[446 + 16 * n :][:16]
    assert entry[4] == 0x76
    print(struct.unpack_from("<I", entry, 8)[0] * 512)
END
)" || fail "no Amiga partition where the document says"

machine "$FIRMWARE" 2-amiga-with-stick "${stick[@]}"
amiga "$STICK" $((256 << 20)) "SECOND PART OVER"
dd if="$STICK" of="$TMP/live-now.hdf" bs=1048576 skip=256 2>/dev/null
"$XDFTOOL" -r "$TMP/live-now.hdf" type info.txt | tee "$TMP/info.txt"
grep -q "No valid RDB found" "$TMP/info.txt" || fail "the drive was not empty"
"$XDFTOOL" -r "$TMP/live-now.hdf" type volumes.txt | tee "$TMP/volumes.txt"
if [ "$CASE" = beside ]; then
    grep -a "BdsDxe: starting" "$LOG" | tr -d '\r' | cut -c1-80
    grep -qa 'BdsDxe: starting .*"m68k Machine"' "$LOG" || fail "that was not the line in the firmware's menu"
    CHECK='grep from=$FROM /proc/cmdline
mkdir -p /mnt/e /mnt/l; fsck.ext4 -fn ${P}2; fsck.ext4 -fn ${P}4; fsck.fat -n ${P}1; sgdisk -v $DISK
mount -o ro ${P}2 /mnt/l; mount ${P}1 /mnt/e
(cd /mnt/l; sha256sum -c sums); (cd /mnt/e; sha256sum -c /mnt/l/esp-sums >/tmp/esp; tail -1 /tmp/esp; find .  -maxdepth 2)'
    { echo FROM=disk; echo "$CHECK"; echo 'sed -i s/default=0/default=1/ /mnt/e/grub/grub.cfg; umount /mnt/e /mnt/l'; } | linux disk 3-other-system-again
fi
machine "$FIRMWARE" 4-amiga-without-stick
amiga "$TARGET" "$AT" "STARTED WITHOUT THE STICK"
if [ "$CASE" = beside ]; then
    grep -qa 'BdsDxe: starting .*"Linux"' "$LOG" || fail "that was not by GRUB"
    { # and away with it
        echo FROM=qemu; echo "$CHECK"; echo 'umount /mnt/e /mnt/l'
        echo 'NUMBER=$(efibootmgr | sed -n "s/^Boot\([0-9A-F]*\).*m68k Machine.*/\1/p"); [ -n "$NUMBER" ]'
        from_doc away
        echo 'efibootmgr; if efibootmgr | grep "m68k Machine"; then exit 1; fi; sgdisk -v $DISK; sgdisk -p $DISK; [ $(sgdisk -p $DISK | grep -c "^  *[0-9]") = 3 ]'
        echo 'fsck.ext4 -fn ${P}2; fsck.ext4 -fn ${P}4; fsck.fat -n ${P}1'
    } | linux qemu 5-other-system-at-the-end
fi
echo "ALL PASS: $CASE, $DISK, $FIRMWARE: set up as docs/install-by-hand.md says, and the Amiga starts from it without the stick"
