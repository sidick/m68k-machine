#!/usr/bin/env bash
# Builds an image for a USB stick that starts on 64-bit PCs, from UEFI or only a BIOS, and on ARM machines with
# UEFI (docs/usb-image.md): target/usb/m68k-machine-usb.img, with vm/README-USB.TXT on it.
#
#   scripts/build-usb-image.sh [AROS userland tree]     (default nondistribution/aros-20261226/aros)
#
# PARTS=DIR makes the image that is for everybody: with the drivers and the AROS disk of
# scripts/build-nightly-parts.sh or fetch-nightly-parts.sh. Otherwise, for a stick of your own, NOT TO BE GIVEN TO ANYONE:
#
#   KICKSTART=FILE  your Kickstart ROM, started instead of AROS
#   HDF=FILE        your AmigaOS disk (a whole disk with an RDB) instead of AROS's; none: without any
#   DRIVERS=FILE    nondistribution/DRIVERS.ROM (scripts/build-driver-rom.sh). Without it the Amiga has no disk on a
#                   PC with only a BIOS, and elsewhere the one on the stick, from the host
#   ISO=FILE        an AmigaOS CD to start from (AMIGA.ISO on the stick; needs KICKSTART and DRIVERS)
#   PPC=DIR         a PowerPC beside the 68k: the two files of scripts/fetch-powerpc-library.sh (nondistribution/ppc), and
#                   "ppc = yes" in M68K.CFG. Needs KICKSTART and DRIVERS
#   CONFIG=FILE     instead of vm/M68K-USB.CFG
#
# Both have the installer that prepares an empty disk of the computer (docs/install-to-disk.md), in the drawer INSTALL. It needs
# AmiPart: from PARTS, or nondistribution/amipart (scripts/fetch-amipart.sh). A stick of your own can do without.
#
# With any of the first five the result is target/usb/m68k-machine-usb-private.img. OUT=FILE is another name for it.
#
# LIMINE=yes, for tests: a PC with UEFI gets the program that others start from a BIOS (docs/boot-without-uefi.md).
#
# Limine (BSD-2-Clause) is fetched once, as its authors built it, into target/usb. Needs mtools, a C compiler, and for
# the AROS disk what build-vm-image.sh needs.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=12.12.0 SHA256=112c67884dcd7c9d3c2305fa039776915ac1bd7d3eb971cb3e744ebb9218ad30
TREE="${1:-nondistribution/aros-20261226/aros}"
PY="${AMIBAKE_PY:-$HOME/src/amibake/.venv/bin/python}"
IMG=target/usb/m68k-machine-usb.img
for var in KICKSTART HDF DRIVERS ISO CONFIG; do
    file="${!var:-}"
    [ -n "$file" ] || continue
    [ -z "${PARTS:-}" ] || { echo "error: PARTS= does not go with $var=" >&2; exit 1; }
    [ "$var $file" = "HDF none" ] || [ -f "$file" ] || { echo "error: $var: $file not found" >&2; exit 1; }
    [ "$var" = CONFIG ] || IMG=target/usb/m68k-machine-usb-private.img
done
if [ -n "${PPC:-}" ]; then
    [ -z "${PARTS:-}" ] || { echo "error: PARTS= does not go with PPC=" >&2; exit 1; }
    for f in ppc.rom powerpc.library; do
        [ -s "$PPC/$f" ] || { echo "error: $PPC/$f not found (scripts/fetch-powerpc-library.sh)" >&2; exit 1; }
    done
    IMG=target/usb/m68k-machine-usb-private.img
fi
if [ -n "${PARTS:-}" ]; then
    for f in DRIVERS.ROM DRIVERS-LICENSES.TXT aros-disk.hdf AmiPart AmiPart.info AMIPART-LICENSES.TXT; do
        [ -s "$PARTS/$f" ] || { echo "error: $PARTS/$f not found" >&2; exit 1; }
    done
    DRIVERS="$PARTS/DRIVERS.ROM" HDF="$PARTS/aros-disk.hdf"
fi
AMIPART=nondistribution/amipart AMIPART_LICENSES=LICENSES.txt
[ -z "${PARTS:-}" ] || AMIPART="$PARTS" AMIPART_LICENSES=AMIPART-LICENSES.TXT
OUT="${OUT:-$IMG}"
[ -n "${HDF:-}" ] || [ -d "$TREE" ] || { echo "error: AROS tree $TREE not found" >&2; exit 1; }
mkdir -p target/usb
TMP="$(mktemp -d "${TMPDIR:-/tmp}/usb-image.XXXXXX")"; trap 'rm -rf "$TMP"' EXIT

