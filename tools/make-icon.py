#!/usr/bin/env python3
"""Writes a plain Workbench icon of our own (a .info file).

    make-icon.py OUT.info drawer
    make-icon.py OUT.info project DEFAULT-TOOL [TOOLTYPE...]

The format, and the picture, are those of tools/rtgboard/make_monitor_info.py.
"""
import pathlib
import struct
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / "rtgboard"))
import make_monitor_info as base  # noqa: E402

DRAWER, PROJECT = 2, 4  # do_Type
HERE = 0x0000000C  # a pointer that is not zero: its data follows


def text(value):
    data = value.encode("latin-1") + b"\0"
    return struct.pack(">I", len(data)) + data


def icon(kind, default_tool="", tooltypes=()):
    free = base.NO_ICON_POSITION - (1 << 32)
    out = struct.pack(">HH", base.MAGIC, 1) + base.build_gadget()
    out += struct.pack(">BxIIiiIII", kind, HERE if default_tool else 0, HERE if tooltypes else 0,
                       free, free, HERE if kind == DRAWER else 0, 0, 0)
    assert len(out) == 78
    if kind == DRAWER:
        # struct NewWindow of 48 bytes, and where the drawer is scrolled to
        out += struct.pack(">hhhhBBIIIIIIIhhHHH", 60, 40, 400, 140, 255, 255, 0, 0x0240027F, 0, 0, 0, 0, 0,
                           90, 40, 65535, 65535, 1) + struct.pack(">ii", 0, 0)
    out += base.build_image()
    if default_tool:
        out += text(default_tool)
    if tooltypes:
        out += struct.pack(">I", (len(tooltypes) + 1) * 4) + b"".join(text(t) for t in tooltypes)
    return out


def main(args):
    if args[1:] == ["drawer"]:
        data = icon(DRAWER)
    elif len(args) >= 3 and args[1] == "project":
        data = icon(PROJECT, args[2], args[3:])
    else:
        sys.exit(__doc__)
    pathlib.Path(args[0]).write_bytes(data)


main(sys.argv[1:])
