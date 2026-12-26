#!/usr/bin/env bash
# Rebuilds assets/system-rom/system-diagrom.bin from m68k/system-rom/system-diagrom.s, the
# system board's ROM, which starts those of its functions (docs/system-board.md). By hand after a
# change; the built file is committed, and machine-core embeds it (sysboard.rs).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC="$REPO_ROOT/m68k/system-rom/system-diagrom.s"
OUT_DIR="$REPO_ROOT/assets/system-rom"
OUT="$OUT_DIR/system-diagrom.bin"

VASM="${VASM:-vasmm68k_mot}"
if ! command -v "$VASM" >/dev/null 2>&1; then
    if [ -x /opt/amiga/bin/vasmm68k_mot ]; then
        VASM=/opt/amiga/bin/vasmm68k_mot
    else
        echo "error: vasmm68k_mot not found on PATH or at /opt/amiga/bin; set \$VASM" >&2
        exit 1
    fi
fi

mkdir -p "$OUT_DIR"

# -Fbin: flat binary, no hunk/object wrapper. -m68000: this ROM must run
# correctly on whatever CPU model the guest is configured with, including
# the plain 68000 default (identical reasoning to
# scripts/build-hostblk-rom.sh).
"$VASM" -Fbin -m68000 -o "$OUT" "$SRC"

SIZE=$(wc -c < "$OUT" | tr -d ' ')
echo "built $OUT ($SIZE bytes)"

# Sanity check this script and sysboard.rs's embedded-ROM offset math agree on
# where the ROM starts within the board's window (scripts/build-hostblk-rom.sh's
# identical check for its own ROM_BASE).
if ! grep -q "pub const ROM_BASE: u32 = 0x1000;" "$REPO_ROOT/crates/machine-core/src/sysboard.rs"; then
    echo "warning: sysboard.rs's ROM_BASE no longer matches this script's expectation (0x1000) -- check sysboard.rs and this comment together" >&2
fi
