#!/usr/bin/env bash
# TCP/IP on the PC board, end to end (docs/pcie-library.md section 14.6): Kickstart
# on q35 (ARCH=aarch64: on virt), PrismNet's released binaries over Emu68's unmodified
# virtionet.device on QEMU's virtio-net card. It gets its address by DHCP, pings,
# downloads a file whose checksum must be right, and uploads to a sink that counts.
# The guest's own output is read back from its disk.
#
# Needs what test-q35-virtionet.sh needs, plus a PrismNet release unpacked in
# nondistribution/prismnet/PrismNet ($PRISMNET), from
# https://github.com/lainejones/PrismNet/releases. Run by hand.
#
# CARDS=old: take every card for one from before PCI 2.3. It then interrupts by the
# PC's own lines, not by message (docs/pcie-library.md section 14.7). x86 only.
# LIBRARY=prometheus: over prometheus.library and our own virtionet.device instead
# (docs/pci-library.md section 2a).
# LIBRARY=openpci: a driver from the time, openpci_8139.device of 2005, with its
# openpci.library over our prometheus.library, on QEMU's RTL8139 (section 2b there).
# CARD=rtl8139: AmigaPorts' realteknet.device on QEMU's RTL8139 (docs/realtek-network.md), and
# CARD=e1000, e1000e or igb: their intelgigabit.device (docs/intel-network.md), over pcie.library. DRIVER_FILE= another build of it.
# BEHIND=bridge: the card is where a PC has its PCI slots, behind a PCI bridge that is
# behind a root port, and the boot disk behind another root port (docs/pcie-library.md
# section 14.3).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
[ -f "$ROM" ] || { echo "error: Kickstart ROM $ROM not found" >&2; exit 1; }
HTTP_PORT="${HTTP_PORT:-27161}" SINK_PORT="${SINK_PORT:-27162}" UPLOAD_KB=512

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-prismnet.XXXXXX")"
PEER=
trap '[ -z "$PEER" ] || kill "$PEER" 2>/dev/null || true; pkill -f "qemu-system-.*$TMP" 2>/dev/null || true; rm -rf "$TMP"' EXIT

head -c 1500000 /dev/urandom >"$TMP/data.bin"
SUM="$(python3 -I -c 'import hashlib,sys; print(hashlib.md5(open(sys.argv[1],"rb").read()).hexdigest())' "$TMP/data.bin")"
cat >"$TMP/lines" <<EOF
FailAt 31
C:PrismNet START >SYS:net.log
C:PrismNet STATUS >>SYS:net.log
C:ping 10.0.2.2 COUNT=3 >>SYS:net.log
C:wget -O RAM:data.bin http://10.0.2.2:$HTTP_PORT/data.bin >>SYS:net.log
C:MD5Sum RAM:data.bin >>SYS:net.log
C:httpbench 10.0.2.2 PORT=$HTTP_PORT PATH=/data.bin COUNT=3 CONNECTS=20 UPLOAD=$UPLOAD_KB SINKPORT=$SINK_PORT >>SYS:net.log
C:PrismNet LOG >>SYS:net.log
C:PrismNet STATUS >>SYS:net.log
C:wget -q -O RAM:done http://10.0.2.2:$HTTP_PORT/done >>SYS:net.log
FailAt 10
EOF
CARD="${CARD:-}" CARD_DRIVER=
case "$CARD" in
    "") ;;
    rtl8139) CARD_DRIVER=realteknet.device ;;
    e1000 | e1000e | igb) CARD_DRIVER=intelgigabit.device ;;
    *) echo "error: CARD is rtl8139, e1000, e1000e, igb or not set" >&2; exit 1 ;;
esac
if [ -n "$CARD" ]; then
    [ "${LIBRARY:-pcie}" = pcie ] || { echo "error: CARD= goes with LIBRARY=pcie" >&2; exit 1; }
    export DRIVER_FILE="${DRIVER_FILE:-$PWD/nondistribution/emu68/$CARD_DRIVER}"
fi
./scripts/patch-prismnet-hdf.sh "${PRISMNET:-nondistribution/prismnet/PrismNet}" "$TMP/boot.hdf" "$TMP/lines" >/dev/null

: >"$TMP/peer.log"
python3 -I scripts/net-http-peer.py "$HTTP_PORT" "$SINK_PORT" "$TMP/data.bin" "$TMP/peer.log" &
PEER=$!
for _ in $(seq 50); do
    grep -q "^ready" "$TMP/peer.log" && break
    kill -0 "$PEER" 2>/dev/null || break
    sleep 0.1
