#!/usr/bin/env bash
# Makes the files that the public stick images need and CI cannot make, into target/parts:
#
#   DRIVERS.ROM            the 68k drivers (scripts/build-driver-rom.sh)
#   DRIVERS-LICENSES.TXT   which they are, where from, and their licences; it goes on the images
#   drivers-source.tar     the source of each, as GPL, MPL and APL ask, changes included
#   aros-disk.hdf.xz       the AROS system disk, from the nightly that the ROM is from too (assets/aros/PROVENANCE.md)
#   AmiPart, AmiPart.info, AMIPART-LICENSES.TXT   as its author built it, for the installer (scripts/fetch-amipart.sh)
#   SHA256SUMS             for vm/nightly-parts.txt
#
#   scripts/build-nightly-parts.sh TAG [AROS tree]
#
# TAG is the release of this repository that they are for (image-parts-1, ...); the texts name it. THIS
# SCRIPT UPLOADS NOTHING: docs/nightly-images.md says how. Needs the m68k toolchain and amibake's Python.
set -euo pipefail
cd "$(dirname "$0")/.."
TAG="${1:?which release, such as image-parts-1}" TREE="${2:-nondistribution/aros-20261226/aros}"
PY="${AMIBAKE_PY:-$HOME/src/amibake/.venv/bin/python}"
[ -d "$TREE" ] || { echo "error: AROS tree $TREE not found" >&2; exit 1; }
# The copy that the tests were run with: its author replaces the file of the beta, so it may not be there to fetch any more.
# These sums are of the two files in the archive that scripts/fetch-amipart.sh names, and change with it.
AMIPART_SUMS="5e451a685750522cfb28be39a451d99e8bcd780b795864ea6c3bf5fa3cf87023  AmiPart
732b14c89fb663b54bed6e945baa9ea196a90f2c62a435e0d79582dab2c00eaf  AmiPart.info"
AMIPART="${AMIPART:-nondistribution/amipart}"
for f in AmiPart AmiPart.info LICENSES.txt PROVENANCE.txt; do
    [ -s "$AMIPART/$f" ] || { echo "error: $AMIPART/$f not found; scripts/fetch-amipart.sh" >&2; exit 1; }
done
(cd "$AMIPART" && shasum -a 256 -c - >/dev/null 2>&1 <<<"$AMIPART_SUMS") ||
    { echo "error: $AMIPART has another AmiPart than the one that was tried" >&2; exit 1; }
PARTS="$PWD/target/parts"
rm -rf "$PARTS"
mkdir -p "$PARTS/drivers-source"

OUT="$PARTS/DRIVERS.ROM" SOURCES_DIR="$PARTS/drivers-source" scripts/build-driver-rom.sh
# The changes that build-usb.sh makes are in the source already. How to build it:
cp scripts/build-{driver-rom,usb,amigaports-drivers}.sh "$PARTS/drivers-source/"
{
    echo "The 68k drivers in DRIVERS.ROM"
    echo "=============================="
    echo
    echo "They are separate works of others, not part of m68k-machine. Their source, with the changes made"
    echo "to xhci.device and nvme.device, and the scripts that build them are in drivers-source.tar of the release $TAG at"
    echo "https://github.com/sidick/m68k-machine/releases/tag/$TAG"
    echo
    sed "s#$PARTS/##" "$PARTS/DRIVERS-PROVENANCE.txt"
    for f in "$PARTS"/drivers-source/LICENSES/*.TXT; do
        printf '\n\n======== %s ========\n\n' "$(basename "$f" .TXT)"
        cat "$f"
    done
} >"$PARTS/DRIVERS-LICENSES.TXT"
rm "$PARTS/DRIVERS-PROVENANCE.txt"
# shellcheck source=lib/sources.sh
. scripts/lib/sources.sh
pack_source "$PARTS/drivers-source" >"$PARTS/drivers-source.tar"
rm -r "$PARTS/drivers-source"

# Below AmigaOS's usual 0: with a Kickstart, a disk that has AmigaOS on it goes first.
"$PY" scripts/make-aros-image.py "$TREE" "$PARTS/aros-disk.hdf" --size-mb 512 --wanderer-stack 65536 --boot-pri -5
xz -T0 -k "$PARTS/aros-disk.hdf"
cp "$AMIPART/AmiPart" "$AMIPART/AmiPart.info" "$PARTS/"
{ head -1 "$AMIPART/PROVENANCE.txt"; echo; cat "$AMIPART/LICENSES.txt"; } >"$PARTS/AMIPART-LICENSES.TXT"
(cd "$PARTS" && shasum -a 256 DRIVERS.ROM DRIVERS-LICENSES.TXT drivers-source.tar aros-disk.hdf.xz \
    AmiPart AmiPart.info AMIPART-LICENSES.TXT >SHA256SUMS)
ls -l "$PARTS"
