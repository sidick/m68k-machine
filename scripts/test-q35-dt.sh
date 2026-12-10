#!/usr/bin/env bash
# Issue #19: Kickstart on the q35 board gets its devicetree.resource from the
# dtboard board ROM, with the tree generated from the live map (RAM, CPU, and
# /pci beside the real-ECAM pcibridge). DTProbe checks the tree against
# exec/expansion/bridge-register oracles. Run by hand: needs licensed media.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
[ -f "$ROM" ] || { echo "error: Kickstart ROM $ROM not found" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-dt.XXXXXX")"
trap 'rm -rf "$TMP"; pkill -f "qemu-system-.*$TMP" 2>/dev/null || true' EXIT

./scripts/patch-dtprobe-hdf.sh nondistribution/m68k-machine.hdf "$TMP/boot.hdf" >/dev/null

LOG="$TMP/serial.log"
KICKSTART_ROM="$ROM" BUILD_PROFILE=release \
    ./scripts/run-qemu-q35.sh \
    -drive "file=$TMP/boot.hdf,if=none,id=boot,format=raw,snapshot=on" \
    -device virtio-blk-pci,drive=boot >"$LOG" 2>&1 &
QPID=$!
./scripts/ci-grep-serial.sh "DTPROBE result" "$LOG" 900 "$QPID" || true
pkill -P "$QPID" 2>/dev/null || true; kill "$QPID" 2>/dev/null || true
pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
sleep 1

awk '!s[$0]++' "$LOG" | grep -E "==> launching|DTPROBE|dtboard|devicetree" | sed 's/GUEST | //' | cut -c1-150
grep -q "DTPROBE result: ALL PASS" "$LOG" || { echo "FAIL: DTProbe did not report ALL PASS" >&2; exit 1; }
echo "ALL PASS: devicetree.resource on the q35 board, generated from the live map"
