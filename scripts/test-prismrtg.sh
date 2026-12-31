#!/usr/bin/env bash
# rtgboard.card in PrismRTG instead of Picasso96 (docs/rtgboard-protocol.md section 9a), in the hosted runner: Workbench opens
# on the board, and PrismBench, PrismRTG's own test, compares what every drawing call leaves there, with 8 and 32 bits.
#
#   scripts/build-rtgboard-card.sh; scripts/test-prismrtg.sh
#
# PrismRTG (GPL-3.0) is fetched once, as its author built it, into target/prismrtg. KICKSTART_ROM= and SRC= for another
# ROM and disk. CARD=FILE for another build of the driver. KEEP=DIR for the logs and the picture.
# Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
VERSION=1.5b13 TAG=v1.5-beta13 SHA256=ae5846830906bcf96d35c55eaa65cd5609950ac70661167e899fa667ce9526cf
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" SRC="${SRC:-nondistribution/m68k-machine.hdf}"
CARD="${CARD:-m68k/rtgboard-card/rtgboard.card}"
for f in "$ROM" "$SRC" "$CARD"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-prismrtg.XXXXXX")"
trap '[ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.png "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $1" >&2; grep "rtgboard:" "$TMP/host.log" | tail -5 >&2 || true; tail -n 15 "$TMP"/bench*.log >&2 2>/dev/null || true; exit 1; }

ADF="target/prismrtg/PrismRTG-$VERSION.adf"
if [ ! -f "$ADF" ]; then
    mkdir -p target/prismrtg
    curl -fsSL -o "$TMP/prism.adf" "https://github.com/lainejones/PrismRTG/releases/download/$TAG/PrismRTG-$VERSION.adf"
    mv "$TMP/prism.adf" "$ADF"
fi
echo "$SHA256  $ADF" | shasum -a 256 -c - >/dev/null || { echo "error: $ADF is not the PrismRTG that is pinned" >&2; exit 1; }
for f in PrismD PrismBench Prism Prism.info Drivers/P96.driver; do
    "$XDFTOOL" -r "$ADF" read "$f" "$TMP/${f##*/}" >/dev/null
done

HDF="$TMP/boot.hdf"
cp "$SRC" "$HDF"
has() { "$XDFTOOL" -r "$HDF" list "$1" >/dev/null 2>&1; }
# The two do not go together: Picasso96's monitor and library out.
for f in Devs/Monitors/Graffity Devs/Monitors/Graffity.info Devs/Picasso96Settings Libs/Picasso96/rtg.library Libs/Picasso96API.library \
    Prefs/Env-Archive/Sys/ScreenMode.prefs; do
    ! has "$f" || "$XDFTOOL" "$HDF" delete "$f" >/dev/null
done
for d in Libs/Picasso96 Libs/Prism; do has "$d" || "$XDFTOOL" "$HDF" makedir "$d" >/dev/null; done
printf 'BOARD=P96\nP96CARD=LIBS:Picasso96/rtgboard.card\n' >"$TMP/prefs"
python3 tools/rtgboard/make_screenmode_prefs.py "$TMP/mode" 0x7A000302 8 >/dev/null
touch "$TMP/user"
if has S/User-Startup; then
    "$XDFTOOL" -r "$HDF" read S/User-Startup "$TMP/user" >/dev/null
    "$XDFTOOL" "$HDF" delete S/User-Startup >/dev/null
fi
echo 'Run >NIL: Execute S:bench' >>"$TMP/user"
printf '%s\n' 'Wait 15' 'C:PrismBench >SYS:bench32.log MODEID=$7A000302' 'C:PrismBench >SYS:bench8.log MODEID=$7A000002' \
    'Echo >SYS:finished "yes"' >"$TMP/bench"
"$XDFTOOL" "$HDF" write "$CARD" Libs/Picasso96/rtgboard.card + write "$TMP/P96.driver" Libs/Prism/P96.driver \
    + write "$TMP/PrismD" C/PrismD + write "$TMP/PrismBench" C/PrismBench + write "$TMP/Prism" Devs/Monitors/Prism \
    + write "$TMP/Prism.info" Devs/Monitors/Prism.info + write "$TMP/prefs" Prefs/Env-Archive/Prism.prefs \
    + write "$TMP/mode" Prefs/Env-Archive/Sys/ScreenMode.prefs + write "$TMP/user" S/User-Startup + write "$TMP/bench" S/bench >/dev/null

cargo build -q --release -p machine-hosted
# The exit status is that of the limit of frames; what counts is on the disk and in the log.
"${CARGO_TARGET_DIR:-target}/release/machine-hosted" --rom "$ROM" --hostblk "$HDF" --hostblk-writable --rtgboard 800x600 \
    --rtgboard-format "${FORMAT:-rgbx8888}" --cpu-speed max --max-frames 9000 --screenshot "$TMP/workbench.png" --screenshot-frame 650 \
    >"$TMP/host.log" 2>&1 || true
has finished || fail "PrismBench has not finished"
grep -q "SetGC 800x600 committed: APPLIED, depth 32" "$TMP/host.log" || fail "the board did not get the 32-bit mode"
for bits in 32 8; do
    log="$TMP/bench$bits.log"
    "$XDFTOOL" -r "$HDF" type "bench$bits.log" >"$log"
    checks=$(grep -c "check.*: 0 wrong of" "$log" || true)
    [ "$checks" -ge 13 ] && ! grep "wrong of" "$log" | grep -qv ": 0 wrong of" || fail "drawing with $bits bits"
    echo "$bits bits: $checks comparisons, 0 wrong"
done
echo "ALL PASS: rtgboard.card in PrismRTG"
