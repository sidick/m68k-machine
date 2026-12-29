#!/usr/bin/env bash
# Fetches WarpOS programs that others built, from Aminet and from volamos' issue 739, and makes two images to run
# them with --ppc-rom (docs/powerpc-library-notes.md section 5):
#
#   m68k-machine-warpos.hdf   m68k-machine.hdf, which runs the work volume's `go` at boot
#   warpos-work.hdf           for --pktvol, with --pktvol-writable: programs, their input, and `out` for their output
#
# With --volamos PROGRAM the same jobs run under volamos too, and the lines that it prints (size and FNV-1a of each
# output) are the table in crates/machine-hosted/tests/real_rom.rs.
#
# The programs are their authors', run as they are, and no part of this repository.
# Requires curl, lha, unzip, python3, and xdftool (amitools).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT="$REPO_ROOT/nondistribution"
SRC="${M68K_TEST_HDF:-$OUT/m68k-machine.hdf}"
VOLAMOS=""
if [ "${1:-}" = "--volamos" ]; then VOLAMOS="${2:?--volamos needs a program}"; fi

# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

WORK="$(mktemp -d "${TMPDIR:-/tmp}/warpos-programs.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fetch() { # NAME URL SHA-256, unpacked to $WORK/NAME
    local file="$WORK/$1.archive"
    curl -fsSL --retry 3 -o "$file" "$2"
    echo "$3  $file" | shasum -a 256 -c - >/dev/null || { echo "error: $2 is not the expected file" >&2; exit 1; }
    mkdir "$WORK/$1"
    case "$2" in
        *.zip) (cd "$WORK/$1" && unzip -q "$file") ;;
        *) (cd "$WORK/$1" && lha xq "$file") ;;
    esac
}

fetch bzip2 https://aminet.net/util/arc/bzip2.lha 113fa6561096c1d747927e193768390049d6affb2d344075311ecd1f3e9cfa69
fetch bzip2_wos https://aminet.net/util/arc/bzip2_wos.lha 78fc4e9b55ed23bde93a808eb70c5ca189cf163f0a1779ea884e04ee4608f11c
fetch jpeg https://aminet.net/gfx/conv/jpegwos.lha f2e37a153282cdfd74fc50f8d0283fe7cc5fc0d157cb079650ff6bb97194391f
# vbcc 0.9h patch 2, with vasm 1.9. See scripts/lib/vasm.sh before taking a newer one.
fetch vbcc https://aminet.net/dev/c/vbcc_bin_warpos.lha ac9b09dbe304e349128fbff52e944125a8192ea3b355fde762c71ccc6a126c4b
fetch target https://aminet.net/dev/c/vbcc_target_ppc-warpos.lha 3c51b7b85fffcd81726dfeb3aa928a3f87aea4e09346143c32acac8879664183
fetch gcc https://github.com/user-attachments/files/36896493/warpos-gcc-programs.zip \
    c78649961cb63d3a252d8e654919e2568fffbacf1a2299320b4c3276b594cb4b

VOL="$WORK/volume"
mkdir -p "$VOL/out" "$VOL/inc"
cp "$WORK/bzip2/bzip2/WarpOS/bzip2_WOS" "$VOL/bzip2_vbcc"
cp "$WORK/bzip2_wos/bzip2/bin/bzip2" "$VOL/bzip2_gcc"
for name in CjpegPPC djpegPPC jpegtranPPC; do cp "$WORK/jpeg/$name" "$VOL/"; done
for name in vbccppc vbccm68k vasmppc_std vasmm68k_mot vlink; do
    cp "$WORK/vbcc/vbcc_bin_warpos/bin/${name}_wos" "$VOL/$name"
