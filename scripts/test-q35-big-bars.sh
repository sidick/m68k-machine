#!/usr/bin/env bash
# PCI memory that no slice of the bridge's aperture can take (docs/pcibridge-protocol.md section 5c):
# a VGA with 256 MB below 4 GiB, and an NVMe controller with 1 GB of memory above. PCIEProbe writes to both ends of
# each from the Amiga and reads it back, and QEMU's monitor shows the same bytes from the PC's side.
# Then memory is flushed, and the library has to be there still.
#
#   scripts/test-q35-big-bars.sh
#
# ARCH=aarch64 [ACCEL=hvf] for the ARM board. KEEP=DIR for the log. TIMEOUT= seconds.
# Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
SRC=nondistribution/m68k-machine.hdf
for f in "$ROM" "$SRC"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-big-bars.XXXXXX")"
SOCKET="/tmp/${TMP##*/}.qmp" QPID= LOG="$TMP/serial.log"
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$KEEP/" || true; }; rm -rf "$TMP" "$SOCKET"' EXIT

HDF="$TMP/boot.hdf"
cp "$SRC" "$HDF"
printf 'C:PCIEProbe MEMORY\nAvail FLUSH\nC:PCIEProbe MEMORY\n' >"$TMP/user"
if "$XDFTOOL" -r "$HDF" read S/User-Startup "$TMP/old" >/dev/null 2>&1; then
    cat "$TMP/user" >>"$TMP/old"
    mv "$TMP/old" "$TMP/user"
    "$XDFTOOL" "$HDF" delete S/User-Startup >/dev/null
fi
"$XDFTOOL" "$HDF" write "$TMP/user" S/User-Startup + write m68k/pcie-library/PCIEProbe C/PCIEProbe ||
    { echo "error: the test's files could not be put on the image" >&2; exit 1; }
{ cat vm/M68K.CFG; echo "drivers = no"; } >"$TMP/M68K.CFG"

M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh -device secondary-vga,vgamem_mb=256 \
        -device nvme,serial=big,cmb_size_mb=1024,legacy-cmb=on \
        -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
        -qmp "unix:$SOCKET,server=on,wait=off" >"$LOG" 2>&1 &
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    tr -d '\r' <"$LOG" | grep -a "BAR\|PCIEPROBE\|direct" | tail -25 | cut -c1-170 >&2
    tail -3 "$LOG" | cut -c1-160 >&2
    exit 1
}
END_AT=$((SECONDS + ${TIMEOUT:-400}))
until [ "$(tr -d '\r' <"$LOG" | LC_ALL=C uniq | grep -ac "PCIEPROBE memory: done")" -ge 2 ]; do
    kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before the probe did"
    [ $SECONDS -lt $END_AT ] || fail "not in time"
    sleep 0.5
done
tr -d '\r' <"$LOG" | grep -a "PCIEPROBE memory: .* BAR\|is at \$" | cut -c1-170
[ "$(tr -d '\r' <"$LOG" | LC_ALL=C uniq | grep -ac "PCIEPROBE memory: done, 2 BAR(s), all pass")" = 2 ] || fail "the probe"

# Where each is on the PC's side comes from the library's line, and what is there from QEMU.
at() { # device, size
    tr -d '\r' <"$LOG" | sed -n "s/.*BAR[0-9] (PCI \\\$\\([0-9a-fA-F:]*\\) size \\\$$1) is at.*/\\1/p" | tail -1 | tr -d ':'
}
for size in 10000000 40000000; do
    pci="$(at "$size")"
    [ -n "$pci" ] || fail "no BAR of $size bytes was mapped outside the aperture"
    for end in "$((16#$pci)) 41 6d 69 67 00 5a" "$((16#$pci + 16#$size - 4)) 61 20 4d 34"; do
        # shellcheck disable=SC2086
        set -- $end
        addr="$(printf '%#x' "$1")"; shift
        got="$(python3 tools/qmp.py "$SOCKET" "json:{\"execute\":\"human-monitor-command\",\"arguments\":{\"command-line\":\"xp /$#xb $addr\"}}")"
        want=; for b in "$@"; do want="$want 0x$b"; done
        case "$got" in *"$want"*) echo "PC's side: $addr:$want" ;; *) fail "PC's side: $addr has $got, not$want" ;; esac
    done
done
[ "$((16#$(at 40000000)))" -ge "$((1 << 32))" ] || fail "the 1 GB are not above 4 GiB, so that was not tried"
echo "ALL PASS: large BARs"
