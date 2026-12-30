#!/usr/bin/env bash
# The USB image on a real x86-64 processor: in a VM on a Proxmox server (tools/proxmox.py), as its SATA disk, with
# AmigaOS and CPUBench on it. Kickstart has to come to the end of CPUBench by the Amiga's own drivers.
#
#   scripts/build-driver-rom.sh; scripts/patch-cpubench-hdf.sh; scripts/test-proxmox.sh
#
# FIRMWARE=uefi (board-qemu-q35), bios or limine (board-pc, from UEFI in the last). JIT=off, on or check, which must find
#   nothing wrong; without it there is no such line in M68K.CFG, and native code has to run. SETTINGS='...' more lines for M68K.CFG.
# KEEP=DIR for serial.log and screen.png: Workbench, the same picture every time. TIMEOUT= seconds.
#
# WHAT IT DOES TO THE VM: it is stopped, sata0 and every unused disk of it are DELETED, its firmware and boot order are changed, and it
# is left stopped with the image on it. The other disks are not touched. The image has your Kickstart and AmigaOS in it, and a
# copy stays on the storage UPLOAD (default local, which needs the content type "Import"); each run replaces it.
# DISKS= is where sata0 goes (default local-lvm). The VM needs a serial port and an EFI disk without Secure Boot keys:
#   tools/proxmox.py set serial0=socket machine=q35 efidisk0=local-lvm:1,efitype=4m,pre-enrolled-keys=0
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
FIRMWARE="${FIRMWARE:-uefi}" JIT="${JIT:-}" UPLOAD="${UPLOAD:-local}" DISKS="${DISKS:-local-lvm}" TIMEOUT="${TIMEOUT:-180}"
NAME=m68k-machine-test.raw PORT="$(python3 -c 'import socket; s = socket.create_server(("127.0.0.1", 0)); print(s.getsockname()[1])')" LIMINE='' bios=ovmf
case "$FIRMWARE" in
    uefi) ;;
    bios) bios=seabios ;;
    limine) LIMINE=yes ;;
    *) echo "error: no FIRMWARE=$FIRMWARE" >&2; exit 1 ;;
esac
export LIMINE
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-proxmox.XXXXXX")" SERIAL='' VNC='' STARTED=''
vm() { python3 tools/proxmox.py "$@"; }
finish() {
    [ -z "$SERIAL" ] || kill "$SERIAL" 2>/dev/null || true
    [ -z "$VNC" ] || kill "$VNC" 2>/dev/null || true
    [ -z "$STARTED" ] || vm stop || true
    [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/serial.log "$TMP"/screen.png "$KEEP/" 2>/dev/null || true; }
    rm -rf "$TMP" "$HOME/.cache/m68k-proxmox-vnc-$PORT"
}
trap finish EXIT
fail() { echo "FAIL: $1 ($FIRMWARE, jit = ${JIT:-default})" >&2; tail -4 "$TMP/serial.log" 2>/dev/null | cut -c1-160 >&2 || true; exit 1; }

{ grep -v '^#' vm/M68K-USB.CFG; printf '%s\n%b\n' "${JIT:+jit = $JIT}" "${SETTINGS:-}"; } >"$TMP/M68K.CFG"
OUT="$TMP/image.raw" CONFIG="$TMP/M68K.CFG" HDF="${HDF:-nondistribution/m68k-machine-cpubench.hdf}" \
    DRIVERS=nondistribution/DRIVERS.ROM KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" \
    scripts/build-usb-image.sh >/dev/null
vm upload "$TMP/image.raw" "$UPLOAD" import "$NAME"
rm "$TMP/image.raw"
[ "$(vm status)" = stopped ] || vm stop
! vm config | grep -q '^sata0 ' || vm set sata0=
vm config | sed -n 's/^\(unused[0-9]*\) .*/\1/p' | while read -r disk; do vm set "$disk="; done
vm set "sata0=$DISKS:0,import-from=$UPLOAD:import/$NAME" boot=order=sata0 bios=$bios

