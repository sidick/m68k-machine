#!/usr/bin/env bash
# Gets the files of scripts/build-nightly-parts.sh from the release named in vm/nightly-parts.txt, into
# target/nightly-parts, and checks each against the sums there. (target/parts is what is built here.)
#
#   scripts/fetch-nightly-parts.sh
set -euo pipefail
cd "$(dirname "$0")/.."
TAG="$(sed -n 's/^release //p' vm/nightly-parts.txt)"
[ -n "$TAG" ] || { echo "error: vm/nightly-parts.txt names no release" >&2; exit 1; }
rm -rf target/nightly-parts
mkdir -p target/nightly-parts
grep -E '^[0-9a-f]{64}  ' vm/nightly-parts.txt >target/nightly-parts/SHA256SUMS
cd target/nightly-parts
for f in DRIVERS.ROM DRIVERS-LICENSES.TXT aros-disk.hdf.xz AmiPart AmiPart.info AMIPART-LICENSES.TXT; do
    grep -q "  $f\$" SHA256SUMS || { echo "error: no sum for $f" >&2; exit 1; }
    curl -fsSL --retry 3 -o "$f" "https://github.com/sidick/m68k-machine/releases/download/$TAG/$f"
    grep "  $f\$" SHA256SUMS | shasum -a 256 -c -
done
xz -d aros-disk.hdf.xz
