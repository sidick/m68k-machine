#!/usr/bin/env bash
# The soak of the 68k and the PowerPC at the same time (crates/machine-hosted/examples/ppc-soak.rs) on Linux on a real x86-64 processor: in
# the VM on a Proxmox server that tools/proxmox.py manages.
#
#   rustup target add x86_64-unknown-linux-musl
#   scripts/ppc-soak-images.sh; scripts/ppc-soak-proxmox.sh [ROUNDS [PARALLEL [FIRST-SEED]]]      (default 100 1 1)
#
# First come tests/two_processors.rs and the times of two bzip2s, each alone and both at once.
# KEEP=FILE for what it said, and FILE.connection for the connection. CORES= of the VM (default: as it is). IMAGE=FILE only makes the image, for
#   qemu-system-x86_64 -M q35 -cpu max -smp 2 -m 4G -serial stdio -display none -bios OVMF -drive file=FILE,format=raw
#
# QUIET= seconds without a word are a failure (1500).
# RUN='...' has the VM's shell do that in place of all this, in the directory with machine-hosted, ppc-soak and images.
#
# WHAT IT DOES TO THE VM: it is stopped, its disk sata0 is DELETED, its firmware and boot order are changed, and it is left stopped with the
# image as sata0. Its other disks are not touched, also unused ones. The image has your Kickstart and AmigaOS in it, and a copy
# stays on the storage UPLOAD. Nothing is written to a disk of the VM: Linux and all files are in its memory, of which it needs 4 GB.
#
# Linux is Alpine's kernel and the initramfs beside it, from its released ISO.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROUNDS="${1:-100}" PARALLEL="${2:-1}" FIRST="${3:-1}"
UPLOAD="${UPLOAD:-local}" DISKS="${DISKS:-local-lvm}" NAME=m68k-machine-test.raw IMAGES=nondistribution/ppc-soak
ISO=alpine-virt-3.22.8-x86_64.iso ISO_SHA256=93ccf2243ee4fc19c78063774f92ff3d328390bae76bda5bfeaf42db46ce5059
LIMINE=target/usb/limine-12.12.0
[ -s $IMAGES/both-work.hdf ] || { echo "error: no $IMAGES (scripts/ppc-soak-images.sh)" >&2; exit 1; }
[ -s $LIMINE/BOOTX64.EFI ] || { echo "error: no $LIMINE (scripts/build-usb-image.sh fetches it)" >&2; exit 1; }
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ppc-soak-proxmox.XXXXXX")" SERIAL='' STARTED=''
vm() { python3 tools/proxmox.py "$@"; }
finish() {
    [ -z "$SERIAL" ] || kill "$SERIAL" 2>/dev/null || true
    [ -z "$STARTED" ] || vm stop || true
    [ -z "${KEEP:-}" ] || cp "$TMP/serial.log" "$KEEP" 2>/dev/null || true
    [ -z "${KEEP:-}" ] || cp "$TMP/connection.log" "$KEEP.connection" 2>/dev/null || true
    rm -rf "$TMP"
}
trap finish EXIT

mkdir -p target/alpine
if [ ! -s "target/alpine/$ISO" ]; then
    curl -fsSL --retry 3 -o "$TMP/iso" "https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/x86_64/$ISO"
    echo "$ISO_SHA256  $TMP/iso" | shasum -a 256 -c - >/dev/null || { echo "error: not the Alpine that is pinned" >&2; exit 1; }
    mv "$TMP/iso" "target/alpine/$ISO"
fi
mkdir "$TMP/alpine" "$TMP/root"
bsdtar -xf "target/alpine/$ISO" -C "$TMP/alpine" boot/vmlinuz-virt boot/initramfs-virt 'apks/x86_64/busybox-[0-9]*'

# Static programs, which need nothing of the Linux but its kernel. Rust's own linker, as a Mac has none for it.
triple=x86_64-unknown-linux-musl
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
cargo build -q --release -p machine-hosted --target $triple --bin machine-hosted --example ppc-soak
stress="$(cargo test --release -p machine-hosted --target $triple --test two_processors --no-run --message-format json 2>/dev/null |
    python3 -I -c 'import json, sys
print(*[m["executable"] for m in map(json.loads, sys.stdin) if m.get("executable") and m["target"]["name"] == "two_processors"])')"
mkdir "$TMP/root/soak"
# The busybox of the initramfs can do less.
bsdtar -xf "$TMP"/alpine/apks/x86_64/busybox-[0-9]*.apk -C "$TMP/root/soak" --strip-components 1 bin/busybox
cp target/$triple/release/machine-hosted target/$triple/release/examples/ppc-soak "$TMP/root/soak/"
cp "$stress" "$TMP/root/soak/two_processors"
cp -R $IMAGES "$TMP/root/soak/images"
cat >"$TMP/root/soak/init" <<END
#!/soak/busybox sh
/soak/busybox mkdir -p /soak/bin /proc /sys /dev /tmp
/soak/busybox --install -s /soak/bin
export PATH=/soak/bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
# The direct map is made there.
mkdir /dev/shm && mount -t tmpfs -o size=1g shm /dev/shm
mount -t tmpfs -o size=1g tmp /tmp
cd /soak
if [ -s run ]; then
    sh ./run 2>&1
    echo "RUN over"
    while :; do sleep 60; done