LIMINE_DIR="target/usb/limine-$VERSION"
if [ ! -x "$LIMINE_DIR/limine" ]; then
    curl -fsSL -o "$TMP/limine.tar.xz" \
        "https://github.com/Limine-Bootloader/Limine/releases/download/v$VERSION/limine-binary.tar.xz"
    echo "$SHA256  $TMP/limine.tar.xz" | shasum -a 256 -c - >/dev/null || { echo "error: not the Limine that is pinned" >&2; exit 1; }
    rm -rf "$LIMINE_DIR"; mkdir "$LIMINE_DIR"
    tar xf "$TMP/limine.tar.xz" -C "$LIMINE_DIR" --strip-components 1
    cc -O2 -o "$LIMINE_DIR/limine" "$LIMINE_DIR/limine.c"
fi
BUILD="${CARGO_TARGET_DIR:-target}"
for triple in x86_64-unknown-uefi aarch64-unknown-uefi; do
    cargo build -q --release -p board-qemu-q35 --target $triple
done
cargo build -q --release -p board-pc --target x86_64-unknown-none

case "${HDF:-}" in
    none) HDF=/dev/null ;;
    "") HDF="$TMP/aros.hdf"
        "$PY" scripts/make-aros-image.py "$TREE" "$HDF" --size-mb 512 --wanderer-stack 65536 --boot-pri -5 ;;
esac
[ "$HDF" = /dev/null ] || head -c 8192 "$HDF" | LC_ALL=C grep -qa RDSK || { echo "error: $HDF is no Amiga disk with an RDB" >&2; exit 1; }

cp "${CONFIG:-vm/M68K-USB.CFG}" "$TMP/M68K.CFG"
# Without drivers the Amiga could do nothing with what these give it.
[ -n "${DRIVERS:-}${CONFIG:-}" ] || sed -i.bak '/^usb = guest$/d; /^disk = guest$/d' "$TMP/M68K.CFG"
[ -z "${PPC:-}" ] || printf '\nppc = yes\n' >>"$TMP/M68K.CFG"
printf 'm68k-machine %s, %s\n' "$(git describe --always --dirty)" "$(git log -1 --format=%cs)" >"$TMP/VERSION.TXT"
cat >"$TMP/limine.conf" <<'END'
timeout: 0
serial: yes

/m68k Machine
    protocol: limine
    path: boot():/BOARD-PC
END

# An MBR, which UEFI takes too. FAT32 from 1 MiB on, marked active for the BIOSes that ask for that, and behind
# it the Amiga disk, in a partition of the type that the Amiga's drivers look for (docs/boot-modules.md section 3).
# Room for a CD's image to be added later.
MB=256
[ -z "${ISO:-}" ] || MB=$((MB + ($(wc -c <"$ISO") >> 20) + 1))
rm -f "$OUT"
python3 -I - "$OUT" $MB "$HDF" <<'END'
import os, shutil, struct, sys
out, fat, amiga = sys.argv[1], int(sys.argv[2]) << 11, sys.argv[3]
def entry(active, kind, first, count):
    return struct.pack("<B3sB3sII", active, b"\xfe\xff\xff", kind, b"\xfe\xff\xff", first, count)
