#!/usr/bin/env bash
# PAL screens with rtgboard (docs/native-screens.md, docs/rtgboard-protocol.md section 6a). ScreenProbe opens four over an RTG
# Workbench, changes the last one's colours after drawing and scrolls it, and the pictures have to show all that:
# the chipset's own, as the driver gives it the display for them. FAKE_NATIVE=1: on the board's palette
# mode, where Picasso96 puts them with FakeNativeModes.
#
#   scripts/build-rtgboard-card.sh; scripts/test-rtgboard-native-screens.sh
#
# KEEP=DIR for the log and the pictures. BOARD="--rtgboard-format all --rtgboard-vram-mb 15" for the modes of the PC
# boards. With FAKE_NATIVE=1, BOARD="--rtgboard-format rgb565 --rtgboard-vram-mb 1" for a board where a
# palette screen lies where a 16-bit one has no room; BOARD="--rtgboard-format rgbx8888"
# for one whose Workbench has the palette too. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" SRC=nondistribution/m68k-machine.hdf FAKE_NATIVE="${FAKE_NATIVE:-}"
CC="${M68K_CC:-/opt/amiga/bin/m68k-amigaos-gcc}"
for f in "$ROM" "$SRC" "$CC"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-rtgboard-native.XXXXXX")"
trap '[ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.png "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT

"$CC" -std=c99 -O2 -Wall -Wextra -Werror -mcpu=68020 -noixemul -o "$TMP/ScreenProbe" m68k/screenprobe/screenprobe.c \
    -L"$(dirname "$CC")/../m68k-amigaos/ndk/lib/libs" -l:debug.lib -lamiga
HDF="$TMP/boot.hdf"
FAKE_NATIVE="$FAKE_NATIVE" scripts/patch-rtgboard-hdf.sh "$SRC" "$HDF" >"$TMP/patch.log" 2>&1 || { tail -5 "$TMP/patch.log" >&2; exit 1; }
"$XDFTOOL" -r "$HDF" read S/User-Startup "$TMP/user" >/dev/null
echo 'Run >NIL: Execute S:probe' >>"$TMP/user"
printf 'Wait 12\nC:ScreenProbe\n' >"$TMP/probe"
"$XDFTOOL" "$HDF" delete S/User-Startup + write "$TMP/user" S/User-Startup + write "$TMP/probe" S/probe \
    + write "$TMP/ScreenProbe" C/ScreenProbe >/dev/null

cargo build -q --release -p machine-hosted
"${CARGO_TARGET_DIR:-target}/release/machine-hosted" --rom "$ROM" --hostblk "$HDF" --rtgboard 640x480 ${BOARD:---rtgboard-format rgb565} \
    --max-frames 2400 --max-instructions 100000000000 --screenshot "$TMP/s.png" --screenshot-frame 50 --screenshot-every 50 \
    --serial-log "$TMP/serial.log" >"$TMP/host.log" 2>&1 || true

log() { tr -d '\r' <"$TMP/serial.log"; }
fail() { echo "FAIL: $1" >&2; log | grep -a "rtgboard:\|SCREENPROBE [^m]" | LC_ALL=C uniq | tail -30 | cut -c1-160 >&2; exit 1; }
[ -f "$TMP/serial.log" ] || { tail -5 "$TMP/host.log" >&2; exit 1; }
log | grep -a "SCREENPROBE .*: id" | LC_ALL=C uniq
log | grep -a "SCREENPROBE done" >/dev/null || fail "the probe did not end"
if [ -n "$FAKE_NATIVE" ]; then where='(FakeNative:.*on the card 1, switch 1'; else where='on the card 0, switch 0'; fi
[ "$(log | grep -a "SCREENPROBE [^W].*$where" | LC_ALL=C sort -u | wc -l)" -eq 4 ] || fail "not all four screens are where they belong"
! log | grep -a "REJECTED\|not committing" || fail "the board refused a mode"
python3 -I - "$FAKE_NATIVE" "$TMP"/s-*.png <<'END' || fail "the pictures are not right"
import struct, sys, zlib

def picture(path):
    data, at, body = open(path, "rb").read(), 8, b""
    while at < len(data):
        size, kind = struct.unpack(">I4s", data[at:at + 8])
        chunk = data[at + 8:at + 8 + size]
        at += 12 + size
        if kind == b"IHDR":
            width, height, depth, colour = struct.unpack(">IIBB", chunk[:10])
            assert depth == 8 and colour in (2, 6), "an unexpected kind of PNG"
        elif kind == b"IDAT":
            body += chunk
    raw, n = zlib.decompress(body), {2: 3, 6: 4}[colour]
    row, rows, at = bytearray(width * n), [], 0
    for _ in range(height):
        how, line = raw[at], bytearray(raw[at + 1:at + 1 + width * n])
        at += 1 + width * n
        for i in range(len(line)):
            a, b, c = (line[i - n] if i >= n else 0), row[i], (row[i - n] if i >= n else 0)
            p = a + b - c
            paeth = min((abs(p - v), k, v) for k, v in enumerate((a, b, c)))[2]
            line[i] = (line[i] + (0, a, b, (a + b) // 2, paeth)[how]) & 255
        rows.append(line)
        row = line
    return lambda x, y: tuple(rows[y][x * n:x * n + 3]) if y < height and x < width else None

near = lambda a, b: a is not None and all(abs(x - y) <= 8 for x, y in zip(a, b))
pen = lambda i: tuple(17 * v for v in (i * 5 & 15, i * 3 & 15, 15 - i))
def bars(at, count, width, y):
    return all(near(at(width * i // count + width // count // 2, y), pen(i)) for i in range(count))
RED, GREEN = (255, 0, 0), (0, 255, 0)
looks = {
    "PAL low, 16 colours": lambda at: bars(at, 16, 320, 100) and near(at(500, 100), pen(0)),
    "PAL high, 4 colours": lambda at: bars(at, 4, 640, 100) and near(at(630, 400), pen(0)),
    "colours changed after drawing": lambda at: all(near(at(x, y), RED) for x in (5, 300, 635) for y in (100, 478)),
    "scrolled to line 511": lambda at: near(at(300, 440), RED) and near(at(300, 452), GREEN) and near(at(300, 479), GREEN),
}
if not sys.argv[1]:
    # On the renderer's canvas: a frame around it, and a column for two of high resolution.
    LEFT, TOP, BLACK = 134, 50, (0, 0, 0)
    screen = lambda at: lambda x, y: at(LEFT + x, TOP + y)
    looks = {
        "PAL low, 16 colours": lambda at: bars(screen(at), 16, 320, 100) and near(at(740, 570), pen(0)),
        "PAL high, 4 colours": lambda at: bars(screen(at), 4, 320, 100) and near(at(740, 570), pen(0)),
        "colours changed after drawing": lambda at: all(near(at(x, y), RED) for x in (5, 300, 745) for y in (100, 478)),
        "scrolled to line 511": lambda at: near(at(300, 440), RED) and near(at(300, 520), GREEN),
    }
pictures = [picture(p) for p in sys.argv[2:]]
missing = [name for name, look in looks.items() if not any(look(at) for at in pictures)]
for name in looks:
    print(f"picture, {name}: {'MISSING' if name in missing else 'seen'}")
grey = near(pictures[-1](600, 400), (170, 170, 170))
print("picture, Workbench at the end:", "seen" if grey else "MISSING")
sys.exit(bool(missing) or not grey)
END
echo "ALL PASS: PAL screens with rtgboard${FAKE_NATIVE:+, on its palette mode}"
