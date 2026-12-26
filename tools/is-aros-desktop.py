#!/usr/bin/env python3
"""Whether a screendump (PPM) is Wanderer's desktop, as AROS starts to on the stick image: nearly all of one
grey, a white title bar at the top, and below it at least two icons with their names. Goes by the shapes, as the
size of the picture is the firmware's choice.

    is-aros-desktop.py FILE.ppm
"""
import re
import sys
from collections import Counter

data = open(sys.argv[1], "rb").read()
head = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
if not head:
    sys.exit("no PPM")
w, h = int(head[1]), int(head[2])
px = data[head.end():]
rows = [[px[i:i + 3] for i in range(y * w * 3, (y + 1) * w * 3, 3)] for y in range(h)]
BLACK = b"\0\0\0"
# The board's picture within its black border.
ys = [y for y in range(h) if sum(p != BLACK for p in rows[y]) > w // 2]
if not ys:
    sys.exit("dark")
top, bottom = ys[0], ys[-1]
xs = [x for x in range(w) if rows[bottom][x] != BLACK]
rows = [r[xs[0]:xs[-1] + 1] for r in rows[top:bottom + 1]]
w, h = len(rows[0]), len(rows)
count = Counter(p for r in rows for p in r)
grey, n = count.most_common(1)[0]
if max(grey) - min(grey) > 24 or not 90 < grey[0] < 220 or n < 0.85 * w * h:
    sys.exit(f"not one grey: {grey.hex()} is {100 * n // (w * h)}%")
white = [sum(min(p) > 220 for p in r) for r in rows]
bar = [y for y in range(h // 6) if white[y] > w // 4]
if not bar:
    sys.exit("no title bar")
busy = [any(p != grey for p in r) for r in rows[bar[-1] + 4:]]
blocks = sum(b and not a for a, b in zip([False] + busy, busy))
if blocks < 4:
    sys.exit(f"{blocks} things below the title bar, and two icons with names would be 4")
print(f"Wanderer: {w}x{h}, {blocks} things below the title bar")
