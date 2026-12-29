#!/usr/bin/env bash
# Fetches WarpOS programs that draw, from Aminet, and makes two images to run them with --ppc-rom and --rtgboard
# (docs/powerpc-library-notes.md section 5):
#
#   m68k-machine-warpos-graphics.hdf   our graphics board's image, which runs the work volume's `go` beside Workbench
#   warpos-graphics-work.hdf           for --pktvol: the programs, and the libraries that they need
#
# `go` shows a picture with PPCjpeg, in a window. Then it starts the game AThrust, built for the PowerPC, and when that
# is left with Q the one for the 68k. AThrust's rtgmaster.library asks for a screen mode each time.
#
# Picasso96's cybergraphics.library is not on the image, and is taken from Picasso96's archive: $P96_ARCHIVE.
#
# The programs are their authors', run as they are, and no part of this repository.
# Requires curl, lha, python3, and xdftool (amitools).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT="$REPO_ROOT/nondistribution"
P96_ARCHIVE="${P96_ARCHIVE:-$HOME/src/amibake/assets/Picasso96-3.6.2.lha}"
[ -f "$P96_ARCHIVE" ] || { echo "error: no Picasso96 archive at $P96_ARCHIVE (set P96_ARCHIVE)" >&2; exit 1; }

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

WORK="$(mktemp -d "${TMPDIR:-/tmp}/warpos-graphics.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fetch() { # NAME URL SHA-256, unpacked to $WORK/NAME
    local file="$WORK/$1.lha"
    curl -fsSL --retry 3 -o "$file" "$2"
    echo "$3  $file" | shasum -a 256 -c - >/dev/null || { echo "error: $2 is not the expected file" >&2; exit 1; }
    mkdir "$WORK/$1"
    # lha fails for AThrust's although all is there. What is not, the copying below misses.
    (cd "$WORK/$1" && lha xq "$file") || true
}

fetch ppcjpeg https://aminet.net/gfx/show/PPCjpeg.lha 0048caea1ced39b9e948e959cb24f973602875b7582e073c48facb3e176e35ce
fetch jpeg https://aminet.net/gfx/conv/jpegwos.lha f2e37a153282cdfd74fc50f8d0283fe7cc5fc0d157cb079650ff6bb97194391f
fetch athrust https://aminet.net/game/shoot/athrust.lha 3bc25fd802400950096b96085b936b7b78a8bd754902ef1962a1973f0c9f5c6b
fetch rtgmaster https://aminet.net/driver/video/rtgmaster_user.lha e0fd4eb981b25da040e5456e92c5c6daeb768213a7aa231e5cbd6e5a430a5039
# Not all names in it are possible here, and lha says so.
mkdir "$WORK/p96"
(cd "$WORK/p96" && lha xq "$P96_ARCHIVE") 2>/dev/null || true
emulation="$WORK/p96/Picasso96Install/Libs/Picasso96/emulation.library"
[ -s "$emulation" ] || { echo "error: no emulation.library in $P96_ARCHIVE" >&2; exit 1; }

VOL="$WORK/volume"
mkdir -p "$VOL/Libs/rtg" "$VOL/ppc" "$VOL/68k"
cp "$emulation" "$VOL/Libs/cybergraphics.library"
cp "$WORK/rtgmaster/libs/rtgmaster.library" "$VOL/Libs/"
cp "$WORK/rtgmaster/libs/rtg/"*.library "$VOL/Libs/rtg/"
cp "$WORK/ppcjpeg/PPCjpeg" "$WORK/jpeg/CjpegPPC" "$VOL/"
cp "$WORK/athrust/AmigaThrust/WarpOS/AThrust" "$VOL/ppc/"
cp "$WORK/athrust/AmigaThrust/Amiga68k/AThrust" "$VOL/68k/"

# real_rom.rs knows this picture.
python3 -I - "$VOL/picture.ppm" <<'END'
import sys
w, h = 256, 192
with open(sys.argv[1], "wb") as f:
    f.write(b"P6\n%d %d\n255\n" % (w, h))
    f.write(bytes(v for y in range(h) for x in range(w) for v in (x, y, 255 - x)))
END
cat > "$VOL/go" <<'END'
FailAt 100
Stack 200000
Assign LIBS: PKT0:Libs ADD
C:Wait 5
PKT0:CjpegPPC -quality 100 -outfile RAM:picture.jpg PKT0:picture.ppm
Run >NIL: PKT0:PPCjpeg RAM:picture.jpg Left 100 Top 100
C:Wait 5
CD PKT0:ppc
Echo >SER: "AThrust, PowerPC"
AThrust >SER: -d
Echo >SER: "AThrust, PowerPC: return code $RC"
CD PKT0:68k
AThrust >SER: -d
Echo >SER: "AThrust, 68k: return code $RC"
END

commands=(makedir Libs + makedir Libs/rtg + makedir ppc + makedir 68k)
while read -r file; do commands+=(+ write "$VOL/$file" "$file"); done < <(cd "$VOL" && find . -type f | sed 's/^..//')
"$XDFTOOL" "$WORK/work.hdf" create size=4Mi + format Work ffs >/dev/null
"$XDFTOOL" "$WORK/work.hdf" "${commands[@]}"
xdf_verify "$WORK/work.hdf" go "$VOL/go" "$WORK"
xdf_verify "$WORK/work.hdf" Libs/cybergraphics.library "$emulation" "$WORK"

"$SCRIPT_DIR/patch-rtgboard-hdf.sh" "${M68K_TEST_HDF:-$OUT/m68k-machine.hdf}" "$WORK/boot.hdf" >"$WORK/patch.log" 2>&1 ||
    { tail -5 "$WORK/patch.log" >&2; exit 1; }
"$XDFTOOL" -r "$WORK/boot.hdf" read S/User-Startup "$WORK/startup" >/dev/null
echo 'Run >NIL: Execute PKT0:go' >> "$WORK/startup"
"$XDFTOOL" "$WORK/boot.hdf" delete S/User-Startup + write "$WORK/startup" S/User-Startup
xdf_verify "$WORK/boot.hdf" S/User-Startup "$WORK/startup" "$WORK"

mv "$WORK/work.hdf" "$OUT/warpos-graphics-work.hdf"
mv "$WORK/boot.hdf" "$OUT/m68k-machine-warpos-graphics.hdf"
echo "all checks passed: $OUT/m68k-machine-warpos-graphics.hdf and $OUT/warpos-graphics-work.hdf"
