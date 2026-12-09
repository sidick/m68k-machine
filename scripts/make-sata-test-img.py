#!/usr/bin/env python3
"""make-sata-test-img.py -- the raw SATA test disk for SataProbe, and its
verifier (docs/pcie-library.md section 14).

  make-sata-test-img.py make   IMG   write a fresh 16 MiB image
  make-sata-test-img.py verify IMG   after a run: the guest's writes landed,
                                     and nothing else changed

The image is 32768 sectors. Byte i of sector L is (L*131 + i*7 + 13) & 0xFF,
except the first bytes of sector 0, which carry the signature SataProbe
finds the disk by. SataProbe writes sectors 1000..1007 with a different
formula; `verify` checks exactly those and that every other sector still
holds the original pattern -- a write that "worked" only in a cache, or that
landed on the wrong sectors, fails here even if the guest read it back.
The formulas must match m68k/sataprobe/sataprobe.c.
"""
import sys

SECTORS = 32768
SECTOR = 512
MAGIC = b"M68KSATA-TESTDISK-001\0"
WRITE_LBA, WRITE_SECTORS = 1000, 8


def read_pattern(lba):
    s = bytearray(((lba * 131 + i * 7 + 13) & 0xFF) for i in range(SECTOR))
    if lba == 0:
        s[: len(MAGIC)] = MAGIC
    return bytes(s)


def write_pattern(lba):
    return bytes(((lba * 37 + i * 11 + 0x5A) & 0xFF) for i in range(SECTOR))


def make(path):
    with open(path, "wb") as f:
        for lba in range(SECTORS):
            f.write(read_pattern(lba))
    print(f"wrote {path}: {SECTORS} sectors")


def verify(path):
    data = open(path, "rb").read()
    assert len(data) == SECTORS * SECTOR, f"image size changed: {len(data)}"
    bad = []
    for lba in range(SECTORS):
        got = data[lba * SECTOR:(lba + 1) * SECTOR]
        want = (write_pattern(lba) if WRITE_LBA <= lba < WRITE_LBA + WRITE_SECTORS
                else read_pattern(lba))
        if got != want:
            bad.append(lba)
    if bad:
        print(f"FAIL: {len(bad)} sector(s) wrong, first {bad[:8]}")
        sys.exit(1)
    print(f"ok: sectors {WRITE_LBA}..{WRITE_LBA + WRITE_SECTORS - 1} hold the guest's "
          f"writes and all {SECTORS - WRITE_SECTORS} other sectors are untouched")


if len(sys.argv) != 3 or sys.argv[1] not in ("make", "verify"):
    sys.exit(__doc__)
(make if sys.argv[1] == "make" else verify)(sys.argv[2])