STARTED=yes
vm start
python3 tools/proxmox.py serial $((TIMEOUT + 90)) >"$TMP/serial.log" 2>&1 &
SERIAL=$!
says() { grep -qa "$1" "$TMP/serial.log"; }
END_AT=$((SECONDS + TIMEOUT))
stopped() { says "BOARD-PC: \(PANIC\|STOPPED\)\|\[PANIC\]\|CPU HALTED CLEANLY\|X64 Exception Type"; }
until says "CPUBENCH DONE"; do
    { kill -0 "$SERIAL" 2>/dev/null && [ $SECONDS -lt $END_AT ]; } || fail "not in time: CPUBench's end"
    ! stopped || fail "the board stopped"
    sleep 1
done
sleep 6 # to Workbench
python3 -u tools/proxmox.py vnc "$PORT" >"$TMP/vnc.log" 2>&1 &
VNC=$!
for _ in $(seq 20); do grep -q ", password " "$TMP/vnc.log" && break; sleep 1; done
VNC_PASSWORD="$(cat "$HOME/.cache/m68k-proxmox-vnc-$PORT")" \
    python3 tools/rfb_client.py screenshot "$TMP/screen.ppm" --to "127.0.0.1:$PORT" >/dev/null 2>&1 || fail "no picture"
python3 -I - "$TMP/screen.ppm" "$TMP/screen.png" <<'END' || fail "not Workbench on the screen"
import struct, sys, zlib
data = open(sys.argv[1], "rb").read()
_, size, _, pixels = data.split(b"\n", 3)
w, h = map(int, size.split())
rows = b"".join(b"\0" + pixels[y * w * 3 : (y + 1) * w * 3] for y in range(h))
chunk = lambda kind, body: struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
with open(sys.argv[2], "wb") as f:
    f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
# Its grey, and the blue of the window's frame.
colours = [pixels[i : i + 3] for i in range(0, len(pixels), 3)]
blue = colours.count(b"\x66\x88\xbb")
sys.exit(not (colours.count(b"\xaa\xaa\xaa") > w * h // 4 and blue > 2000))
END
[ "$JIT" != check ] || { says "NONE WRONG" && ! grep -a "checks and" "$TMP/serial.log" | grep -qv "NONE WRONG"; } || fail "a block that is wrong"
[ "$JIT" = off ] || says "jit: [0-9]* blocks, [1-9][0-9.]*% of the instructions were native code" || fail "no native code"
# The sums that CoreMark has with these parameters, however many iterations it chose (crcfinal depends on that). It says "validated" in some cases where it is not.
for sum in "seedcrc *: 0xe9f5" "crclist *: 0xe714" "crcmatrix *: 0x1fd7" "crcstate *: 0x8e3a"; do
    says "$sum" || fail "CoreMark has a wrong result: not $sum"
done
# A picture stays where it is when the machine behind it is dead.
frames() { grep -ca "progress: frame" "$TMP/serial.log" || true; }
before=$(frames)
for _ in $(seq 10); do [ "$(frames)" -gt $((before + 1)) ] && break; sleep 1; done
kill -0 "$SERIAL" 2>/dev/null || fail "the connection to the serial port ended"
[ "$(frames)" -gt $((before + 1)) ] || fail "the board stopped after CPUBench"
! stopped || fail "the board stopped after CPUBench"
score="$(tr -d '\r' <"$TMP/serial.log" | sed -n 's/.*CPUBENCH coremark //p' | tail -1)"
[[ "$score" == *[1-9]* ]] || fail "no result from CoreMark"
echo "ALL PASS: Proxmox, $FIRMWARE, jit = ${JIT:-default}, CoreMark $score in $(tr -d '\r' <"$TMP/serial.log" | sed -n 's/.*| Iterations  *: //p' | tail -1) iterations"
