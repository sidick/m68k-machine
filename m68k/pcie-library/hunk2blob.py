#!/usr/bin/env python3
"""hunk2blob.py -- turn pcie.library (an Amiga hunk executable) into the
flat relocatable blob the board-ROM loader consumes (docs/pcie-library.md
section 10).

The library is ROM-safe by construction (scripts/build-pcie-library.sh
checks it): exactly one CODE hunk, no DATA/BSS. Its only position
dependence is RELOC32 entries -- 32-bit words that hold an offset into the
image and need the image's load address added. The blob is therefore the
hunk's bytes plus a table of where those words are, which a few lines of
68000 in the loader can apply with no knowledge of the hunk format.

Blob layout (all big-endian longwords):
    +0   magic "PCRB"
    +4   image size in bytes (a multiple of 4)
    +8   relocation count N
    +12  offset of the library's struct Resident within the image
    +16  the image (size bytes)
    +16+size   N relocation offsets (each: byte offset of a word to fix up)

Usage: hunk2blob.py <pcie.library> <out.blob>
Fails loudly on anything it does not understand: a silently wrong blob
would relocate garbage into RAM.
"""
import struct
import sys

HUNK_HEADER, HUNK_CODE, HUNK_DATA, HUNK_BSS = 0x3F3, 0x3E9, 0x3EA, 0x3EB
HUNK_RELOC32, HUNK_SYMBOL, HUNK_DEBUG, HUNK_END = 0x3EC, 0x3F0, 0x3F1, 0x3F2
RTC_MATCHWORD = 0x4AFC


def main(src, dst):
    b = open(src, "rb").read()

    def w(i):
        return struct.unpack(">I", b[i:i + 4])[0]

    if w(0) != HUNK_HEADER:
        sys.exit("not a hunk executable")
    i = 4
    while w(i) != 0:                       # resident-library name list
        i += 4 + 4 * w(i)
    i += 4
    table, first, last = w(i), w(i + 4), w(i + 8)
    if first != 0 or last != 0:
        sys.exit("expected exactly one hunk, got %d..%d" % (first, last))
    i += 12
    # The size table: one longword per hunk, whose top two bits are memory
    # attribute flags. Both set (0xC0000000) means a further longword of
    # explicit memory attributes follows that entry.
    declared = []
    for _ in range(last - first + 1):
        entry = w(i)
        i += 4
        if entry & 0xC0000000 == 0xC0000000:
            i += 4
        declared.append(entry & 0x3FFFFFFF)

    image = None
    relocs = []
    while i < len(b):
        t = w(i) & 0x3FFFFFFF
        i += 4
        if t == HUNK_CODE:
            if image is not None:
                sys.exit("more than one CODE hunk")
            raw = w(i)
            n = raw & 0x3FFFFFFF
            i += 4
            if raw & 0xC0000000 == 0xC0000000:
                i += 4              # explicit memory attributes longword
            if i + 4 * n > len(b):
                sys.exit("CODE hunk runs past the end of the file")
            if n != declared[0]:
                sys.exit("CODE hunk is %d longwords but the header declares %d"
                         % (n, declared[0]))
            image = bytearray(b[i:i + 4 * n])
            i += 4 * n
        elif t in (HUNK_DATA, HUNK_BSS):
            sys.exit("DATA/BSS hunk present: the library is not ROM-safe")
        elif t == HUNK_RELOC32:
            while w(i) != 0:
                count, target = w(i), w(i + 4)
                if target != 0:
                    sys.exit("RELOC32 against hunk %d, expected 0" % target)
                relocs += [w(i + 8 + 4 * k) for k in range(count)]
                i += 8 + 4 * count
            i += 4
        elif t == HUNK_SYMBOL:
            while w(i) != 0:
                i += 4 + 4 * (w(i) & 0xFFFFFF) + 4
            i += 4
        elif t == HUNK_DEBUG:
            i += 4 + 4 * w(i)
        elif t == HUNK_END:
            pass
        else:
            sys.exit("unexpected hunk type 0x%X" % t)
    if image is None:
        sys.exit("no CODE hunk")
    if i != len(b):
        sys.exit("%d trailing bytes after the last hunk" % (len(b) - i))

    size = len(image)
    for r in relocs:
        if r % 2 or r + 4 > size:
            sys.exit("bad relocation offset 0x%X (image size 0x%X)" % (r, size))
    if len(set(relocs)) != len(relocs):
        sys.exit("duplicate relocation offsets")

    # The Resident: RTC_MATCHWORD at an even offset whose rt_MatchTag (the
    # following longword) is its own offset (linked at 0, unrelocated).
    found = [o for o in range(0, size - 6, 2)
             if struct.unpack(">H", image[o:o + 2])[0] == RTC_MATCHWORD
             and struct.unpack(">I", image[o + 2:o + 6])[0] == o
             and (o + 2) in relocs]
    if len(found) != 1:
        sys.exit("expected exactly one self-referencing Resident, found %r" % found)

    out = struct.pack(">4sIII", b"PCRB", size, len(relocs), found[0])
    out += bytes(image)
    out += b"".join(struct.pack(">I", r) for r in sorted(relocs))
    open(dst, "wb").write(out)
    print("blob: image %d bytes, %d relocations, Resident at +0x%X"
          % (size, len(relocs), found[0]))


if len(sys.argv) != 3:
    sys.exit(__doc__)
try:
    main(sys.argv[1], sys.argv[2])
except struct.error:
    sys.exit("truncated hunk file")
