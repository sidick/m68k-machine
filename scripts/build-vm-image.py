#!/usr/bin/env python3
"""Assemble the try-it VM disk (roadmap Phase 4): one GPT disk that boots the
UEFI board straight into AROS's Wanderer under QEMU/KVM, on x86-64 or ARM64.

    partition 1  EFI System Partition (FAT32)
                   EFI/BOOT/BOOTX64.EFI, EFI/BOOT/BOOTAA64.EFI  the board
                   M68K.CFG     interactive mode, writable disk
                   README.TXT   how to run it; how to drop in your own
                                Kickstart ROM and AmigaOS disk
                   LICENSES/    AROS (APL 1.1) notice, this project's licence
    partition 2  the AROS system disk: an Amiga RDB disk (made by
                 scripts/make-aros-image.py), served by the board to the guest

Called by scripts/build-vm-image.sh and build-usb-image.sh, which build the inputs. An output
named *.img is raw, to be written to a USB stick; any other is qcow2. Needs mtools
(mformat/mmd/mcopy) and qemu-img. Pure Python otherwise: the GPT is written
here (UEFI spec 2.10 §5.3), so no root, loop devices or Linux are needed.
"""
import argparse
import binascii
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

SECTOR = 512
MIB = 1 << 20
ESP_TYPE = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B")
# Emu68's type for an Amiga RDB disk inside a GPT partition, which AmigaPorts' sata.device
# looks for (docs/boot-modules.md). The board does not: it finds the RDB by its 'RDSK'
# signature, also in images from before 2026-12-25, which have a type of our own.
AMIGA_RDB_TYPE = uuid.UUID("3F82EEBC-87C9-4097-8165-89D6540557C0")
# "Basic data". Operating systems hide a partition of the EFI type, and a stick's has to be open to
# the user's files. Firmware goes by the FAT file system on removable disks (tried with EDK2).
DATA_TYPE = uuid.UUID("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7")
ENTRIES = 128
ENTRY_SIZE = 128


def run(*args):
    subprocess.run(args, check=True)


def make_esp(path: Path, size_mib: int, files: dict):
    with open(path, "wb") as f:
        f.truncate(size_mib * MIB)
    run("mformat", "-i", str(path), "-F", "-v", "M68KESP", "::")
    made = set()
    for dest, src in sorted(files.items()):
        parts = dest.split("/")[:-1]
        for i in range(1, len(parts) + 1):
            d = "/".join(parts[:i])
            if d not in made:
                run("mmd", "-i", str(path), "::" + d)
                made.add(d)
        run("mcopy", "-i", str(path), str(src), "::" + dest)


def gpt_entry(type_guid, part_guid, first, last, name):
    return struct.pack("<16s16sQQQ72s", type_guid.bytes_le, part_guid.bytes_le, first, last, 0,
                       name.encode("utf-16-le")[:72])


def gpt_header(current, backup, first_usable, last_usable, disk_guid, entries_lba, entries_crc):
    h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x00010000, 92, 0, 0, current, backup,
                    first_usable, last_usable, disk_guid.bytes_le, entries_lba, ENTRIES,
                    ENTRY_SIZE, entries_crc)
    crc = binascii.crc32(h) & 0xFFFFFFFF
    h = h[:16] + struct.pack("<I", crc) + h[20:]
    return h.ljust(SECTOR, b"\0")


def assemble(out_raw: Path, esp: Path, rdb: Path, seed: str, esp_type: uuid.UUID):
    # Deterministic GUIDs from a seed, so the same inputs make the same disk.
    g = lambda tag: uuid.uuid5(uuid.NAMESPACE_URL, f"m68k-machine-vm/{seed}/{tag}")
    align = MIB // SECTOR
    esp_sectors = esp.stat().st_size // SECTOR
    rdb_sectors = -(-rdb.stat().st_size // SECTOR)
    p1_first = align
    p1_last = p1_first + esp_sectors - 1
    p2_first = -(-(p1_last + 1) // align) * align
    p2_last = p2_first + rdb_sectors - 1
    entry_sectors = ENTRIES * ENTRY_SIZE // SECTOR
    total = -(-(p2_last + 1 + entry_sectors + 1) // align) * align + align
    last_usable = total - entry_sectors - 2

    entries = gpt_entry(esp_type, g("esp"), p1_first, p1_last, "EFI System")
    entries += gpt_entry(AMIGA_RDB_TYPE, g("aros"), p2_first, p2_last, "m68k-machine AROS")
    entries = entries.ljust(ENTRIES * ENTRY_SIZE, b"\0")
    ecrc = binascii.crc32(entries) & 0xFFFFFFFF

    with open(out_raw, "wb") as f:
        f.truncate(total * SECTOR)
        # Protective MBR: one 0xEE partition covering the disk.
        mbr = bytearray(SECTOR)
        size = min(total - 1, 0xFFFFFFFF)
        mbr[446:462] = struct.pack("<BBBBBBBBII", 0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF, 1, size)
        mbr[510:512] = b"\x55\xAA"
        f.seek(0)
        f.write(mbr)
        f.seek(SECTOR)
        f.write(gpt_header(1, total - 1, align, last_usable, g("disk"), 2, ecrc))
        f.seek(2 * SECTOR)
        f.write(entries)
        f.seek((total - 1 - entry_sectors) * SECTOR)
        f.write(entries)
        f.seek((total - 1) * SECTOR)
        f.write(gpt_header(total - 1, 1, align, last_usable, g("disk"), total - 1 - entry_sectors,
                           ecrc))
        for first, src in ((p1_first, esp), (p2_first, rdb)):
            f.seek(first * SECTOR)
            with open(src, "rb") as s:
                while chunk := s.read(MIB):
                    f.write(chunk)
    return total


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--efi-x64", type=Path, required=True)
    ap.add_argument("--efi-aa64", type=Path, required=True)
    ap.add_argument("--rdb", type=Path, required=True, help="the AROS RDB disk image")
    ap.add_argument("--extra", action="append", default=[], metavar="ESP_PATH=FILE",
                    help="another file for the ESP (README, licences, config)")
    ap.add_argument("--esp-mib", type=int, default=64)
    ap.add_argument("--seed", default="1")
    ap.add_argument("--visible", action="store_true",
                    help="have operating systems show the first partition, for a USB stick")
    ap.add_argument("out", type=Path, help="output, .qcow2 or .img")
    a = ap.parse_args()

    files = {"EFI/BOOT/BOOTX64.EFI": a.efi_x64, "EFI/BOOT/BOOTAA64.EFI": a.efi_aa64}
    for e in a.extra:
        dest, src = e.split("=", 1)
        files[dest] = Path(src)
    with tempfile.TemporaryDirectory() as tmp:
        esp = Path(tmp) / "esp.img"
        make_esp(esp, a.esp_mib, files)
        raw = Path(tmp) / "disk.raw"
        total = assemble(raw, esp, a.rdb, a.seed, DATA_TYPE if a.visible else ESP_TYPE)
        if a.out.suffix == ".img":
            shutil.copyfile(raw, a.out)
        else:
            run("qemu-img", "convert", "-q", "-c", "-f", "raw", "-O", "qcow2", str(raw), str(a.out))
    print(f"{a.out}: {total * SECTOR >> 20} MiB virtual, {a.out.stat().st_size >> 20} MiB on disk",
          file=sys.stderr)


if __name__ == "__main__":
    main()
