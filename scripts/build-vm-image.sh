#!/usr/bin/env bash
# Build the try-it VM image (roadmap Phase 4): target/vm/m68k-machine.qcow2
# plus its run scripts and README. See scripts/build-vm-image.py for the
# disk layout and vm/README.TXT for what a user gets.
#
# Usage: scripts/build-vm-image.sh [AROS userland tree]
#   The tree is the aros68k recipe's `dir` output (tools/amibake/aros.toml),
#   default nondistribution/aros-20261226/aros. Needs: amibake's venv (amitools),
#   mtools, qemu-img, rustup targets x86_64-unknown-uefi and
#   aarch64-unknown-uefi.
set -euo pipefail
cd "$(dirname "$0")/.."
TREE="${1:-nondistribution/aros-20261226/aros}"
PY="${AMIBAKE_PY:-$HOME/src/amibake/.venv/bin/python}"
OUT=target/vm
[ -d "$TREE" ] || { echo "error: AROS tree $TREE not found" >&2; exit 1; }
mkdir -p "$OUT"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/vm-image.XXXXXX")"; trap 'rm -rf "$TMP"' EXIT

cargo build -q --release -p board-qemu-q35 --target x86_64-unknown-uefi
cargo build -q --release -p board-qemu-q35 --target aarch64-unknown-uefi
# Room for the user's own files beyond the system's ~130 MiB.
"$PY" scripts/make-aros-image.py "$TREE" "$TMP/aros.hdf" --size-mb 512 --wanderer-stack 65536
python3 -I scripts/build-vm-image.py \
    --efi-x64 target/x86_64-unknown-uefi/release/board-qemu-q35.efi \
    --efi-aa64 target/aarch64-unknown-uefi/release/board-qemu-q35.efi \
    --rdb "$TMP/aros.hdf" \
    --extra "M68K.CFG=vm/M68K.CFG" \
    --extra "README.TXT=vm/README.TXT" \
    --extra "LICENSES/NOTICE.TXT=vm/NOTICE.TXT" \
    --extra "LICENSES/LICENSE-AROS.TXT=assets/aros/LICENSE" \
    --extra "LICENSES/LICENSE-MIT.TXT=LICENSE-MIT" \
    --extra "LICENSES/LICENSE-APACHE.TXT=LICENSE-APACHE" \
    "$OUT/m68k-machine.qcow2"
cp vm/README.TXT vm/run-x86_64.sh vm/run-aarch64.sh vm/vnc.sh "$OUT/"
mkdir -p "$OUT/LICENSES"
cp vm/NOTICE.TXT "$OUT/LICENSES/"; cp assets/aros/LICENSE "$OUT/LICENSES/LICENSE-AROS.TXT"
cp LICENSE-MIT LICENSE-APACHE "$OUT/LICENSES/"
echo "==> $OUT: $(ls "$OUT" | tr '\n' ' ')"
