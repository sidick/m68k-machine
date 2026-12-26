#!/usr/bin/env bash
# The boards start the Amiga from the ISO of an AmigaOS CD on their boot partition (docs/hostblk-protocol.md
# section 4a), and it copies a file from the CD to a hard disk, which has to be the same there.
#
#   scripts/build-driver-rom.sh; scripts/test-iso.sh
#
# BOARD=pc (default) or q35. FIRMWARE=bios|uefi for pc; ARCH=aarch64 and ACCEL=hvf for q35.
# DISK=guest (default) or host, for q35: who drives the hard disk.
# CASE=boot. CASE=off: iso = no. CASE=bad: a file that is no ISO. With both the hard disk has to start.
# CASE=nofs: drivers = no, so with nothing to read the CD (q35, and DISK=host). CASE=cut: an ISO that ends too early.
# Both have to be reported.
# IMAGE=FILE: a finished public image (docs/nightly-images.md) as a USB stick, to which only the Kickstart and the ISO are
# copied, as its user would. Settings and drivers are the image's own. CASE=boot and off only, and DISK= does nothing.
# KICKSTART_ROM=cd, with IMAGE=: only the ISO is copied, and the board has to take the Kickstart from it. From UEFI it also
# has to leave it on the stick, and the hard disk has to start with that once the ISO is gone.
# ISO=FILE any bootable one with S/Startup-Sequence. Nothing depends on a certain version.
# TIMEOUT= seconds. KEEP=DIR for the log. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
BOARD="${BOARD:-pc}" CASE="${CASE:-boot}" DISK="${DISK:-guest}" ISO="${ISO:-nondistribution/AmigaOS3.2CD.iso}"
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
for f in "$ISO" $([ "$ROM" = cd ] || echo "$ROM") nondistribution/DRIVERS.ROM nondistribution/m68k-machine.hdf; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-iso.XXXXXX")" QPID=
LOG="$TMP/serial.log" HDF="$TMP/boot.hdf"
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$LOG" "$KEEP/" || true; }; rm -rf "$TMP"' EXIT

# The CD's startup-sequence is written over in place. The file is the CD's biggest up to 2 MB.
python3 -I - "$ISO" "$TMP" <<'END'
import subprocess, sys
iso, tmp = sys.argv[1:]
def tar(*args): return subprocess.run(["bsdtar", *args], capture_output=True, check=True).stdout
files = []
for line in tar("-tvf", iso).decode("latin-1").splitlines():
    f = line.split(None, 8)
    if line[0] == "-" and f[4].isdigit(): files.append((int(f[4]), f[8]))
name = next(n for _, n in files if n.lower() == "s/startup-sequence")
size, copied = max(f for f in files if f[0] <= 2 << 20 and " " not in f[1])
data = tar("-xOf", iso, copied)
assert len(data) == size
open(tmp + "/original", "wb").write(data)
script = f'Copy CD0:{copied} DH0:copied\nEcho >DH0:booted "CD"\nEcho >DH0:done "ISO" "TEST" "OVER"\nQuit\n'.encode()
old = tar("-xOf", iso, name)
image = bytearray(open(iso, "rb").read())
at = image.find(old)
assert at >= 0 and at % 2048 == 0 and len(old) > len(script)
image[at:at + len(old)] = script + b"\n" * (len(old) - len(script))
open(tmp + "/cd.iso", "wb").write(image)
print(f"{copied}, {size} bytes")
END
cp nondistribution/m68k-machine.hdf "$HDF"
printf 'Echo >DH0:booted "disk"\nEcho >DH0:done "ISO" "TEST" "OVER"\n' >"$TMP/startup"
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null
want=CD
case "$CASE" in
    boot) ;;
    off) want=disk; echo "iso = no" >"$TMP/M68K.CFG" ;;
    bad) want=disk; head -c 3000000 /dev/urandom >"$TMP/cd.iso" ;;
    nofs) want=disk DISK=host; echo "drivers = no" >"$TMP/M68K.CFG"; [ "$BOARD" = q35 ] || { echo "error: only for q35" >&2; exit 1; } ;;
    cut) head -c 40000000 "$TMP/cd.iso" >"$TMP/cut.iso"; mv "$TMP/cut.iso" "$TMP/cd.iso" ;;
    *) echo "error: no CASE=$CASE" >&2; exit 1 ;;
esac
touch "$LOG" "$TMP/M68K.CFG"

if [ -n "${IMAGE:-}" ]; then
    [ "$CASE" = boot ] || [ "$CASE" = off ] || { echo "error: IMAGE= is for CASE=boot and off" >&2; exit 1; }
    cat "$IMAGE" >"$TMP/pc.img" # macOS's cp can go on for ever with a file that has holes
    export MTOOLS_SKIP_CHECK=1
    [ "$ROM" = cd ] || mcopy -i "$TMP/pc.img@@1M" "$ROM" ::/KICKSTART.ROM
    mcopy -i "$TMP/pc.img@@1M" "$TMP/cd.iso" ::/AMIGA.ISO
    if [ "$CASE" = off ]; then
        mtype -i "$TMP/pc.img@@1M" ::/M68K.CFG >"$TMP/all.cfg"
        echo "iso = no" >>"$TMP/all.cfg"
        mcopy -o -i "$TMP/pc.img@@1M" "$TMP/all.cfg" ::/M68K.CFG
    fi
elif [ "$ROM" = cd ]; then
    echo "error: KICKSTART_ROM=cd is for IMAGE=" >&2; exit 1