fi
{
    echo "LINUX \$(uname -r), \$(nproc) processors, \$(sed -n 's/^model name.*: //p' /proc/cpuinfo | head -1)"
    ./two_processors --test-threads 1 --nocapture 2>&1
    echo "STRESS over: \$?"
    ./ppc-soak --times ./machine-hosted images 2>&1
    ./ppc-soak ./machine-hosted images $ROUNDS $PARALLEL $FIRST 2>&1
} | tee /tmp/log
# Again and again, as nobody may have listened the first time.
while :; do
    echo "SUMMARY begin"
    grep -A 40 "LINUX\|STRESS\|TIMES\|BAD\|panicked" /tmp/log | grep -v ": good" | tail -200
    echo "SUMMARY good: \$(grep -c ': good' /tmp/log)"
    tail -1 /tmp/log
    echo "SUMMARY end"
    sleep 20
done
END
chmod +x "$TMP/root/soak/init"
[ -z "${RUN:-}" ] || printf '%s\n' "$RUN" >"$TMP/root/soak/run"
(cd "$TMP/root" && find . | bsdtar -cf "$TMP/soak.cpio" --format newc --uid 0 --gid 0 -n -T -)
cat >"$TMP/limine.conf" <<'END'
timeout: 0
serial: yes

/Soak
    protocol: linux
    path: boot():/VMLINUZ
    cmdline: console=ttyS0,115200 quiet panic=0 rdinit=/soak/init
    module_path: boot():/ALPINE
    module_path: boot():/SOAK
END
OUT="${IMAGE:-$TMP/image.raw}" MB=$((96 + ($(wc -c <"$TMP/soak.cpio") >> 20)))
rm -f "$OUT"
python3 -I - "$OUT" $MB <<'END'
import struct, sys
blocks = int(sys.argv[2]) << 11
with open(sys.argv[1], "wb") as f:
    f.truncate(blocks << 9)
    f.seek(446)
    f.write(struct.pack("<B3sB3sII", 0x80, b"\xfe\xff\xff", 0x0C, b"\xfe\xff\xff", 2048, blocks - 2048))
    f.seek(510)
    f.write(b"\x55\xaa")
END
export MTOOLS_SKIP_CHECK=1
FAT="$OUT@@1M"
mformat -i "$FAT" -F -v SOAK -T $(((MB - 1) * 2048)) -h 255 -s 63 ::
mmd -i "$FAT" ::/EFI ::/EFI/BOOT
mcopy -i "$FAT" $LIMINE/BOOTX64.EFI ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$FAT" "$TMP/limine.conf" ::/limine.conf
mcopy -i "$FAT" "$TMP/alpine/boot/vmlinuz-virt" ::/VMLINUZ
mcopy -i "$FAT" "$TMP/alpine/boot/initramfs-virt" ::/ALPINE
mcopy -i "$FAT" "$TMP/soak.cpio" ::/SOAK
[ -z "${IMAGE:-}" ] || { echo "made $IMAGE"; exit 0; }

vm upload "$OUT" "$UPLOAD" import "$NAME"
rm "$OUT"
[ "$(vm status)" = stopped ] || vm stop
disk="$(vm config | sed -n 's/^sata0 = \([^,]*\).*/\1/p')"
if [ -n "$disk" ]; then
    # It is an unused disk then, and only that one goes.
    vm set sata0=
    unused="$(vm config | DISK="$disk" awk '$1 ~ /^unused[0-9]+$/ && $3 == ENVIRON["DISK"] { print $1 }')"
    [ -z "$unused" ] || vm set "$unused="
fi
vm set "sata0=$DISKS:0,import-from=$UPLOAD:import/$NAME" boot=order=sata0 bios=ovmf ${CORES:+cores=$CORES}
STARTED=yes
vm start
# What comes from the VM may be any bytes. (Not set above: the image would be made wrong.)
export LC_ALL=C
# The connection may end in the hours that this takes. What it says itself is not the VM speaking.
(while :; do python3 tools/proxmox.py serial || true; sleep 2; done) >"$TMP/serial.log" 2>"$TMP/connection.log" &
SERIAL=$!
# A round has its own limits, 2000 seconds in all. Nothing to do with it is a stop that Linux does not survive:
# after a panic it stays down, and is quiet.
over() { grep -qa "SUMMARY end\|RUN over" "$TMP/serial.log"; }
give_up() {
    echo "FAIL: $1" >&2
    tail -20 "$TMP/serial.log" >&2
    echo "The connection to its serial port said:" >&2
    tail -5 "$TMP/connection.log" >&2
    exit 1
}
quiet=0 before=0
until over; do
    sleep 10
    if [ "$(vm status 2>/dev/null)" = stopped ]; then
        sleep 5
        over && break
        give_up "the VM has stopped"
    fi
    now=$(wc -c <"$TMP/serial.log")
    if [ "$now" = "$before" ]; then quiet=$((quiet + 10)); else quiet=0; fi
    before=$now
    [ $quiet -lt "${QUIET:-1500}" ] || give_up "nothing from the VM for $quiet s"
done
[ -z "${RUN:-}" ] || { tr -d '\r' <"$TMP/serial.log"; exit 0; }
tr -d '\r' <"$TMP/serial.log" | sed -n '/SUMMARY begin/,/SUMMARY end/p' | sed '/SUMMARY end/q'
grep -qa "STRESS over: 0" "$TMP/serial.log" || { echo "FAIL: two_processors" >&2; exit 1; }
grep -qa "SOAK over: $ROUNDS rounds, .* 0 BAD" "$TMP/serial.log" || { echo "FAIL: the soak" >&2; exit 1; }
echo "ALL PASS: the soak on Proxmox, $ROUNDS rounds"
