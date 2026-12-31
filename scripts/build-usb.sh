#!/usr/bin/env bash
# Gets a USB stack for the Amiga side (docs/usb.md), into the git-ignored nondistribution/usb/, and the NVMe
# driver, which shares its author's code and so three of the changes:
#
#   xhci.device   AmigaPorts' PC branch of rondoval's driver (GPL), built here
#   nvme.device   rondoval's driver (GPL), at the commit of emu68-driver-stack 2.4.2, built here
#   Neptune/      rondoval's USB stack (derived from Poseidon), its release as it is
#   boot/         those files of both that a module = line starts before DOS
#   UsbTest       this project's own test program (m68k/usb/usbtest.c)
#
#   scripts/build-usb.sh
#
# THE DRIVERS ARE CHANGED, in four places, as they were written for a Raspberry Pi. Nothing from their
# trees is copied into this repository; the changes are made to the clone:
#   - emu68-common's timing.h reads the Pi's timer at a fixed address. m68k/usb/timing.h takes
#     its place, over timer.device. With an MMU in use, as AROS does, that read is a crash.
#   - xhci.device does not start without gic400.library, which only the Pi's own USB port needs.
#   - Their tasks' arguments go where AROS leaves them too (docs/usb.md section 3).
#   - Their DMA memory is taken from exec in a way that AROS notices (the same section).
# The result is a separate GPL work that is only *run* (CLAUDE.md licensing firewall).
#
# SINK=serial makes a driver with its debug output on exec's raw serial output, and takes the
# Neptune that does the same.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${OUT_DIR:-$REPO_ROOT/nondistribution/usb}" SINK="${SINK:-off}"
CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
TOOLCHAIN="$(cd "$(dirname "$CC")/.." && pwd)"
SFDC="${SFDC:-$TOOLCHAIN/bin/sfdc}"
for tool in "$CC" "$SFDC" cmake git curl lha python3; do
    command -v "$tool" >/dev/null || { echo "error: $tool not found" >&2; exit 1; }
done
case "$SINK" in
    off) NEPTUNE=Neptune-6.5-040 SHA=7aa7b423ca25008b02d81e9008a348ca45f2343dc7ccf4e1a170a3f08146dfb5 ;;
    serial) NEPTUNE=Neptune-6.5-040-serial SHA=31438d53caf88810ac5548d8641ce5d14c2f1d5ab2cbd98e08aab27ffed394f2 ;;
    *) echo "error: SINK is off or serial" >&2; exit 1 ;;
esac

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-usb.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

clone() { # address commit directory
    git clone -q "$1" "$WORK/$3"
    git -C "$WORK/$3" checkout -q "$2"
}
XHCI=ea7ddeea4404c2c13070cc17a44ff8e0030aa761
# The rest at the commits of rondoval's emu68-driver-stack that x86ume-tools builds it with.
clone https://github.com/AmigaPorts/xhci.device.git "$XHCI" xhci
NVME=21fba4ef4e81ab83f31e5d94c8d6a62f7f9a61b9
clone https://github.com/rondoval/emu68-nvme-driver.git "$NVME" nvme
git -C "$WORK/nvme" submodule --quiet update --init --recursive
clone https://github.com/rondoval/emu68-common.git 1a56d2cef49564dc2a3e9dbfa968c1d3c38669cc common
clone https://github.com/rondoval/emu68-gic400-library.git 052507b94ec6d784ccd250712ccc18cb5e6b2519 gic400
clone https://github.com/rondoval/emu68-pcie-library.git 1cf0e6687831674cfc6e049af8869208a1e0543c pcie
clone https://github.com/AmigaPorts/devicetree.resource.git 064095a749f72df8fa5165670a7ed16911a566c7 devicetree
clone https://github.com/michalsc/mailbox.resource.git 666a55fb196a80597d8a85f93dba1365b9d09150 mailbox

