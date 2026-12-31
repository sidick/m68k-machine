#!/usr/bin/env bash
# Fetches AmiPart, John Hertell's partition editor (MIT, https://github.com/ChuckyGang/AmiPart), as its author built it,
# into the git-ignored nondistribution/amipart/. The installer on the live Workbench needs it (docs/install-to-disk.md).
#
# It has to be 1.1, as 1.0 cannot make a partition of the type 0x76, and of that there is only a beta: its author
# replaces the file with every change, and then this stops. Try the new one with scripts/test-install.sh and put its
# checksum here, or ARCHIVE=FILE takes one that you have. Once 1.1 is released, its address does not change any more.
# Not built here: with the GCC of /opt/amiga (6.5.0b) it crashes at its start; its author uses another.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
URL=https://github.com/ChuckyGang/AmiPart/releases/download/latest/AmiPart.lha
SHA=d5f723ba9486c70d50eed2cae619894174b9f61c63960ef7baf45112decc6fba # 1.1 Beta1 of 2026-12-28, commit ae4716d
OUT="${OUT_DIR:-nondistribution/amipart}"
command -v lha >/dev/null || { echo "error: lha not found" >&2; exit 1; }
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fetch-amipart.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
if [ -n "${ARCHIVE:-}" ]; then cp "$ARCHIVE" "$WORK/AmiPart.lha"; else curl -fsSL -o "$WORK/AmiPart.lha" "$URL"; fi
echo "$SHA  $WORK/AmiPart.lha" | shasum -a 256 -c - >/dev/null 2>&1 ||
    { echo "error: not the AmiPart that was tried with this; the top of $0 says what to do" >&2; exit 1; }
mkdir "$WORK/x"
(cd "$WORK/x" && lha xq ../AmiPart.lha >/dev/null)
mkdir -p "$OUT"
cp "$WORK/x/AmiPart" "$WORK/x/AmiPart.info" "$OUT/"
# Its licence, and that of the pfs3aio inside it, are the last part of its README.
sed -n '/^## License/,$p' "$WORK/x/README.md" >"$OUT/LICENSES.txt"
grep -q "MIT License" "$OUT/LICENSES.txt" && grep -q "Michiel Pelt" "$OUT/LICENSES.txt" ||
    { cat "$WORK/x/pfs3aio-LICENSE.txt"; echo "error: the licences are not where they were" >&2; exit 1; }
echo "AmiPart 1.1 Beta1 of 2026-12-28 with pfs3aio 3.1 inside, unmodified, from $URL (sha256 $SHA)
pfs3aio, if it is here, is Toni Wilen's (4-clause BSD), for scripts/test-q35-blank-disk.sh." >"$OUT/PROVENANCE.txt"
echo "==> $OUT/AmiPart"