with open(out, "wb") as f, open(amiga, "rb") as disk:
    f.truncate(fat << 9)
    f.seek(fat << 9)
    shutil.copyfileobj(disk, f)
    count = -(-(f.tell() - (fat << 9)) // 512)
    f.truncate((fat + count) << 9)
    # Its signature: UEFI names the partitions by it.
    f.seek(440)
    f.write(os.urandom(4))
    f.seek(446)
    f.write(entry(0x80, 0x0C, 2048, fat - 2048))
    if count:
        f.write(entry(0, 0x76, fat, count))
    f.seek(510)
    f.write(b"\x55\xaa")
END
export MTOOLS_SKIP_CHECK=1
FAT="$OUT@@1M"
mformat -i "$FAT" -F -v M68K -T $(((MB - 1) * 2048)) -h 255 -s 63 ::
mmd -i "$FAT" ::/EFI ::/EFI/BOOT ::/LICENSES ::/RTGBOARD
put() { mcopy -i "$FAT" "$1" "::/$2"; }
x64="$BUILD/x86_64-unknown-uefi/release/board-qemu-q35.efi"
[ -z "${LIMINE:-}" ] || x64="$LIMINE_DIR/BOOTX64.EFI"
put "$x64" EFI/BOOT/BOOTX64.EFI
put "$BUILD/aarch64-unknown-uefi/release/board-qemu-q35.efi" EFI/BOOT/BOOTAA64.EFI
put "$LIMINE_DIR/BOOTIA32.EFI" EFI/BOOT/BOOTIA32.EFI
put "$LIMINE_DIR/limine-bios.sys" limine-bios.sys
put "$TMP/limine.conf" limine.conf
put "$BUILD/x86_64-unknown-none/release/board-pc" BOARD-PC
[ -z "${KICKSTART:-}" ] || put "$KICKSTART" KICKSTART.ROM
[ -z "${DRIVERS:-}" ] || put "$DRIVERS" DRIVERS.ROM
[ -z "${ISO:-}" ] || put "$ISO" AMIGA.ISO
[ -z "${PPC:-}" ] || { put "$PPC/ppc.rom" PPC.ROM; put "$PPC/powerpc.library" POWERPC.LIBRARY; }
[ -z "${PARTS:-}" ] || put "$PARTS/DRIVERS-LICENSES.TXT" LICENSES/DRIVERS.TXT
put "$TMP/M68K.CFG" M68K.CFG
put "$TMP/VERSION.TXT" VERSION.TXT
put vm/README-USB.TXT README.TXT
# For the user's own Picasso96: the graphics board's driver, and the icon that starts it.
put m68k/rtgboard-card/rtgboard.card RTGBOARD/rtgboard.card
python3 tools/rtgboard/make_monitor_info.py "$TMP/rtgboard.info" >/dev/null
put "$TMP/rtgboard.info" RTGBOARD/rtgboard.info
put vm/NOTICE.TXT LICENSES/NOTICE.TXT
put assets/aros/LICENSE LICENSES/LICENSE-AROS.TXT
put LICENSE-MIT LICENSES/LICENSE-MIT.TXT
put LICENSE-APACHE LICENSES/LICENSE-APACHE.TXT
put "$LIMINE_DIR/LICENSE" LICENSES/LIMINE.TXT
put "$LIMINE_DIR/3RDPARTY.md" LICENSES/LIMINE-3RDPARTY.TXT
"$LIMINE_DIR/limine" bios-install "$OUT" 2>"$TMP/install.log" || { cat "$TMP/install.log" >&2; exit 1; }

# The installer, and the start of an empty disk that it writes (docs/install-to-disk.md): MBR,
# Limine for a BIOS, and an empty FAT32 partition up to 256 MB, of which only the beginning is not zero.
if [ ! -s "$AMIPART/AmiPart" ]; then
    echo "note: without the installer, as there is no $AMIPART/AmiPart (scripts/fetch-amipart.sh)" >&2
else
    BOOT="$TMP/BOOT.IMG"
    python3 -I - "$BOOT" <<'END'
import os, struct, sys
with open(sys.argv[1], "wb") as f:
    f.truncate(256 << 20)
    f.seek(440)
    f.write(os.urandom(4))
    f.seek(446)
    f.write(struct.pack("<B3sB3sII", 0x80, b"\xfe\xff\xff", 0x0C, b"\xfe\xff\xff", 2048, (255 << 11)))
    f.seek(510)
    f.write(b"\x55\xaa")
END
    mformat -i "$BOOT@@1M" -F -v M68KHD -T $((255 * 2048)) -h 255 -s 63 ::
    "$LIMINE_DIR/limine" bios-install "$BOOT" 2>"$TMP/install.log" || { cat "$TMP/install.log" >&2; exit 1; }
    python3 -I - "$BOOT" <<'END'
import struct, sys
with open(sys.argv[1], "r+b") as f:
    data = f.read()
    boot = data[1 << 20:]
    reserved, fats, size = struct.unpack_from("<HB", boot, 14) + struct.unpack_from("<I", boot, 36)
    end = (1 << 20) + ((reserved + fats * size + boot[13]) << 9)  # the root directory is the first cluster
    assert boot[82:87] == b"FAT32" and not any(data[end:]), "not an empty FAT32"
    f.truncate(end)
END
    mmd -i "$FAT" ::/INSTALL
    put "$BOOT" INSTALL/BOOT.IMG
    # Not INSTALL.info beside a file Install.info: a FAT does not tell them apart by case, nor does a Mac.
    python3 tools/make-icon.py "$TMP/drawer.info" drawer
    put "$TMP/drawer.info" INSTALL.info
    python3 tools/make-icon.py "$TMP/Prepare-disk.info" project C:IconX "WINDOW=CON:0/11//180/m68k Machine/CLOSE" STACK=16384
    put "$TMP/Prepare-disk.info" INSTALL/Prepare-disk.info
    for f in Prepare-disk Install-to-disk DiskWork; do put "m68k/installer/$f" "INSTALL/$f"; done
    put "$AMIPART/AmiPart" INSTALL/AmiPart
    put "$AMIPART/AmiPart.info" INSTALL/AmiPart.info
    put "$AMIPART/$AMIPART_LICENSES" LICENSES/AMIPART.TXT
fi
echo "==> $OUT"
[ "$IMG" = target/usb/m68k-machine-usb.img ] || echo "    has files of yours: do not give it to anyone"
