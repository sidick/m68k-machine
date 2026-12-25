#!/usr/bin/env bash
# Disk speed on the UEFI board, by who drives the disk (docs/hostblk-protocol.md section 9a):
#   scripts/bench-q35-disk.sh host    the host, over UEFI: hostblk.device
#   scripts/bench-q35-disk.sh guest   the guest: sata.device from the board ROM
# NAME=virtioblk.device: the disk is a virtio-blk one, for either of them.
# Same image; on x86 the same QEMU controller as well. ARM firmware in QEMU has no SATA
# driver, so there the host has the disk on NVMe. devtest reads from the device, DiskSpeed goes through the
# file system. Both time themselves by the guest's clock, which stands still while the host
# is busy for long. So each line starts with the seconds that passed here since the line before:
# a rate of DiskSpeed's is over 8 s, and is too high by as much as those are more than 8.
#
# ARCH=aarch64 ACCEL=hvf runs the board natively on an Apple computer: emulating the PC as
# well says little about disks. DRIVER= names another build of sata.device; ARM needs one with
# https://github.com/AmigaPorts/sata.device/pull/2. Compare runs of one computer only.
#
# Needs the diskspeed and devtest images in nondistribution/ (tools/amibake). Run by hand.
set -euo pipefail
WHO="${1:-}"
case "$WHO" in host|guest) ;; *) sed -n '2,6p' "$0" >&2; exit 1 ;; esac
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
IMAGE=nondistribution/m68k-machine-diskspeed.hdf
DEVTEST=nondistribution/m68k-machine-devtest.hdf
NAME="${NAME:-sata.device}"
DRIVER="${DRIVER:-nondistribution/emu68/$NAME}"
for f in "$ROM" "$IMAGE" "$DEVTEST" "$DRIVER"; do [ -f "$f" ] || { echo "error: $f not found" >&2; exit 1; }; done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/bench-q35-disk.XXXXXX")"
PID=
trap '[ -z "$PID" ] || kill "$PID" 2>/dev/null || true; rm -rf "$TMP"' EXIT
cp "$IMAGE" "$TMP/disk.hdf"
cp vm/M68K.CFG "$TMP/M68K.CFG"
DEVICE=hostblk.device
UNIT=0
if [ "$WHO" = guest ]; then
    DEVICE="$NAME"
    cp "$DRIVER" "$TMP/$NAME"
    printf 'disk = guest\nmodule = \\%s\n' "$NAME" >>"$TMP/M68K.CFG"
    export ESP_FILE="$TMP/$NAME"
    # ARM's EFI partition is on a virtio disk of its own, which is unit 0 then.
    [ "$NAME" != virtioblk.device ] || [ "${ARCH:-}" != aarch64 ] || UNIT=1
fi
cat >"$TMP/run" <<LINES
FailAt 21
C:Wait 5
Date >SER:
Echo >SER: "BENCH wait"
C:Wait 10
Echo >SER: "BENCH devtest"
C:devtest >SER: -b $DEVICE $UNIT
Echo >SER: "BENCH diskspeed"
C:DiskSpeed >SER: DRIVE DH0: DIR SEEK FAST LONG ${MINTIME:+MINTIME $MINTIME}
Date >SER:
Echo >SER: "BENCH end"
LINES
"$XDFTOOL" -r "$DEVTEST" read C/devtest "$TMP/devtest" >/dev/null
"$XDFTOOL" "$TMP/disk.hdf" delete S/AmiBake-Startup + write "$TMP/run" S/AmiBake-Startup \
    + write "$TMP/devtest" C/devtest >/dev/null
xdf_verify "$TMP/disk.hdf" S/AmiBake-Startup "$TMP/run" "$TMP" >/dev/null

LOG="${SERIAL_LOG:-$TMP/serial.log}"
ATTACH=()
if [ "$NAME" = virtioblk.device ]; then
    # A late slot, or QEMU puts it before the EFI partition's disk.
    ATTACH=(-drive "if=none,id=vb,format=raw,file=$TMP/disk.hdf" -device virtio-blk-pci,drive=vb,addr=10)
elif [ "$WHO" = host ] && [ "${ARCH:-}" = aarch64 ]; then
    ATTACH=(-drive "if=none,id=nv,format=raw,file=$TMP/disk.hdf" -device nvme,drive=nv,serial=1)
else
    export SATA_IMG="$TMP/disk.hdf"
fi
BUILD_PROFILE=release M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" \
    ./scripts/run-qemu-q35.sh ${ATTACH[@]+"${ATTACH[@]}"} ${QEMU_EXTRA:-} >"$TMP/pipe.log" 2>&1 &
PID=$!
# Each line with the time that this computer saw it.
python3 -I - "$TMP/pipe.log" "$LOG" "$PID" "${TIMEOUT:-900}" "$WHO" <<'PY'
import os, sys, time
src, out, pid, limit = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
who, start, rest = sys.argv[5], time.time(), b""
with open(src, "rb") as f, open(out, "w") as o:
    while time.time() - start < limit:
        data = f.read()
        if not data:
            time.sleep(0.02)
            try: os.kill(pid, 0)
            except OSError: sys.exit("FAIL: QEMU ended early")
            continue
        *lines, rest = (rest + data).split(b"\n")
        for line in lines:
            text = line.decode("latin-1").rstrip("\r")
            print(f"{time.time():.2f} {text}", file=o, flush=True)
            if "BENCH end" in text: sys.exit(0)
            if who == "host" and "hostblk: no drive attached" in text: sys.exit("FAIL: the host found no disk")
sys.exit("FAIL: no end after %d s" % limit)
PY
kill "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
PID=
if [ "$WHO" = host ]; then
    grep -qa "hostblk: unit 0 attached (writable" "$LOG" || { echo "FAIL: the host did not serve the disk" >&2; exit 1; }
else
    grep -qa "hostblk: no drive attached" "$LOG" || { echo "FAIL: the host served a disk" >&2; exit 1; }
fi
# x86 firmware shows each line twice.
grep -a "GUEST | " "$LOG" | sed -n '/BENCH wait/,$p' | sed 's/GUEST | //' |
    awk '{ t = $1; $1 = ""; if ($0 != was) { printf "%7.2f %s\n", t - (last ? last : t), $0; last = t } was = $0 }'
