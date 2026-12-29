#!/usr/bin/env python3
"""Build ENVARC:Sys/ScreenMode.prefs, which steers Workbench onto a mode of
rtgboard's: 640x480 with 16 bits, if no other is given.

FORMAT: byte-for-byte the shape of amirfb's known-good template
(tools/screenmode-amirfb-800x600-16bit.prefs -- written by the OS's own
ScreenMode Prefs editor "Save", not hand-built): FORM/PREF containing
PRHD (6 zero bytes) and SCRM (struct ScreenModePrefs: 4 reserved ULONGs,
DisplayID, Width=0xFFFF, Height=0xFFFF meaning "the mode's own default
dimensions", Depth, Control=1).

DISPLAYID: the upper half and bit 12 are the driver's, by the size
(display_id in m68k/rtgboard-card/rtgboard_card.c, which says them on
serial: 0x60001000 for 640x480). Picasso96 adds the format: 0x000 for 8
bits, 0x102 for R5G6B5, 0x303 for B8G8R8A8. If that ever changes, the
failure is loud: Workbench falls back to a native mode, and the end-to-end
tests see a picture of another size.

Usage: make_screenmode_prefs.py <output-path> [display-id-hex] [depth]
"""
import struct
import sys

RTG_DISPLAY_ID = 0x60001102
RTG_DEPTH = 16


def chunk(tag, body):
    padded = body if len(body) % 2 == 0 else body + b"\x00"
    return tag.encode("ascii") + struct.pack(">I", len(body)) + padded


def build(display_id, depth):
    prhd = chunk("PRHD", b"\x00" * 6)
    scrm = chunk("SCRM", struct.pack(
        ">IIIIIHHHH",
        0, 0, 0, 0,          # smp_Reserved[4]
        display_id,
        0xFFFF, 0xFFFF,      # Width/Height: the mode's own defaults
        depth,
        0x0001,              # Control (matches the OS-written template)
    ))
    body = b"PREF" + prhd + scrm
    return b"FORM" + struct.pack(">I", len(body)) + body


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit(__doc__)
    display_id = int(sys.argv[2], 16) if len(sys.argv) > 2 else RTG_DISPLAY_ID
    depth = int(sys.argv[3]) if len(sys.argv) > 3 else RTG_DEPTH
    data = build(display_id, depth)
    with open(sys.argv[1], "wb") as f:
        f.write(data)
    print(f"wrote {sys.argv[1]}: {len(data)} bytes, "
          f"DisplayID=0x{display_id:08x}, depth={depth}")
