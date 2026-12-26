#!/usr/bin/env python3
"""Check a 16-bit stereo WAV file for a square wave of one pitch on each side.

    check_tone.py FILE LEFT_HZ RIGHT_HZ SECONDS

What is silent at the start and at the end does not count. Fails when a pitch is off by more
than 1 %, a half wave has the wrong length (a gap, or a buffer played twice), a side is silent,
or the length is off by more than a quarter of a second.

It cannot see a cut or a repeat that is a whole number of waves on both sides, as the tone goes on
as if nothing had happened: for 500 and 750 Hz at 48 kHz, any multiple of 192 samples."""
import array
import struct
import sys

path, left, right, seconds = sys.argv[1], *map(float, sys.argv[2:])
with open(path, "rb") as f:
    head, body = f.read(44), f.read()
# Not the wave module: QEMU leaves the lengths 0 when it is stopped.
assert head[:4] == b"RIFF" and head[8:16] == b"WAVEfmt " and head[36:40] == b"data", "no plain WAV file"
form, channels, rate = struct.unpack_from("<HHI", head, 20)
assert (form, channels, head[34]) == (1, 2, 16), "not 16-bit stereo"
data = array.array("h", body[: len(body) & ~3])
if sys.byteorder == "big":
    data.byteswap()

failed = False
for name, side, hz in (("left", data[0::2], left), ("right", data[1::2], right)):
    loud = [i for i, v in enumerate(side) if abs(v) > 200]
    if not loud:
        print(f"{name}: silent")
        failed = True
        continue
    first, last = loud[0], loud[-1]
    runs, start = [], first
    for i in range(first + 1, last + 2):
        if i > last or (side[i] > 0) != (side[start] > 0):
            runs.append((start, i - start))
            start = i
    length = (last + 1 - first) / rate
    pitch = len(runs) / 2 / length
    half = rate / hz / 2
    # The first and the last may be cut short.
    bad = [(at, n) for at, n in runs[1:-1] if abs(n - half) > 1.5]
    ok = abs(pitch / hz - 1) < 0.01 and not bad and abs(length - seconds) < 0.25
    failed |= not ok
    print(f"{name}: {pitch:.1f} Hz for {length:.2f} s, peak {max(map(abs, side))}, "
          f"{len(bad)} broken half waves of {len(runs)}{'' if ok else '  <- WRONG'}")
    for at, n in bad[:8]:
        print(f"    at {(at - first) / rate:.4f} s: {n} samples, not {half:.0f}")
sys.exit(failed)
