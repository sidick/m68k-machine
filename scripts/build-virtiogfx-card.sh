#!/usr/bin/env bash
# Builds AmigaPorts' UNMODIFIED virtiogfx.card
# (https://github.com/AmigaPorts/virtiogfx.card, MPL-2.0): the Picasso96
# driver for QEMU's virtio-gpu that scripts/patch-virtiogfx-hdf.sh installs
# (docs/combined-roadmap.md, Phase 4, "RTG on the UEFI board").
#
# WHY BUILD IT HERE: the project's CI uploads its build as a 2-day artifact
# and publishes nothing until a tag, so there is no binary to download
# later. Their source is fetched into a scratch directory and built exactly
# as their CI builds it -- their CMake, inside the same
# amigadev/crosstools:m68k-amigaos image (it needs the P96 SDK headers and
# the CPM helpers that image carries, which is why this script, unlike
# build-amigaports-drivers.sh, does not mirror the build by hand). NOTHING from
# their tree is copied into this repository. The result is a separate,
# MPL-2.0 work that is only *run* (CLAUDE.md licensing firewall). It lands in
# nondistribution/amigaports/ (git-ignored) with a provenance file and their
# licence.
#
# Usage: build-virtiogfx-card.sh [ref]
#   ref defaults to 506cd5c, the commit first proven on this machine (the
#   Workbench-on-virtio-gpu run recorded in docs/pcie-library.md); the exact
#   commit built is recorded in virtiogfx-PROVENANCE.txt.
# Requires docker (the image is pulled on first use).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$REPO_ROOT/nondistribution/amigaports"
REF="${1:-506cd5c948d29b51f8a8c71e70effcd370ef3b8d}"
IMAGE="${AMIGADEV_IMAGE:-amigadev/crosstools:m68k-amigaos}"

command -v docker >/dev/null || { echo "error: docker not found" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-virtiogfx-card.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

git clone -q https://github.com/AmigaPorts/virtiogfx.card.git "$WORK/src"
git -C "$WORK/src" checkout -q "$REF"
git -C "$WORK/src" submodule -q update --init --recursive
COMMIT="$(git -C "$WORK/src" rev-parse HEAD)"

# Their CI's configure/build/test steps, verbatim apart from the paths.
docker run --rm -v "$WORK/src:/src" -w /src "$IMAGE" bash -euc '
    git config --global --add safe.directory /src
    cmake -S . -B build -DM68K_CPU=custom -DM68K_FPU=custom -DM68K_CRT=custom \
        -DCMAKE_BUILD_TYPE=Release >/dev/null
    cmake --build build --parallel >/dev/null
    ctest --test-dir build --output-on-failure >/dev/null
    m68k-amigaos-gcc --version | head -1 > build/compiler.txt
'

CARD="$WORK/src/build/virtiogfx.card"
MAGIC=$(od -An -t x1 -N 4 "$CARD" | tr -d ' \n')
if [ "$MAGIC" != "000003f3" ]; then
    echo "error: output is not a hunk executable (magic 0x$MAGIC)" >&2
    exit 1
fi
if ! strings "$CARD" | grep -q "virtiogfx.card"; then
    echo "error: output does not carry its library name" >&2
    exit 1
fi

mkdir -p "$OUT_DIR"
cp "$CARD" "$OUT_DIR/virtiogfx.card"
cp "$WORK/src/LICENSE" "$OUT_DIR/virtiogfx-LICENSE"
cat > "$OUT_DIR/virtiogfx-PROVENANCE.txt" <<PROV
virtiogfx.card built $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-virtiogfx-card.sh
source:   https://github.com/AmigaPorts/virtiogfx.card @ $COMMIT (MPL-2.0)
image:    $IMAGE ($(docker image inspect --format '{{.Id}}' "$IMAGE"))
compiler: $(cat "$WORK/src/build/compiler.txt")
sha256:   $(shasum -a 256 "$OUT_DIR/virtiogfx.card" | cut -d' ' -f1)
This is an UNMODIFIED build of their source, run as a separate work against
this project's own pcie.library; no file from it is part of this repository.
PROV
echo "built $OUT_DIR/virtiogfx.card ($(wc -c < "$OUT_DIR/virtiogfx.card" | tr -d ' ') bytes)"
cat "$OUT_DIR/virtiogfx-PROVENANCE.txt"
