#!/usr/bin/env bash
# Builds an image that starts board-pc from BIOS and from UEFI (trial, docs/boot-without-uefi.md):
# target/pc/m68k-machine-pc-private.img. It holds your Kickstart: do not give it to anyone.
#
#   scripts/build-pc-image.sh
#
# KICKSTART=FILE  (default nondistribution/A1200.47.115.rom)
# DRIVERS=FILE    (default nondistribution/DRIVERS.ROM, scripts/build-driver-rom.sh)
#
# FEATURES=old-cards  for a test: every PCI card's interrupts by the PC's lines, as if it were an old one
#
# Limine (BSD-2-Clause) is fetched once, as its authors built it, into target/pc. Needs mtools and a C compiler.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=12.12.0 SHA256=112c67884dcd7c9d3c2305fa039776915ac1bd7d3eb971cb3e744ebb9218ad30
KICKSTART="${KICKSTART:-nondistribution/A1200.47.115.rom}" DRIVERS="${DRIVERS:-nondistribution/DRIVERS.ROM}"
for f in "$KICKSTART" "$DRIVERS"; do
    [ -f "$f" ] || { echo "error: $f not found" >&2; exit 1; }
done
OUT=target/pc/m68k-machine-pc-private.img LIMINE="target/pc/limine-$VERSION"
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
cargo build -q --release -p board-pc --target x86_64-unknown-none --features "${FEATURES:-}"

cat >"$TMP/limine.conf" <<'END'
timeout: 0
serial: yes

/m68k Machine
    protocol: limine
    path: boot():/M68K/BOARD-PC
END
# One FAT32 partition from 1 MiB on, marked active for the BIOSes that ask for that. UEFI takes it from an MBR too.
MB=64
rm -f "$OUT"
python3 -I - "$OUT" $MB <<'END'
import struct, sys
size = int(sys.argv[2]) << 11
mbr = bytearray(512)
mbr[446:462] = struct.pack("<B3sB3sII", 0x80, b"\xfe\xff\xff", 0x0C, b"\xfe\xff\xff", 2048, size - 2048)
mbr[510:] = b"\x55\xaa"
with open(sys.argv[1], "wb") as f:
    f.write(mbr)
    f.truncate(size << 9)
END
export MTOOLS_SKIP_CHECK=1
FAT="$OUT@@1M"
mformat -i "$FAT" -F -v M68K -T $(((MB - 1) * 2048)) -h 255 -s 63 ::
mmd -i "$FAT" ::/EFI ::/EFI/BOOT ::/M68K ::/LICENSES
mcopy -i "$FAT" "$LIMINE/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$FAT" "$LIMINE/limine-bios.sys" ::/limine-bios.sys
mcopy -i "$FAT" "$TMP/limine.conf" ::/limine.conf
mcopy -i "$FAT" "$BUILD/x86_64-unknown-none/release/board-pc" ::/M68K/BOARD-PC
mcopy -i "$FAT" "$KICKSTART" ::/M68K/KICKSTART.ROM
mcopy -i "$FAT" "$DRIVERS" ::/M68K/DRIVERS.ROM
mcopy -i "$FAT" "$LIMINE/LICENSE" ::/LICENSES/LIMINE.TXT
mcopy -i "$FAT" "$LIMINE/3RDPARTY.md" ::/LICENSES/LIMINE-3RDPARTY.TXT
"$LIMINE/limine" bios-install "$OUT" 2>"$TMP/install.log" || { cat "$TMP/install.log" >&2; exit 1; }
echo "==> $OUT"
