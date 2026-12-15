#!/usr/bin/env bash
# Fetches Emu68-tools' UNMODIFIED, prebuilt ListDeviceTree
# (https://github.com/michalsc/Emu68-tools, MPL-2.0) so it can be run as an
# oracle against this project's devicetree.resource
# (docs/devicetree-resource.md section 7). ListDeviceTree calls none of the
# resource's functions. It walks the public structures (section 2a)
# directly, so it checks the layout rather than the calls.
#
# Same arrangement as build-emu68-virtionet.sh and build-emu68-sata.sh: a
# separate MPL-2.0 work that is only *run* (CLAUDE.md licensing firewall),
# landing in the git-ignored nondistribution/emu68/ with a PROVENANCE file.
# Nothing from it is copied into this repository. This one is their own
# release build, not compiled here, so both the release archive and the
# binary are pinned by SHA-256.
#
# Usage: fetch-emu68-listdevicetree.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$REPO_ROOT/nondistribution/emu68"

RELEASE=v1.1
URL="https://github.com/michalsc/Emu68-tools/releases/download/$RELEASE/Emu68-tools.zip"
ZIP_SHA256=d8386650d9f6094a0b858fc62619c58188acf2037b98a55452a5331d29f6ec1a
BIN_SHA256=aa6be9e8a1d3ee47fe1e1721d49070264b9000c42cc5ae3bbe1605c7361b1322

TMP="$(mktemp -d "${TMPDIR:-/tmp}/fetch-listdevicetree.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }

echo "==> fetching $URL"
curl -fsSL -o "$TMP/Emu68-tools.zip" "$URL"
got="$(sha256 "$TMP/Emu68-tools.zip")"
[ "$got" = "$ZIP_SHA256" ] || {
    echo "error: release archive SHA-256 $got, expected $ZIP_SHA256" >&2
    exit 1
}
unzip -q "$TMP/Emu68-tools.zip" ListDeviceTree/ListDeviceTree -d "$TMP/x"
got="$(sha256 "$TMP/x/ListDeviceTree/ListDeviceTree")"
[ "$got" = "$BIN_SHA256" ] || {
    echo "error: ListDeviceTree SHA-256 $got, expected $BIN_SHA256" >&2
    exit 1
}
# A hunk executable starts with HUNK_HEADER ($000003F3).
[ "$(head -c 4 "$TMP/x/ListDeviceTree/ListDeviceTree" | xxd -p)" = "000003f3" ] || {
    echo "error: ListDeviceTree is not a hunk executable" >&2
    exit 1
}

mkdir -p "$OUT_DIR"
cp "$TMP/x/ListDeviceTree/ListDeviceTree" "$OUT_DIR/ListDeviceTree"
cat > "$OUT_DIR/listdevicetree-PROVENANCE.txt" <<EOF
ListDeviceTree fetched $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/fetch-emu68-listdevicetree.sh
source:  $URL (Emu68-tools $RELEASE, MPL-2.0)
archive: sha256 $ZIP_SHA256
binary:  sha256 $BIN_SHA256
This is their UNMODIFIED release build, run as a separate work against this
project's own devicetree.resource; no file from it is part of this repository.
EOF
echo "==> $OUT_DIR/ListDeviceTree ($(wc -c < "$OUT_DIR/ListDeviceTree" | tr -d ' ') bytes), provenance recorded"
echo "all checks passed"
