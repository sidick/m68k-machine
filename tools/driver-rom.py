#!/usr/bin/env python3
"""Pack 68k drivers into one file that the board starts before DOS, or list such a file.

    driver-rom.py pack OUT FILE...     in the order in which they are to start
    driver-rom.py list FILE

The format is that of the store on the PCI bridge's board (docs/boot-modules.md section 2;
crates/machine-core/src/bootmod.rs has the same numbers).
"""
import struct
import sys
from pathlib import Path

MAGIC, NAME, ROOM = b"BMOD", 32, 0x300000


def pack(out, paths):
    names = [Path(p).name.encode("ascii") for p in paths]
    if len({n.lower() for n in names}) != len(names):
        sys.exit("error: two files with one name")
    at = 8 + (8 + NAME) * len(paths)
    table, body = b"", b""
    for name, path in zip(names, paths):
        data = Path(path).read_bytes()
        if len(name) >= NAME:
            sys.exit(f"error: the name {name.decode()} is too long")
        if data[:4] != b"\0\0\3\xf3":
            sys.exit(f"error: {path} is no Amiga program file")
        table += struct.pack(f">II{NAME}s", at + len(body), len(data), name)
        body += data + bytes(-len(data) % 4)
    store = MAGIC + struct.pack(">I", len(paths)) + table + body
    if len(store) > ROOM:
        sys.exit(f"error: {len(store)} bytes, and there is room for {ROOM}")
    Path(out).write_bytes(store)


def show(path):
    store = Path(path).read_bytes()
    if store[:4] != MAGIC:
        sys.exit(f"error: {path} is no set of drivers")
    for i in range(struct.unpack_from(">I", store, 4)[0]):
        _, size, name = struct.unpack_from(f">II{NAME}s", store, 8 + (8 + NAME) * i)
        print(f"{size:8} {name.rstrip(bytes(1)).decode()}")
    print(f"{len(store):8} in all, of {ROOM}")


if __name__ == "__main__":
    if len(sys.argv) > 3 and sys.argv[1] == "pack":
        pack(sys.argv[2], sys.argv[3:])
    elif len(sys.argv) == 3 and sys.argv[1] == "list":
        show(sys.argv[2])
    else:
        sys.exit(__doc__)
