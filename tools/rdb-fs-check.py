#!/usr/bin/env python3
"""For scripts/test-hostblk-filesystems.sh: file systems in an RDB, and what the boot ROM made of them.

make OUT        an executable with everything the loader knows: several hunks, one of them BSS and one
                for chip memory, RELOC32 and both kinds of RELOC32SHORT, symbols, debug and name hunks
check FILE DUMP whether the segments in DUMP (m68k/segdump/segdump.c) are FILE as LoadSeg() would load it
damage DISK N   changes the first file system's blocks in DISK, in the way number N, with good sums
"""
import random
import struct
import sys

HEADER, NAME, CODE, DATA, BSS, RELOC32 = 0x3F3, 0x3E8, 0x3E9, 0x3EA, 0x3EB, 0x3EC
SYMBOL, DEBUG, END, DREL32, RELOC32SHORT = 0x3F0, 0x3F1, 0x3F2, 0x3F7, 0x3FC


def longs(*values):
    return struct.pack(">%dI" % len(values), *values)


def make():
    r = random.Random(1)
    sizes = [3000, 700, 513, 0, 40]  # longwords
    kinds = [CODE, DATA, BSS, DATA, DATA]
    out = longs(HEADER, 0, len(sizes), 0, len(sizes) - 1)
    out += longs(sizes[0], sizes[1] | 1 << 30, sizes[2] | 1 << 31, sizes[3], sizes[4] | 3 << 30, 0x10001)
    for n, (size, kind) in enumerate(zip(sizes, kinds)):
        out += longs(NAME, 1) + b"part"
        if kind == BSS:
            out += longs(BSS, size, END)
            continue
        out += longs(kind, size) + r.randbytes(4 * size)
        if size > 8:
            places = r.sample(range(0, size * 2 - 1), min(size // 4, 400))
            places = [2 * p for p in places if p % 3 == 0]  # apart, so that none overlaps the next
            third = len(places) // 3
            out += longs(RELOC32)
            for target in (0, 4):
                part = places[: third // 2] if target else places[third // 2 : third]
                if part:
                    out += longs(len(part), target, *part)
            out += longs(0)
            for kind_short, part in ((RELOC32SHORT, places[third : 2 * third]), (DREL32, places[2 * third :])):
                words = []
                for target, some in ((2, part[::2]), (1, part[1::2])):
                    if some:
                        words += [len(some), target, *some]
                words.append(0)
                words += [0] * (len(words) % 2)
                out += longs(kind_short) + struct.pack(">%dH" % len(words), *words)
        out += longs(SYMBOL, 2) + b"a_symbol" + longs(4, 0)
        out += longs(DEBUG, 3) + r.randbytes(12) + longs(END)
    return out


def load(data, addresses):
    """The hunks of an executable, loaded to these addresses."""
    at = 0

    def long():
        nonlocal at
        at += 4
        return struct.unpack_from(">I", data, at - 4)[0]

    assert (long(), long()) == (HEADER, 0)
    count = long()
    assert (long(), long()) == (0, count - 1)
    hunks = []
    for _ in range(count):
        size = long()
        if size >> 30 == 3:
            long()
        hunks.append(bytearray(4 * (size & 0x3FFFFFFF)))
    assert len(addresses) == count, "%d segments, not %d" % (len(addresses), count)
    for hunk in hunks:
        while (kind := long() & 0x3FFFFFFF) != END:
            if kind in (CODE, DATA):
                size = 4 * long()
                hunk[:size] = data[at : at + size]
                at += size
            elif kind == BSS:
                long()
            elif kind in (NAME, DEBUG):
                size = 4 * long()
                at += size
            elif kind == SYMBOL:
                while size := long():
                    at += 4 * size + 4
            elif kind in (RELOC32, RELOC32SHORT, DREL32):
                step, form = (4, ">I") if kind == RELOC32 else (2, ">H")

                def number():
                    nonlocal at
                    at += step
                    return struct.unpack_from(form, data, at - step)[0]

                while n := number():
                    base = addresses[number()]
                    for _ in range(n):
                        offset = number()
                        value = struct.unpack_from(">I", hunk, offset)[0] + base
                        struct.pack_into(">I", hunk, offset, value & 0xFFFFFFFF)
                at = (at + 3) & ~3
            else:
                raise SystemExit("hunk %x?" % kind)
    return hunks


def check(data, dump):
    addresses, contents, at = [], [], 0
    while at < len(dump):
        address, size = struct.unpack_from(">II", dump, at)
        addresses.append(address)
        contents.append(dump[at + 8 : at + 8 + size])
        at += 8 + size
    for n, (want, got) in enumerate(zip(load(data, addresses), contents)):
        assert len(got) == len(want), "hunk %d has %d bytes, not %d" % (n, len(got), len(want))
        for i in range(0, len(want), 4):
            assert want[i : i + 4] == got[i : i + 4], "hunk %d differs at %d" % (n, i)
    print("%d hunks, %d bytes, as they should be" % (len(contents), sum(map(len, contents))))


def damage(path, n):
    r = random.Random(n)
    with open(path, "r+b") as disk:
        area = bytearray(disk.read(512 * 512))
        get = lambda block, at: struct.unpack_from(">I", area, 512 * block + at)[0]

        def put(block, at, value, keep_sum=False):
            struct.pack_into(">I", area, 512 * block + at, value & 0xFFFFFFFF)
            if not keep_sum:
                struct.pack_into(">I", area, 512 * block + 8, 0)
                total = sum(struct.unpack_from(">128I", area, 512 * block))
                struct.pack_into(">I", area, 512 * block + 8, -total & 0xFFFFFFFF)

        header = get(0, 32)
        first = get(header, 72)
        blocks = [first]
        while (following := get(blocks[-1], 16)) != 0xFFFFFFFF:
            blocks.append(following)
        some = r.choice(blocks)
        if n == 0:
            what = "a wrong sum"; put(some, 100, get(some, 100) ^ 1, True)
        elif n == 1:
            what = "the last block missing"; put(blocks[-2], 16, 0xFFFFFFFF)
        elif n == 2:
            what = "blocks in a circle"; put(blocks[-1], 16, first)
        elif n == 3:
            what = "headers in a circle"; put(header, 16, header)
        elif n == 4:
            what = "a block outside the disk"; put(some, 16, 0x7FFFFFF0)
        elif n == 5:
            what = "no blocks"; put(header, 72, 0xFFFFFFFF)
        elif n == 6:
            what = "a hunk larger than memory"; put(first, 20 + 5 * 4, 0x3FFFFFFF)
        elif n == 7:
            what = "very many hunks"; put(first, 20 + 2 * 4, 0xFFFFFFFF); put(first, 20 + 4 * 4, 0xFFFFFFFE)
        elif n == 8:
            what = "a header block that says it is longer than a block"; put(header, 4, 0xFFFFFFFF)
        elif n % 2:
            at = 20 + 4 * r.randrange(12)
            what = "byte %d changed" % at; put(first, at, r.choice([0, 1, 0x7FFFFFFF, 0xFFFFFFFF, r.getrandbits(32)]))
        else:
            # The end of a hunk, where the numbers for relocation are.
            some = r.choice(blocks[-6:]); at = 20 + 4 * r.randrange(123)
            what = "block %d, byte %d changed" % (some, at); put(some, at, r.getrandbits(32))
        disk.seek(0)
        disk.write(area)
    print(what)


if __name__ == "__main__":
    what, *rest = sys.argv[1:]
    if what == "make":
        open(rest[0], "wb").write(make())
    elif what == "check":
        check(open(rest[0], "rb").read(), open(rest[1], "rb").read())
    elif what == "damage":
        damage(rest[0], int(rest[1]))
