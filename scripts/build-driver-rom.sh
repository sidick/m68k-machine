#!/usr/bin/env bash
# Builds DRIVERS.ROM, one file with the 68k drivers that are known to start from the PCI
# bridge's board ROM (docs/boot-modules.md section 3), into the git-ignored nondistribution/:
#
#   disks      sata.device, virtioblk.device (AmigaPorts, MPL-2.0), nvme.device (rondoval, GPL-2.0)
#   network    virtionet.device, realteknet.device, intelgigabit.device (AmigaPorts, MPL-2.0)
#   input      ps2.resource (ours, MPL-2.0, docs/ps2.md): not published yet, so only if its repository is
#              in PS2_FROM (default: beside this one). It does nothing without ps2 = guest
#   USB        rondoval's Neptune and xhci.device (docs/usb.md), last, as it waits for its disks
#
#   scripts/build-driver-rom.sh [MORE-FILES...]
#
# On the EFI partition as \DRIVERS.ROM the UEFI board takes it by itself. Hosted runner:
# --boot-module DRIVERS.ROM.
#
# Each is built, or fetched, at the commit that this project has tested, by the scripts named
# below. NOTHING of them is in this repository. The file holds separate works under their own licences:
# DRIVERS-PROVENANCE.txt says which. Read those before giving the file to anyone.
# Not in it: drivers that Picasso96 and AHI load from the disk (virtiogfx.card, intelhd.audio).
#
# OUT= the file (default nondistribution/DRIVERS.ROM).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

OUT="${OUT:-nondistribution/DRIVERS.ROM}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-driver-rom.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
command -v lha >/dev/null || { echo "error: lha not found" >&2; exit 1; }

# Without their own logs on the serial output.
DEBUG=0 OUT_DIR="$WORK/ports" scripts/build-amigaports-drivers.sh \
    sata.device virtioblk.device virtionet.device realteknet.device intelgigabit.device
PS2_FROM="${PS2_FROM:-$(cd .. && pwd)}" ps2=()
if [ -d "$PS2_FROM/ps2.resource/.git" ]; then
    DEBUG=0 OUT_DIR="$WORK/ports" FROM="$PS2_FROM" scripts/build-amigaports-drivers.sh ps2.resource@main
    ps2=("$WORK/ports/ps2.resource")
else
    echo "NOT in the set: ps2.resource, as $PS2_FROM/ps2.resource is not there" >&2
fi
OUT_DIR="$WORK/usb" scripts/build-usb.sh

STACK=emu68-drivers-2.4.2 STACK_SHA=313870030427aaea8bfe33bf71ae8c15ea86931ea35ae74a6b8b772e69eeb6a2
STACK_URL="https://github.com/rondoval/emu68-driver-stack/releases/download/v2.4.2/$STACK.lha"
curl -fsSL -o "$WORK/stack.lha" "$STACK_URL"
echo "$STACK_SHA  $WORK/stack.lha" | shasum -a 256 -c - >/dev/null || { echo "error: $STACK.lha is another file" >&2; exit 1; }
mkdir "$WORK/stack"
(cd "$WORK/stack" && lha xq ../stack.lha >/dev/null 2>&1) || true
NVME="$(find "$WORK/stack" -name nvme.device -type f)"
[ -s "$NVME" ] || { echo "error: not one nvme.device in $STACK.lha" >&2; exit 1; }

usb=()
for f in neptune.library {hub,hubss,massstorage,bootmouse,bootkeyboard}.usbclass xhci.device usbromstart; do
    usb+=("$WORK/usb/boot/$f")
done
python3 tools/driver-rom.py pack "$OUT" "$WORK"/ports/{sata,virtioblk}.device "$NVME" \
    "$WORK"/ports/{virtionet,realteknet,intelgigabit}.device ${ps2[@]+"${ps2[@]}"} "$@" "${usb[@]}"
{
    echo "$OUT, packed $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-driver-rom.sh"
    python3 tools/driver-rom.py list "$OUT"
    printf '\nnvme.device: GPL-2.0, as released, from %s\n\n' "$STACK_URL"
    tail -n +1 "$WORK"/ports/*-PROVENANCE.txt "$WORK/usb/PROVENANCE.txt"
} >"${OUT%.*}-PROVENANCE.txt"
echo "built $OUT:"
python3 tools/driver-rom.py list "$OUT"