GEN="$WORK/gen"
mkdir -p "$GEN/proto" "$GEN/inline" "$GEN/clib"
for name in devicetree mailbox; do
    for mode in "proto:proto/$name.h" "macros:inline/$name.h" "clib:clib/${name}_protos.h"; do
        "$SFDC" --target=m68k-amigaos --mode="${mode%%:*}" -q -o "$GEN/${mode#*:}" "$WORK/$name/sfd/${name}_lib.sfd"
    done
done

cp "$REPO_ROOT/m68k/usb/timing.h" "$WORK/common/include/timing.h"
python3 - "$WORK/xhci/xhci.device/src/device.c" <<'PY'
import re
import sys

path = sys.argv[1]
text = open(path).read()
# The library is still opened, for a Pi; without it the open goes on.
text, first = re.subn(r"(if \(base->gic400Base == NULL\)\s*\{\s*Kprintf\([^;]*;)\s*"
                      r"xhci_close_libraries\(base\);\s*return -1;", r"\1", text)
text, second = re.subn(r"utilityBase != NULL && base->gic400Base != NULL", "utilityBase != NULL", text)
if (first, second) != (1, 1):
    sys.exit(f"error: device.c is not as expected ({first}, {second})")
open(path, "w").write(text)
PY
# AROS since autumn 2026 rounds a new task's stack pointer down to 8 bytes, so arguments put on the stack have to
# end on such an address, or the task reads others.
python3 - "$WORK/common/src/driver_task.c" <<'PY'
import sys

path = sys.argv[1]
text = open(path).read()
old = "ULONG *sp = (ULONG *)task->tc_SPUpper;"
if text.count(old) != 1:
    sys.exit("error: driver_task.c is not as expected")
open(path, "w").write(text.replace(old, "ULONG *sp = (ULONG *)((ULONG)task->tc_SPUpper & ~7UL); /* two arguments */"))
PY
# AROS remembers places in its list of free memory, to search from. Allocate() on one of exec's own headers, as
# emu68-common does for its DMA memory, can take such a place away unnoticed, and AROS then follows what the driver writes
# there as if it were the list. AllocAbs() and FreeMem() make it forget the place.
python3 - "$WORK/common/src/dma_mem.c" <<'PY'
import re
import sys

path = sys.argv[1]
text = open(path).read()
text, taken = re.subn(
    r"arena = Allocate\(mh, arena_size\);",
    "for (struct MemChunk *mc = mh->mh_First; mc; mc = mc->mc_Next)\n"
    "\t\t\tif (mc->mc_Bytes >= arena_size)\n"
    "\t\t\t{\n"
    "\t\t\t\tarena = AllocAbs(arena_size, mc);\n"
    "\t\t\t\tbreak;\n"
    "\t\t\t}", text)
text, given = re.subn(r"Deallocate\((?:pud->)?src, ((?:pud->)?arena), ((?:pud->)?arena_size)\);", r"FreeMem(\1, \2);", text)
if (taken, given) != (1, 3):
    sys.exit(f"error: dma_mem.c is not as expected ({taken}, {given})")
open(path, "w").write(text)
PY

# With the changes in them. Of the two repositories that name no licence only the interface goes along, as generated.
# shellcheck source=lib/sources.sh
. "$REPO_ROOT/scripts/lib/sources.sh"
for name in xhci common gic400 pcie; do keep_source "$WORK/$name" "xhci.device-build-$name"; done
keep_source "$WORK/nvme" nvme.device-build-nvme
keep_source "$GEN" xhci.device-build-gen none