fi
start() {
if [ "$BOARD" = pc ]; then
    [ -n "${IMAGE:-}" ] || OUT="$TMP/pc.img" HDF=none ISO="$TMP/cd.iso" KICKSTART="$ROM" CONFIG="$TMP/M68K.CFG" \
        LIMINE=yes DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh >/dev/null
    args=()
    if [ "${FIRMWARE:-bios}" = uefi ]; then
        code="${OVMF_CODE:-}"
        for f in /opt/homebrew/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd; do
            [ -n "$code" ] || [ ! -f "$f" ] || code="$f"
        done
        args=(-drive "if=pflash,format=raw,readonly=on,file=$code")
    fi
    qemu-system-x86_64 -M q35 -m 1024 -display none -vga std -serial "file:$LOG" -device qemu-xhci \
        -drive "file=$TMP/pc.img,format=raw,if=none,id=b" -device usb-storage,drive=b,bootindex=0 \
        -drive "file=$HDF,format=raw,index=1,media=disk" ${args[@]+"${args[@]}"} 2>"$TMP/qemu.log" &
elif [ -n "${IMAGE:-}" ]; then
    more=(-device ahci,id=sata -device ide-hd,drive=boot,bus=sata.0)
    # sata.device finds no disk on QEMU's ARM board (docs/boot-modules.md section 5), nor has that a display.
    [ "${ARCH:-}" != aarch64 ] || more=(-device virtio-blk-pci,drive=boot -device ramfb)
    KICKSTART_ROM= ESP_DISK=none BUILD_PROFILE=release E1000E=no ./scripts/run-qemu-q35.sh -m 1024 -device qemu-xhci,id=usb \
        -drive "file=$TMP/pc.img,if=none,id=stick,format=raw" -device usb-storage,bus=usb.0,drive=stick,bootindex=0 \
        -device usb-kbd,bus=usb.0 -device usb-mouse,bus=usb.0 -drive "file=$HDF,if=none,id=boot,format=raw" \
        "${more[@]}" >"$LOG" 2>&1 &
else
    { cat vm/M68K.CFG "$TMP/M68K.CFG"; echo "pci = pcie"; [ "$DISK" != guest ] || echo "disk = guest"; } >"$TMP/all.cfg"
    mkdir "$TMP/files"
    mv "$TMP/cd.iso" "$TMP/files/AMIGA.ISO"
    cp nondistribution/DRIVERS.ROM "$TMP/files/"
    ESP_FILE="$TMP/files" M68K_CFG="$TMP/all.cfg" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
        ./scripts/run-qemu-q35.sh -m 1024 -drive "file=$HDF,if=none,id=boot,format=raw" \
        -device virtio-blk-pci,drive=boot >"$LOG" 2>&1 &
fi
QPID=$!
}
fail() { echo "FAIL: $1 ($BOARD, $CASE)" >&2; grep -a "iso\|ISO\|hostblk\|CD\|STOPPED\|PANIC\|error" "$LOG" | cut -c1-160 | tail -20 >&2; exit 1; }
run() {
start
for _ in $(seq "${TIMEOUT:-500}"); do
    ! grep -qa "ISO TEST OVER" "$HDF" || break
    kill -0 "$QPID" 2>/dev/null || break
    [ "$CASE" != cut ] || ! grep -qa "NOT complete" "$LOG" || { echo "ALL PASS: ISO on $BOARD, case cut"; exit; }
    sleep 1
done
sleep 2
stop
wait "$QPID" 2>/dev/null || true
}
run
grep -qa "ISO TEST OVER" "$HDF" || fail "nothing started to the end"
booted="$("$XDFTOOL" -r "$HDF" type booted)"
[ "$booted" = "$want" ] || fail "it started from the $booted"
if [ "$want" = CD ]; then
    "$XDFTOOL" -r "$HDF" read copied "$TMP/copied" >/dev/null || fail "no copy"
    cmp "$TMP/original" "$TMP/copied" || fail "the copy is not the original"
fi
[ "$CASE" != bad ] || grep -qa "NOT used, as it is no image of a CD" "$LOG" || fail "the board did not say why"
if [ "$CASE" = nofs ]; then
    grep -qa "CANNOT use the CD" "$LOG" || fail "the board did not say that the CD is of no use"
    grep -qa "the CD is NOT mounted" "$LOG" || fail "the boot ROM did not say so"
fi
if [ "$ROM" = cd ]; then
    grep -qa "Kickstart: [0-9.]* from AMIGA.ISO\|KICKSTART.ROM: not there, so it is .* from AMIGA.ISO" "$LOG" || fail "not the CD's Kickstart"
    if [ "$BOARD" = q35 ]; then
        mcopy -i "$TMP/pc.img@@1M" ::/KICKSTART.ROM "$TMP/kept.rom" || fail "no KICKSTART.ROM was left on the stick"
        # Of the files on the CD it has to be one with that name.
        same=
        while read -r name; do
            ! bsdtar -xOf "$ISO" "$name" | cmp -s - "$TMP/kept.rom" || same="$name"
        done < <(bsdtar -tf "$ISO" | grep -i "^ROMS\{0,1\}/.*A1200.*\.rom$")
        [ -n "$same" ] || fail "the KICKSTART.ROM on the stick is not the CD's"
        mdel -i "$TMP/pc.img@@1M" ::/AMIGA.ISO
        cp nondistribution/m68k-machine.hdf "$HDF"
        "$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence >/dev/null
        : >"$LOG"
        run
        grep -qa "ISO TEST OVER" "$HDF" || fail "nothing started without the ISO"
        grep -qa "KICKSTART.ROM loaded from" "$LOG" || fail "not from the file"
        echo "$same was left on the stick, and starts the hard disk without the CD"
    fi
fi
echo "ALL PASS: ISO on $BOARD, case $CASE, started from the $booted"
