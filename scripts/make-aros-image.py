#!/usr/bin/env python3
"""Build a bootable AROS system disk (RDB + one classic FFS partition) from the
host-directory tree amibake's `aros68k` recipe emits (`output = ["dir"]`;
metadata lives in `<name>.uaem` sidecars: "<flags> <date> <time> <comment>").

Why not amibake's own hdf output: the AROS nightly ships names longer than
FFS's 30 characters, so amibake must emit `DOS\\7` (long-name FFS), which
AROS's afs.handler mounts but cannot read (docs/storage.md, "Booting AROS from
an AROS-built image"). This builds `DOS\\3` (FFS, international) instead and
SKIPS the few over-long names (fonts, in practice), reporting each one.

Run with amibake's venv python (it carries amitools):
    ~/src/amibake/.venv/bin/python scripts/make-aros-image.py TREE OUT.hdf [--size-mb N]
"""
import argparse
import sys
from pathlib import Path

import amitools.fs.DosType as DosType
from amitools.fs.ADFSVolume import ADFSVolume
from amitools.fs.blkdev.BlkDevFactory import BlkDevFactory
from amitools.fs.blkdev.HDFBlockDevice import HDFBlockDevice
from amitools.fs.block.rdb.PartitionBlock import PartitionBlock
from amitools.fs.FSString import FSString
from amitools.fs.MetaInfo import MetaInfo
from amitools.fs.ProtectFlags import ProtectFlags
from amitools.fs.rdb.RDisk import RDisk
from amitools.fs.RootMetaInfo import RootMetaInfo
from amitools.fs.TimeStamp import TimeStamp

MAX_NAME = 30  # FFS file name limit

# amitools 0.8.1: HDFBlockDevice lacks the num_blks pass-through partitions need
# (same workaround as amibake's emit/hdf.py).
if "num_blks" not in HDFBlockDevice.read_block.__code__.co_varnames:
    HDFBlockDevice.read_block = lambda self, n, num_blks=1: self.img_file.read_blk(n, num_blks=num_blks)
    HDFBlockDevice.write_block = lambda self, n, d, num_blks=1: self.img_file.write_blk(n, d, num_blks=num_blks)

EPOCH = TimeStamp(0, 0, 0)


def sidecar(path: Path):
    """(protection, comment) from a .uaem sidecar, defaults if absent."""
    side = path.with_name(path.name + ".uaem")
    prot, comment = 0, None
    if side.is_file():
        text = side.read_text(errors="replace").rstrip("\n")
        parts = text.split(" ", 3)
        if parts and len(parts[0]) == 8:
            pf = ProtectFlags()
            pf.parse(parts[0])
            prot = pf.mask
        if len(parts) == 4 and parts[3].strip():
            comment = FSString(parts[3].strip())
    return prot, comment


def wanderer_stack(script: bytes, size: int) -> bytes:
    """AROS's Wanderer detaches itself into a new process whose stack is the
    calling CLI's default (cli_DefaultStack; CreateNewProc's 8 KiB floor
    otherwise), and 8 KiB overflows when it opens a drawer: free memory is
    trampled and the machine dies ("Corrupt memory list"). Reproduced on
    Copperline and Amiberry too: AROS's bug, not ours. `Stack` sets the
    CLI default the detached process inherits (docs/vm-image.md)."""
    lines = script.split(b"\n")
    hits = [i for i, l in enumerate(lines) if l.strip() == b"WANDERER:Wanderer"]
    if len(hits) != 1:
        sys.exit(f"--wanderer-stack: expected one WANDERER:Wanderer line, found {len(hits)}")
    i = hits[0]
    indent = lines[i][: len(lines[i]) - len(lines[i].lstrip())]
    lines.insert(i, indent + b"Stack %d" % size)
    print(f"S/Startup-Sequence: Stack {size} before WANDERER:Wanderer", file=sys.stderr)
    return b"\n".join(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("tree", type=Path)
    ap.add_argument("out", type=Path)
    ap.add_argument("--size-mb", type=int, default=0)
    ap.add_argument("--volume", default="AROS")
    ap.add_argument("--wanderer-stack", type=int, default=0, metavar="BYTES",
                    help="insert `Stack BYTES` before S:Startup-Sequence's WANDERER:Wanderer line")
    ap.add_argument("--boot-pri", type=int, default=0, metavar="N",
                    help="the partition's boot priority; below 0, a disk with AmigaOS goes first")
    args = ap.parse_args()

    entries, skipped = [], []
    for p in sorted(args.tree.rglob("*")):
        if p.name.endswith(".uaem"):
            continue
        rel = p.relative_to(args.tree)
        if any(len(part) > MAX_NAME for part in rel.parts):
            skipped.append(str(rel))
            continue
        entries.append((rel, p))
    total = sum(p.stat().st_size for _, p in entries if p.is_file())
    size_mb = args.size_mb or int(total * 1.4 / 2**20) + 8

    blk = BlkDevFactory().create(str(args.out), force=True, options={"size": size_mb << 20, "type": "hdf"})
    rd = RDisk(blk)
    rd.create(blk.get_geometry())
    lo, hi = rd.get_free_cyl_ranges()[0]
    part = rd.add_partition(FSString("DH0"), (lo, hi), dos_type=DosType.DOS_FFS_INTL, boot_pri=args.boot_pri,
                            flags=PartitionBlock.FLAG_BOOTABLE)
    pb = part.create_blkdev()
    pb.open()
    vol = ADFSVolume(pb)
    vol.create(FSString(args.volume), meta_info=RootMetaInfo(create_ts=EPOCH, disk_ts=EPOCH, mod_ts=EPOCH),
               dos_type=DosType.DOS_FFS_INTL)
    dirs = {Path("."): vol.get_root_dir()}
    for rel, p in entries:
        parent = dirs[rel.parent if rel.parent != Path("") else Path(".")]
        prot, comment = sidecar(p)
        meta = MetaInfo(protect_flags=ProtectFlags(prot), mod_ts=EPOCH, comment=comment)
        if p.is_dir():
            dirs[rel] = parent.create_dir(FSString(rel.name), meta_info=meta, update_ts=False)
        else:
            data = p.read_bytes()
            if args.wanderer_stack and rel == Path("S/Startup-Sequence"):
                data = wanderer_stack(data, args.wanderer_stack)
            node = parent.create_file(FSString(rel.name), data, meta_info=meta, update_ts=False)
            node.flush()
    vol.close()
    pb.close()
    blk.close()
    print(f"{len(entries)} entries, {total >> 20} MiB, image {size_mb} MiB; skipped {len(skipped)} over-long name(s):",
          file=sys.stderr)
    for s in skipped:
        print("  skipped:", s, file=sys.stderr)


if __name__ == "__main__":
    main()