component() { # name
    cmake -S "$WORK/$1" -B "$WORK/$1.build" \
        -DCMAKE_TOOLCHAIN_FILE="$WORK/common/cmake/toolchain.cmake" -DTOOLCHAIN_PATH="$TOOLCHAIN" \
        -DM68K_CPU=68040 -DM68K_FPU=hard -DM68K_CRT=nix20 -DTOOLCHAIN_CFLAGS="-I$GEN" \
        -DCMAKE_INSTALL_PREFIX="$WORK/sdk" -DCMAKE_PREFIX_PATH="$WORK/sdk" \
        -DEMU68_FORCE_LVO_CACHE_OPS=ON -DEMU68_DEBUG_BACKEND="$SINK" -DEMU68_TIER=debug \
        -DEMU68_LTO=ON >"$WORK/$1.log" 2>&1 &&
        PATH="$TOOLCHAIN/bin:$PATH" cmake --build "$WORK/$1.build" --target install -j8 >>"$WORK/$1.log" 2>&1 ||
        { tail -30 "$WORK/$1.log" >&2; echo "error: $1 did not build" >&2; exit 1; }
}
for name in common gic400 pcie xhci nvme; do component "$name"; done
DEVICE="$WORK/sdk/DEVS/USBHardware/xhci.device"
NVME_DEVICE="$(find "$WORK/sdk" -name nvme.device -type f)"
for f in "$DEVICE" "$NVME_DEVICE"; do
    [ "$(od -An -t x1 -N 4 "$f" | tr -d ' \n')" = 000003f3 ] || { echo "error: $f: no hunk executable" >&2; exit 1; }
    # The Pi's timer, which would be read as 0 here and never move.
    python3 -c 'import sys; sys.exit(bytes.fromhex("f2003004") in open(sys.argv[1], "rb").read())' "$f" ||
        { echo "error: $f still reads the Pi's timer" >&2; exit 1; }
done

mkdir "$WORK/neptune"
curl -fsSL -o "$WORK/neptune.lha" \
    "https://github.com/rondoval/neptune-usb-stack/releases/download/v6.5/$NEPTUNE.lha"
echo "$SHA  $WORK/neptune.lha" | shasum -a 256 -c - >/dev/null || { echo "error: $NEPTUNE.lha is another file" >&2; exit 1; }
# Its translations have names that macOS does not take, and lha says so.
(cd "$WORK/neptune" && lha xq ../neptune.lha >/dev/null 2>&1) || true
for f in LIBS/neptune.library C/USBStart DEVS/USBClasses/hid.usbclass; do
    [ -s "$WORK/neptune/$NEPTUNE/$f" ] || { echo "error: no $f in the archive" >&2; exit 1; }
done

mkdir -p "$OUT_DIR"
rm -rf "$OUT_DIR/Neptune"
mv "$WORK/neptune/$NEPTUNE" "$OUT_DIR/Neptune"
cp "$DEVICE" "$OUT_DIR/xhci.device"
cp "$NVME_DEVICE" "$OUT_DIR/nvme.device"
# The set that Neptune's own ROM kit has (ROM/ROM-ReadMe.md).
rm -rf "$OUT_DIR/boot"
mkdir "$OUT_DIR/boot"
cp "$DEVICE" "$OUT_DIR/Neptune/LIBS/neptune.library" "$OUT_DIR/Neptune/ROM/usbromstart" \
    "$OUT_DIR"/Neptune/DEVS/USBClasses/{hub,hubss,massstorage,bootmouse,bootkeyboard}.usbclass "$OUT_DIR/boot/"
"$CC" -m68020 -mcrt=nix20 -Os -Wall -Wextra -Werror "$REPO_ROOT/m68k/usb/usbtest.c" -o "$OUT_DIR/UsbTest"
cat >"$OUT_DIR/PROVENANCE.txt" <<PROV
built $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-usb.sh, debug output: $SINK
xhci.device: https://github.com/AmigaPorts/xhci.device @ $XHCI (GPL)
             CHANGED: timing.h replaced, gic400.library optional, task stack aligned, DMA memory by AllocAbs; see the script
nvme.device: https://github.com/rondoval/emu68-nvme-driver @ $NVME (GPL)
             CHANGED: timing.h replaced, task stack aligned, DMA memory by AllocAbs; see the script
Neptune:     https://github.com/rondoval/neptune-usb-stack v6.5, $NEPTUNE.lha, as released
compiler:    $("$CC" --version | head -1)
PROV
echo "built $OUT_DIR/xhci.device ($(wc -c <"$OUT_DIR/xhci.device" | tr -d ' ') bytes), UsbTest; unpacked $NEPTUNE"
