#!/usr/bin/env bash
# Builds DRIVERS.ROM, one file with the 68k drivers that are known to start from the PCI
# bridge's board ROM (docs/boot-modules.md section 3), into the git-ignored nondistribution/:
#
#   CDs        ODFileSystem (Stefan Reinauer, BSD-2-Clause), first: a disk driver after it can mount one
#   FAT        fat95 (Torsten Jager, Jaroslav Pulchart, LGPL-2.1), likewise: USB and NVMe use it
#   disks      sata.device, virtioblk.device (AmigaPorts, MPL-2.0), nvme.device (rondoval, GPL-2.0)
#   network    virtionet.device, realteknet.device, intelgigabit.device (AmigaPorts, MPL-2.0)
#   input      ps2.resource (AmigaPorts, MPL-2.0, docs/ps2.md); it does nothing without ps2 = guest
#   USB        rondoval's Neptune and xhci.device (docs/usb.md), last, as it waits for its disks
#
#   scripts/build-driver-rom.sh [MORE-FILES...]
#
# On the EFI partition as \DRIVERS.ROM the UEFI board takes it by itself. Hosted runner:
# --boot-module DRIVERS.ROM.
#
# Each is its authors' release where there is one (ODFileSystem, fat95, sata.device, nvme.device, Neptune), and
# otherwise built, at the commit that this project has tested, by the scripts named below. NOTHING of them is in this repository. The file holds separate works under their own licences:
# DRIVERS-PROVENANCE.txt says which. Read those before giving the file to anyone.
# Not in it: drivers that Picasso96 and AHI load from the disk (virtiogfx.card, intelhd.audio).
#
# OUT= the file (default nondistribution/DRIVERS.ROM).
# SOURCES_DIR=DIR also puts the source of each there, and its licence, for giving the file to others
# (scripts/build-nightly-parts.sh).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

OUT="${OUT:-nondistribution/DRIVERS.ROM}"
export SOURCES_DIR="${SOURCES_DIR:-}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-driver-rom.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
command -v lha >/dev/null || { echo "error: lha not found" >&2; exit 1; }

# Without their own logs on the serial output.
DEBUG=0 OUT_DIR="$WORK/ports" scripts/build-amigaports-drivers.sh \
    virtioblk.device virtionet.device realteknet.device intelgigabit.device ps2.resource
OUT_DIR="$WORK/usb" scripts/build-usb.sh

fetch() { # url sha256 file
    curl -fsSL -o "$3" "$1"
    echo "$2  $3" | shasum -a 256 -c - >/dev/null || { echo "error: $1 is another file" >&2; exit 1; }
}
SATA_URL=https://github.com/AmigaPorts/sata.device/releases/download/1.0.0/sata.device.lha
fetch "$SATA_URL" 01d4520d9dc52fd5ee3919299878b306142208a3d6be2dd25bf149181ee53bdb "$WORK/sata.lha"
mkdir "$WORK/sata"
(cd "$WORK/sata" && lha xq ../sata.lha >/dev/null)
SATA="$WORK/sata/Devs/sata.device"
[ -s "$SATA" ] || { echo "error: no sata.device in its release" >&2; exit 1; }

STACK=emu68-drivers-2.4.2 STACK_SHA=313870030427aaea8bfe33bf71ae8c15ea86931ea35ae74a6b8b772e69eeb6a2
STACK_URL="https://github.com/rondoval/emu68-driver-stack/releases/download/v2.4.2/$STACK.lha"
fetch "$STACK_URL" "$STACK_SHA" "$WORK/stack.lha"
mkdir "$WORK/stack"
(cd "$WORK/stack" && lha xq ../stack.lha >/dev/null 2>&1) || true
NVME="$(find "$WORK/stack" -name nvme.device -type f)"
[ -s "$NVME" ] || { echo "error: not one nvme.device in $STACK.lha" >&2; exit 1; }

ODFS_URL="https://github.com/reinauer/ODFileSystem/releases/download/v1.0.0-rc2/ODFileSystem-rom"
ODFS_SHA=af47dde2f59ba2276d537da985a5c2c4953360aa7ffcd0baaba7b4c18efb80c1
fetch "$ODFS_URL" "$ODFS_SHA" "$WORK/ODFileSystem"

# The maintained fork of Aminet's disk/misc/fat95, whose 3.18 damages a volume on "MakeDir name/". Its
# ptable.library stays out: Neptune and nvme.device read the partition table themselves.
FAT_URL=https://github.com/pulchart/fat95/releases/download/v20261218/fat95.v20261218.lha
fetch "$FAT_URL" c989a2b47c32e7a6e4920d66601fa97a324571506e49ba150fbc83f61ed13cbe "$WORK/fat95.lha"
mkdir "$WORK/fat95"
(cd "$WORK/fat95" && lha xq ../fat95.lha >/dev/null)
FAT="$WORK/fat95/fat95/l/68020/fat95"
[ -s "$FAT" ] || { echo "error: no fat95 for the 68020 in its release" >&2; exit 1; }

if [ -n "$SOURCES_DIR" ]; then
    # shellcheck source=lib/sources.sh
    . scripts/lib/sources.sh
    mkdir "$WORK/src"
    get() { # repository tag [licence file]
        local dir="$WORK/src/${1##*/}-$2"
        git clone -q --depth 1 --branch "$2" --recurse-submodules --shallow-submodules "https://github.com/$1.git" "$dir"
        keep_source "$dir" "${1##*/}-$2" "${3:-}"
    }
    get reinauer/ODFileSystem v1.0.0-rc2
    get pulchart/fat95 v20261218
    get AmigaPorts/sata.device 1.0.0
    get rondoval/emu68-driver-stack v2.4.2 components/emu68-nvme-driver/LICENSE
    get rondoval/neptune-usb-stack v6.5
fi

usb=()
for f in neptune.library {hub,hubss,massstorage,bootmouse,bootkeyboard}.usbclass xhci.device usbromstart; do
    usb+=("$WORK/usb/boot/$f")
done
python3 tools/driver-rom.py pack "$OUT" "$WORK/ODFileSystem" "$FAT" "$SATA" "$WORK/ports/virtioblk.device" "$NVME" \
    "$WORK"/ports/{virtionet,realteknet,intelgigabit}.device "$WORK/ports/ps2.resource" "$@" "${usb[@]}"
{
    echo "$OUT, packed $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-driver-rom.sh"
    python3 tools/driver-rom.py list "$OUT"
    printf '\nODFileSystem: BSD-2-Clause, as released, from %s\n' "$ODFS_URL"
    printf 'fat95: LGPL-2.1, as released, from %s\n' "$FAT_URL"
    printf 'sata.device: MPL-2.0, as released, from %s\n' "$SATA_URL"
    printf 'nvme.device: GPL-2.0, as released, from %s\n\n' "$STACK_URL"
    cat "$WORK"/ports/*-PROVENANCE.txt "$WORK/usb/PROVENANCE.txt"
} >"${OUT%.*}-PROVENANCE.txt"
echo "built $OUT:"
python3 tools/driver-rom.py list "$OUT"
