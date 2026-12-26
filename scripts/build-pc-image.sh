#!/usr/bin/env bash
# Builds a USB stick that starts board-pc from BIOS and from UEFI, with an Amiga disk on it (trial,
# docs/boot-without-uefi.md): target/pc/m68k-machine-pc-private.img. It holds your Kickstart: do not give it to anyone.
#
#   scripts/build-pc-image.sh
#
# KICKSTART=FILE  (default nondistribution/A1200.47.115.rom)
# DRIVERS=FILE    (default nondistribution/DRIVERS.ROM, scripts/build-driver-rom.sh)
# HDF=FILE        your Amiga disk, a whole one with an RDB (default nondistribution/m68k-machine.hdf); none: without
# ISO=FILE        an AmigaOS CD to start from (AMIGA.ISO on the stick, docs/hostblk-protocol.md section 4a)
# CONFIG=FILE     instead of vm/M68K-PC.CFG
# OUT=FILE        another name for the image
# PARTS=DIR       instead of the first four: the image that is for everybody, target/pc/m68k-machine-pc.img, with the
#                 drivers of scripts/build-nightly-parts.sh or fetch-nightly-parts.sh, and no Kickstart or Amiga disk
#
# Limine (BSD-2-Clause) is fetched once, as its authors built it, into target/pc. Needs mtools and a C compiler.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=12.12.0 SHA256=112c67884dcd7c9d3c2305fa039776915ac1bd7d3eb971cb3e744ebb9218ad30
if [ -n "${PARTS:-}" ]; then
    [ -z "${KICKSTART:-}${DRIVERS:-}${HDF:-}${ISO:-}" ] || { echo "error: PARTS= goes with none of the others" >&2; exit 1; }
    [ -s "$PARTS/DRIVERS-LICENSES.TXT" ] || { echo "error: $PARTS/DRIVERS-LICENSES.TXT not found" >&2; exit 1; }
    KICKSTART=/dev/null DRIVERS="$PARTS/DRIVERS.ROM" HDF=none OUT="${OUT:-target/pc/m68k-machine-pc.img}"
fi
KICKSTART="${KICKSTART:-nondistribution/A1200.47.115.rom}" DRIVERS="${DRIVERS:-nondistribution/DRIVERS.ROM}"
HDF="${HDF:-nondistribution/m68k-machine.hdf}" CONFIG="${CONFIG:-vm/M68K-PC.CFG}"
[ "$HDF" != none ] || HDF=/dev/null
[ "$HDF" = /dev/null ] || head -c 8192 "$HDF" | LC_ALL=C grep -qa RDSK || { echo "error: $HDF is no Amiga disk with an RDB" >&2; exit 1; }
for f in "$DRIVERS" "$CONFIG" ${ISO:+"$ISO"}; do
    [ -f "$f" ] || { echo "error: $f not found" >&2; exit 1; }
done
[ -n "${PARTS:-}" ] || [ -f "$KICKSTART" ] || { echo "error: $KICKSTART not found" >&2; exit 1; }
OUT="${OUT:-target/pc/m68k-machine-pc-private.img}" LIMINE="target/pc/limine-$VERSION"
mkdir -p target/pc
TMP="$(mktemp -d "${TMPDIR:-/tmp}/pc-image.XXXXXX")"; trap 'rm -rf "$TMP"' EXIT

if [ ! -x "$LIMINE/limine" ]; then
    curl -fsSL -o "$TMP/limine.tar.xz" \
        "https://github.com/Limine-Bootloader/Limine/releases/download/v$VERSION/limine-binary.tar.xz"
    echo "$SHA256  $TMP/limine.tar.xz" | shasum -a 256 -c - >/dev/null || { echo "error: not the Limine that is pinned" >&2; exit 1; }
    rm -rf "$LIMINE"; mkdir "$LIMINE"
    tar xf "$TMP/limine.tar.xz" -C "$LIMINE" --strip-components 1
    cc -O2 -o "$LIMINE/limine" "$LIMINE/limine.c"
fi
BUILD="${CARGO_TARGET_DIR:-target}"
cargo build -q --release -p board-pc --target x86_64-unknown-none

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
import shutil, struct, sys
out, fat, amiga = sys.argv[1], int(sys.argv[2]) << 11, sys.argv[3]
def entry(active, kind, first, count):
    return struct.pack("<B3sB3sII", active, b"\xfe\xff\xff", kind, b"\xfe\xff\xff", first, count)
with open(out, "wb") as f, open(amiga, "rb") as disk:
    f.truncate(fat << 9)
    f.seek(fat << 9)
    shutil.copyfileobj(disk, f)
    count = -(-(f.tell() - (fat << 9)) // 512)
    f.truncate((fat + count) << 9)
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
mmd -i "$FAT" ::/EFI ::/EFI/BOOT ::/LICENSES
mcopy -i "$FAT" "$LIMINE/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$FAT" "$LIMINE/limine-bios.sys" ::/limine-bios.sys
mcopy -i "$FAT" "$TMP/limine.conf" ::/limine.conf
mcopy -i "$FAT" "$BUILD/x86_64-unknown-none/release/board-pc" ::/BOARD-PC
if [ -n "${PARTS:-}" ]; then
    mcopy -i "$FAT" "$PARTS/DRIVERS-LICENSES.TXT" ::/LICENSES/DRIVERS.TXT
else
    mcopy -i "$FAT" "$KICKSTART" ::/KICKSTART.ROM
fi
mcopy -i "$FAT" "$DRIVERS" ::/DRIVERS.ROM
mcopy -i "$FAT" "$CONFIG" ::/M68K.CFG
[ -z "${ISO:-}" ] || mcopy -i "$FAT" "$ISO" ::/AMIGA.ISO
printf 'm68k-machine %s, %s\n' "$(git describe --always --dirty)" "$(git log -1 --format=%cs)" >"$TMP/VERSION.TXT"
mcopy -i "$FAT" "$TMP/VERSION.TXT" ::/VERSION.TXT
mcopy -i "$FAT" vm/README-PC.TXT ::/README.TXT
mcopy -i "$FAT" LICENSE-MIT ::/LICENSES/MIT.TXT
mcopy -i "$FAT" LICENSE-APACHE ::/LICENSES/APACHE.TXT
mcopy -i "$FAT" "$LIMINE/LICENSE" ::/LICENSES/LIMINE.TXT
mcopy -i "$FAT" "$LIMINE/3RDPARTY.md" ::/LICENSES/LIMINE-3RDPARTY.TXT
"$LIMINE/limine" bios-install "$OUT" 2>"$TMP/install.log" || { cat "$TMP/install.log" >&2; exit 1; }
echo "==> $OUT"