done
grep -q "^ready" "$TMP/peer.log" || { echo "FAIL: net-http-peer.py did not start (ports $HTTP_PORT and $SINK_PORT)" >&2; exit 1; }

LOG="${SERIAL_LOG:-$TMP/serial.log}"
cp vm/M68K.CFG "$TMP/M68K.CFG"
KIND="MSI or MSI-X"
export LIBRARY="${LIBRARY:-pcie}" # patch-prismnet-hdf.sh checked it, or its default
DRIVER=virtionet.device ON="$LIBRARY.library" CARD_NAME=virtio-net PCI="$LIBRARY"
NIC=virtio-net-pci,netdev=net,disable-legacy=on,romfile=
if [ "$LIBRARY" = openpci ]; then
    DRIVER=openpci_8139.device ON="openpci.library on prometheus.library" CARD_NAME=RTL8139 PCI=prometheus
    NIC=rtl8139,netdev=net,romfile=
fi
if [ -n "$CARD" ]; then
    DRIVER="$CARD_DRIVER" CARD_NAME="$CARD"
    NIC="$CARD,netdev=net,romfile="
    case "$CARD:${CARDS:-}" in rtl8139: | e1000:) KIND= ;; esac # they have INTx alone
fi
echo "pci = $PCI" >>"$TMP/M68K.CFG"
BRIDGES=() BOOT=virtio-blk-pci,drive=boot
if [ "${BEHIND:-}" = bridge ]; then
    BRIDGES=(-device pcie-root-port,id=port1,chassis=1 -device pcie-pci-bridge,id=slots,bus=port1
        -device pcie-root-port,id=port2,chassis=2)
    NIC="$NIC,bus=slots,addr=3" BOOT="$BOOT,bus=port2"
fi
if [ "${CARDS:-}" = old ]; then
    echo "interrupts = lines" >>"$TMP/M68K.CFG"
    KIND="older cards'"
elif [ "$LIBRARY" != pcie ]; then
    KIND= # INTx, polled: the board has no count of those
fi
M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release E1000E=no \
    ./scripts/run-qemu-q35.sh \
    -drive "file=$TMP/boot.hdf,if=none,id=boot,format=raw" \
    ${BRIDGES[@]+"${BRIDGES[@]}"} -device "$BOOT" \
    -netdev user,id=net -device "$NIC" \
    ${QEMU_EXTRA:-} >"$LOG" 2>&1 &
QPID=$!
DONE=
for _ in $(seq "${TIMEOUT:-400}"); do
    grep -q "^get /done" "$TMP/peer.log" && { DONE=1; break; }
    kill -0 "$QPID" 2>/dev/null || break
    kill -0 "$PEER" 2>/dev/null || { echo "FAIL: net-http-peer.py ended early" >&2; exit 1; }
    sleep 1
done
sleep 5 # the file system writes back
kill "$QPID" 2>/dev/null || true
wait "$QPID" 2>/dev/null || true

fail() { echo "FAIL: $1" >&2; exit 1; }
"$XDFTOOL" -r "$TMP/boot.hdf" read net.log "$TMP/net.log" >/dev/null 2>&1 || { tail -5 "$LOG" >&2; fail "no net.log on the guest's disk; the end of the serial log is above"; }
echo "--- the guest"; cat "$TMP/net.log"; echo "--- this side"; cat "$TMP/peer.log"
[ -n "$DONE" ] || fail "the guest did not get to its last request"
grep -q "^3 packets transmitted, 3 packets received" "$TMP/net.log" || fail "not every ping was answered"
grep -qi "$SUM" "$TMP/net.log" || fail "the downloaded file's checksum is not $SUM"
grep -q "^sink $((UPLOAD_KB * 1024))\$" "$TMP/peer.log" || fail "the upload did not arrive whole"
if [ "$PCI" = prometheus ]; then
    grep -qa "prometheus.library: a real host" "$LOG" || fail "prometheus.library did not see a real host"
fi
if [ "${ARCH:-x86_64}" = x86_64 ] && [ -n "$KIND" ]; then
    COUNT="$(grep -aoE "[0-9]+ $KIND interrupt" "$LOG" | tail -1 || true)"
    [ -n "$COUNT" ] || fail "the card sent no interrupts of the expected kind ($KIND)"
    echo "$COUNT(s) from the card"
fi
echo "ALL PASS: PrismNet over $DRIVER and $ON, on QEMU's $CARD_NAME"
