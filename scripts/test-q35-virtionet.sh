#!/usr/bin/env bash
# Message interrupts on the PC board, end to end (docs/pcie-library.md section
# 8.5): Kickstart on q35, pcie.library from the pcibridge board ROM, and Emu68's
# UNMODIFIED virtionet.device on QEMU's own virtio-net card. VNetTest sends a
# frame, a small peer on this machine answers it, and the board must have seen
# the card's MSI-X interrupts.
#
# Interactive mode, as only that shares the bus with firmware's drivers.
#
# Needs licensed media and tools CI does not have, so it is run by hand:
#   a Kickstart ROM ($KICKSTART_ROM, default nondistribution/A1200.47.115.rom),
#   nondistribution/m68k-machine.hdf (amibake), nondistribution/emu68/virtionet.device
#   (scripts/build-amigaports-drivers.sh), xdftool, QEMU 7.2 or later, and OVMF.
#
# CARDS=old: take every card for one from before PCI 2.3. It then interrupts by the
# PC's own lines, not by message (docs/pcie-library.md section 14.7). x86 only.
#
# LIBRARY=prometheus: the same with prometheus.library, from the disk, and our own
# virtionet.device, which is written to it (docs/pci-library.md section 2a). That library
# knows no messages.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
[ -f "$ROM" ] || { echo "error: Kickstart ROM $ROM not found" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-virtionet.XXXXXX")"
PEER=
trap '[ -z "$PEER" ] || kill "$PEER" 2>/dev/null || true; pkill -f "qemu-system-.*$TMP" 2>/dev/null || true; rm -rf "$TMP"' EXIT

LIBRARY="${LIBRARY:-pcie}"
case "$LIBRARY" in
    pcie) DRIVER="Emu68's" ; ./scripts/patch-emu68-virtionet-hdf.sh --rom nondistribution/m68k-machine.hdf "$TMP/boot.hdf" >/dev/null ;;
    prometheus) DRIVER="our" ; ./scripts/patch-virtionet-hdf.sh nondistribution/m68k-machine.hdf "$TMP/boot.hdf" >/dev/null ;;
    *) echo "error: LIBRARY is pcie or prometheus" >&2; exit 1 ;;
esac

GUEST_PORT="${GUEST_PORT:-27151}" PEER_PORT="${PEER_PORT:-27152}"
python3 -I scripts/net-reply-peer.py "$PEER_PORT" "$GUEST_PORT" "$TMP/peer.log" &
PEER=$!

LOG="${SERIAL_LOG:-$TMP/serial.log}"
cp vm/M68K.CFG "$TMP/M68K.CFG"
KIND="MSI or MSI-X"
echo "pci = $LIBRARY" >>"$TMP/M68K.CFG"
if [ "${CARDS:-}" = old ]; then
    echo "interrupts = lines" >>"$TMP/M68K.CFG"
    KIND="older cards'"
elif [ "$LIBRARY" = prometheus ]; then
    KIND= # INTx, polled: the board has no count of those
fi
M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release \
    ./scripts/run-qemu-q35.sh \
    -drive "file=$TMP/boot.hdf,if=none,id=boot,format=raw,snapshot=on" \
    -device virtio-blk-pci,drive=boot \
    -netdev "dgram,id=net,local.type=inet,local.host=127.0.0.1,local.port=$GUEST_PORT,remote.type=inet,remote.host=127.0.0.1,remote.port=$PEER_PORT" \
    -device virtio-net-pci,netdev=net,disable-legacy=on,romfile= >"$LOG" 2>&1 &
QPID=$!
# Wait for the text $1, at most $2 seconds. Not ci-grep-serial.sh, which ends QEMU as
# soon as it has seen it.
wait_for() {
    for _ in $(seq "$2"); do
        grep -qaF "$1" "$LOG" && return 0
        kill -0 "$QPID" 2>/dev/null || return 1
        sleep 1
    done
    return 1
}
if wait_for "VNETTEST result" 600 && [ "${ARCH:-x86_64}" = x86_64 ] && [ -n "$KIND" ]; then
    # The next progress line counts the interrupts.
    wait_for "$KIND interrupt(s)" 20 || true
fi
kill "$QPID" 2>/dev/null || true
pkill -f "qemu-system-.*$TMP" 2>/dev/null || true

awk '!s[$0]++' "$LOG" | grep -aE "VNETTEST|VNETDEV|prometheus.library|IRQ SELFTEST|no MSI|older card|takes MSI|1af4:1041" | sed 's/GUEST | //' | cut -c1-150 || true
fail() { echo "FAIL: $1" >&2; exit 1; }
grep -qa "VNETTEST result" "$LOG" || { tail -5 "$LOG" >&2; fail "VNetTest gave no result; the end of the log is above"; }
grep -qa "VNETTEST result: ALL PASS" "$LOG" || fail "VNetTest did not report ALL PASS"
grep -qa "M68KVNET-RX-REPLY-0001" "$LOG" || fail "the peer's answer did not reach the guest"
grep -q "^frame ffffffffffff.*88b5" "$TMP/peer.log" || fail "the guest's frame did not reach the peer"
if [ "$LIBRARY" = prometheus ]; then
    grep -qa "prometheus.library: a real host" "$LOG" || fail "prometheus.library did not see a real host"
    grep -qa "isr: first queue interrupt observed" "$LOG" || fail "the driver's interrupt server was never called"
fi
if [ "${ARCH:-x86_64}" = x86_64 ] && [ -n "$KIND" ]; then
    COUNT="$(grep -aoE "[0-9]+ $KIND interrupt" "$LOG" | tail -1 || true)"
    [ -n "$COUNT" ] || fail "the card sent no interrupts of the expected kind ($KIND)"
    echo "$COUNT(s) from the card"
fi
echo "ALL PASS: $DRIVER virtionet.device + $LIBRARY.library, on QEMU's virtio-net"
