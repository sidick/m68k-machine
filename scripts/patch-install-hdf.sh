#!/usr/bin/env bash
# Puts AmiPart and the installer of docs/install-to-disk.md on the live Workbench, in a drawer of its
# own, Install. Its other half, INSTALL/BOOT.IMG on the FAT partition, is from scripts/build-usb-image.sh.
#
#   scripts/fetch-amipart.sh; scripts/patch-install-hdf.sh [SOURCE.hdf] [OUT.hdf]
#
# From nondistribution/m68k-machine.hdf to m68k-machine-install.hdf there. The image needs Installer and ARexx, which
# an AmigaOS 3.2 has. HDF=nondistribution/m68k-machine-install.hdf scripts/build-usb-image.sh then makes the stick.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
SRC="${1:-nondistribution/m68k-machine.hdf}" OUT="${2:-nondistribution/m68k-machine-install.hdf}"
KIT=nondistribution/amipart
for f in "$SRC" "$KIT/AmiPart" "$KIT/AmiPart.info" "$KIT/LICENSES.txt"; do
    [ -f "$f" ] || { echo "error: $f not found (scripts/fetch-amipart.sh gets AmiPart)" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-install.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
for need in System/Installer Rexxc/RX System/RexxMast Libs/rexxsupport.library; do
    "$XDFTOOL" -r "$SRC" read "$need" "$TMP/need" >/dev/null || { echo "error: $SRC has no $need" >&2; exit 1; }
    rm -f "$TMP/need"
done
python3 tools/make-icon.py "$TMP/Install.info" drawer
python3 tools/make-icon.py "$TMP/Install-to-disk.info" project SYS:System/Installer \
    "APPNAME=m68k Machine" MINUSER=AVERAGE DEFUSER=AVERAGE PRETEND=FALSE LOG=FALSE NOPRINT=FALSE
cp "$SRC" "$TMP/out.hdf"
"$XDFTOOL" "$TMP/out.hdf" makedir Install + write "$TMP/Install.info" Install.info \
    + write "$KIT/AmiPart" Install/AmiPart + write "$KIT/AmiPart.info" Install/AmiPart.info \
    + write m68k/installer/Install-to-disk Install/Install-to-disk \
    + write "$TMP/Install-to-disk.info" Install/Install-to-disk.info \
    + write m68k/installer/DiskWork.rexx Install/DiskWork.rexx \
    + write m68k/installer/DiskCheck Install/DiskCheck \
    + write "$KIT/LICENSES.txt" Install/AmiPart-Licenses >/dev/null
xdf_verify "$TMP/out.hdf" Install/AmiPart "$KIT/AmiPart" "$TMP"
xdf_verify "$TMP/out.hdf" Install/Install-to-disk m68k/installer/Install-to-disk "$TMP"
xdf_verify "$TMP/out.hdf" Install/DiskCheck m68k/installer/DiskCheck "$TMP"
xdf_verify "$TMP/out.hdf" Install/DiskWork.rexx m68k/installer/DiskWork.rexx "$TMP"
mv "$TMP/out.hdf" "$OUT"
echo "==> $OUT"