done
target="$WORK/target/vbcc_target_ppc-warpos/targets/ppc-warpos"
cp "$target"/lib/{vc.lib,m.lib,warpup.o,x.o} "$VOL/"
cp "$target"/include/*.h "$VOL/inc/"
for name in hello-cxx thread; do cp "$WORK/gcc/warpos-gcc-programs/$name" "$VOL/gcc-$name"; done
cp "$REPO_ROOT/m68k/ppcprobe/compiled.c" "$VOL/"

python3 -I - "$VOL" <<'END'
import sys
out = sys.argv[1]
with open(f"{out}/text", "wb") as f:
    r = 1
    for i in range(12000):
        r = (r * 1103515245 + 12345) & 0x7FFFFFFF
        f.write(b"line %d: %s %d\n" % (i, [b"copper", b"blitter", b"paula", b"agnus", b"denise"][r >> 16 & 3], r >> 20))
with open(f"{out}/picture.ppm", "wb") as f:
    w, h = 320, 240
    f.write(b"P6\n%d %d\n255\n" % (w, h))
    f.write(bytes(v & 255 for y in range(h) for x in range(w) for v in (x * x // 300 + y, x * y >> 7, abs(x - y))))
END

# program|output|arguments: one of vbcc's, one of gcc's and three of StormC's builds, then a compiler and what it builds.
cat > "$WORK/jobs" <<'END'
bzip2_vbcc|out/vbcc.bz2|-c text
bzip2_gcc|out/gcc.bz2|-c text
bzip2_gcc|out/text|-d -c out/vbcc.bz2
CjpegPPC|out/none1|-outfile out/a.jpg picture.ppm
CjpegPPC|out/none2|-dct float -progressive -optimize -quality 90 -outfile out/b.jpg picture.ppm
jpegtranPPC|out/none3|-progressive -outfile out/c.jpg out/a.jpg
djpegPPC|out/none4|-outfile out/a.ppm out/a.jpg
djpegPPC|out/none5|-dct float -outfile out/b.ppm out/b.jpg
vbccppc|out/messages|-quiet -poweropen -sc -no-multiple-ccs -madd compiled.c -o=out/ppc.asm -O=991 -Iinc
vasmppc_std|out/none6|-quiet -Fhunk -sdreg=2 -opt-branch -nowarn=62 out/ppc.asm -o out/ppc.o
vlink|out/none7|-bamigaehf -x -Rshort -Bstatic -Cvbcc -mrel -nostdlib warpup.o out/ppc.o -L. -lm -lvc x.o -o out/compiled
out/compiled|out/results|one two
vbccm68k|out/messages68k|-quiet compiled.c -o=out/68k.asm -O=991 -Iinc
vasmm68k_mot|out/none8|-quiet -Fhunk -nowarn=62 out/68k.asm -o out/68k.o
gcc-hello-cxx|out/hello|
gcc-thread|out/none9|
END
{
    printf 'FailAt 100\nStack 200000\nCD PKT0:\n'
    while IFS='|' read -r program output arguments; do
        printf '%s >%s %s\nEcho >SER: "WARPOS %s: return code $RC"\n' "$program" "$output" "$arguments" "$program"
    done < "$WORK/jobs"
    echo 'Echo >SER: "WARPOS done"'
} > "$VOL/go"

rm -f "$WORK/work.hdf"
commands=(makedir out + makedir inc)
for file in "$VOL"/* "$VOL"/inc/*; do
    [ -f "$file" ] && commands+=(+ write "$file" "${file#"$VOL"/}")
done
"$XDFTOOL" "$WORK/work.hdf" create size=16Mi + format Work ffs >/dev/null
"$XDFTOOL" "$WORK/work.hdf" "${commands[@]}"
xdf_verify "$WORK/work.hdf" gcc-thread "$VOL/gcc-thread" "$WORK"
xdf_verify "$WORK/work.hdf" go "$VOL/go" "$WORK"

cp "$SRC" "$WORK/boot.hdf"
"$XDFTOOL" -r "$WORK/boot.hdf" read S/User-Startup "$WORK/startup" >/dev/null
echo 'Execute PKT0:go' >> "$WORK/startup"
"$XDFTOOL" "$WORK/boot.hdf" delete S/User-Startup + write "$WORK/startup" S/User-Startup
xdf_verify "$WORK/boot.hdf" S/User-Startup "$WORK/startup" "$WORK"
xdf_assert_absent "$WORK/boot.hdf" Libs powerpc.library warp.library

if [ -n "$VOLAMOS" ]; then
    cd "$VOL"
    while IFS='|' read -r program output arguments; do
        code=0
        # shellcheck disable=SC2086 # the arguments are several
        "$VOLAMOS" --no-config --cpu 68040 --ppc=emu68 --stack 200000 "./$program" $arguments \
            > "$output" < /dev/null || code=$?
        echo "volamos: $program: return code $code"
    done < "$WORK/jobs"
    python3 -I - <<'END'
import os
for name in sorted(os.listdir("out")):
    data = open(f"out/{name}", "rb").read()
    if not data or name.endswith(".uaem"):
        continue
    fnv = 0xCBF29CE484222325
    for byte in data:
        fnv = (fnv ^ byte) * 0x100000001B3 & 0xFFFFFFFFFFFFFFFF
    print(f'        ("{name}", {len(data)}, {fnv:#018x}),')
END
fi

mv "$WORK/work.hdf" "$OUT/warpos-work.hdf"
mv "$WORK/boot.hdf" "$OUT/m68k-machine-warpos.hdf"
echo "all checks passed: $OUT/m68k-machine-warpos.hdf and $OUT/warpos-work.hdf"
