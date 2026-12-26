#!/usr/bin/env bash
# M3 (docs/pcie-library.md section 14): Kickstart on the q35 board, the
# pcie.library from the pcibridge board ROM, and the UNMODIFIED AmigaPorts
# sata.device driving QEMU's real AHCI controller -- verified from both ends:
# SataProbe's serial verdict, and the image file afterwards (the host checks
# that the guest's writes landed and nothing else changed).
#
# Needs licensed media and tools CI does not have, so it is run by hand:
#   a Kickstart ROM ($KICKSTART_ROM, default nondistribution/A1200.47.115.rom),
#   nondistribution/m68k-machine.hdf (amibake), xdftool, QEMU + OVMF, and the
#   AmigaDev GCC. Builds what it needs; fails loudly if anything is missing.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
[ -f "$ROM" ] || { echo "error: Kickstart ROM $ROM not found" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-sata.XXXXXX")"
trap 'rm -rf "$TMP"; pkill -f "qemu-system-.*$TMP" 2>/dev/null || true' EXIT

[ -f nondistribution/emu68/sata.device ] || ./scripts/build-amigaports-drivers.sh sata.device
./scripts/build-sataprobe.sh
./scripts/patch-sataprobe-hdf.sh nondistribution/m68k-machine.hdf "$TMP/boot.hdf" >/dev/null
python3 -I scripts/make-sata-test-img.py make "$TMP/sata.img"

LOG="$TMP/serial.log"
SATA_IMG="$TMP/sata.img" KICKSTART_ROM="$ROM" BUILD_PROFILE=release \
    ./scripts/run-qemu-q35.sh \
    -drive "file=$TMP/boot.hdf,if=none,id=boot,format=raw,snapshot=on" \
    -device virtio-blk-pci,drive=boot >"$LOG" 2>&1 &
QPID=$!
./scripts/ci-grep-serial.sh "SATAPROBE result" "$LOG" 900 "$QPID" || true
pkill -P "$QPID" 2>/dev/null || true; kill "$QPID" 2>/dev/null || true
pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
sleep 1

awk '!s[$0]++' "$LOG" | grep -E "==> launching|SATAPROBE|\[sata\]" | sed 's/GUEST | //' | cut -c1-150
grep -q "SATAPROBE result: ALL PASS" "$LOG" || { echo "FAIL: SataProbe did not report ALL PASS" >&2; exit 1; }
grep -q "pcie.rom: board ROM loader: library started" "$LOG" || { echo "FAIL: pcie.library did not come from the board ROM" >&2; exit 1; }
python3 -I scripts/make-sata-test-img.py verify "$TMP/sata.img"
# The driver asks for MSI first, and a PC delivers it (section 14.4). ARM has INTx.
if [ "${ARCH:-x86_64}" = x86_64 ]; then
    COUNT="$(grep -aoE '[0-9]+ MSI or MSI-X interrupt' "$LOG" | tail -1 || true)"
    [ -n "$COUNT" ] || { echo "FAIL: the controller did not interrupt by MSI" >&2; exit 1; }
    echo "ok: $COUNT(s) from the controllers"
fi
echo "ALL PASS: real sata.device + pcie.library, on real AHCI, verified in the image"
