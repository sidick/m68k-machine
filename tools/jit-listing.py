#!/usr/bin/env python3
"""What the JIT makes of 68k code, side by side.

    machine-hosted --jit on --show-native ADDRESS|all ... | tools/jit-listing.py

For each block that was translated: its 68k instructions, what each is in the core's intermediate code, and the
native code (docs/jit-plan.md). It needs LLVM's or Apple's disassembler for the native code, and for the 68k's the
m68k-amigaos-objdump that builds the guest code, without which there are only the words.
"""

import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile

M68K = "/opt/amiga/bin/m68k-amigaos-objdump"
CONDITION = "hi|ls|cc|cs|ne|eq|vc|vs|pl|mi|ge|lt|gt|le"
# Not BTST, BFEXTU and the like.
BRANCH = rf"^((?:b(?:ra|sr|{CONDITION})(?:\.[bswl])? |db(?:t|f|ra|{CONDITION})(?:\.w)? d\d,))(?:0x)?([0-9a-f]+)\b.*"


def run(*command):
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def m68k(folder, instructions, addresses):
    """Text by index. Each is put at a place of its own, as the disassembler could lose its step."""
    if not instructions or not os.access(M68K, os.X_OK):
        return {}
    path = os.path.join(folder, "m68k")
    room = 32
    with open(path, "wb") as f:
        for words in instructions:
            code = b"".join(struct.pack(">H", int(w, 16)) for w in words)
            f.write(code + b"\x4e\x71" * ((room - len(code)) // 2))
    text = {}
    listing = run(M68K, "-D", "-z", "-b", "binary", "-m", "m68k:68040", path)
    for line in listing.splitlines():
        m = re.match(r"\s*([0-9a-f]+):\t[0-9a-f ]+\t(.*)", line)
        if m and int(m[1], 16) % room == 0:
            n = int(m[1], 16) // room
            # A branch goes to a distance, which is from where the instruction really is.
            text[n] = re.sub(
                BRANCH,
                lambda b: b[1] + f"{int(b[2], 16) - n * room + addresses[n] & 0xFFFFFFFF:08x}",
                m[2],
            )
    return text


def native_x64(folder, sections):
    """Lines for each section, of bytes."""
    source, made = os.path.join(folder, "a.s"), os.path.join(folder, "a.o")
    with open(source, "w") as f:
        for n, section in enumerate(sections):
            f.write(f"s{n}:\n" + "".join(f".byte 0x{b}\n" for b in section))
        f.write(f"s{len(sections)}:\n")
    run("clang", "--target=x86_64-linux-gnu", "-c", source, "-o", made)
    dump = shutil.which("llvm-objdump") or "/opt/homebrew/opt/llvm/bin/llvm-objdump"
    lines = run(dump, "-d", "-M", "intel", "--no-show-raw-insn", made).splitlines()
    text, at = [[] for _ in sections], 0
    for line in lines:
        if m := re.match(r"[0-9a-f]+ <s(\d+)>:", line):
            at = int(m[1])
        elif m := re.match(r"\s*[0-9a-f]+:\s+(.*)", line):
            text[at].append(re.sub(r"\s*<.*>$", "", m[1]))
    return text


def native(folder, words):
    if not words:
        return []
    source, made = os.path.join(folder, "a.s"), os.path.join(folder, "a.o")
    with open(source, "w") as f:
        f.writelines(f".long 0x{w}\n" for w in words)
    run("clang", "--target=arm64-apple-macos", "-c", source, "-o", made)
    dump = shutil.which("llvm-objdump") or "/opt/homebrew/opt/llvm/bin/llvm-objdump"
    if os.access(dump, os.X_OK):
        lines = run(dump, "-D", "--no-show-raw-insn", made).splitlines()
        found = [re.match(r"\s*[0-9a-f]+:\s+(.*)", l) for l in lines]
        text = [re.sub(r"\s*<.*>$", "", m[1]) for m in found if m]
    else:
        lines = run("otool", "-tv", made).splitlines()
        text = [l.split("\t", 1)[1] for l in lines if re.match(r"[0-9a-f]{16}\t", l)]
    if len(text) != len(words):
        sys.exit(f"{len(words)} words, but {len(text)} lines of the disassembler's")
    return text


def main():
    lines = [l.split()[1:] for l in sys.stdin if l.startswith("NATIVE ")]
    sources = [l[2:] for l in lines if l[0] == "68k"]
    places = [int(l[1], 16) for l in lines if l[0] == "68k"]
    sections = [l[1:] for l in lines if l[0] in ("begin", "code", "end")]
    words = [w for l in sections for w in l]
    x64 = bool(words) and len(words[0]) == 2
    with tempfile.TemporaryDirectory() as folder:
        source = m68k(folder, sources, places)
        if x64:
            code = native_x64(folder, sections)
        else:
            code, at = native(folder, words), 0
            code = [code[(at := at + len(s)) - len(s) : at] for s in sections]
    n = 0
    code = iter(code)
    for kind, *rest in lines:
        if kind == "block":
            print(f"\n=== {' '.join(rest)}")
        elif kind == "68k":
            print(f"{rest[0]}  {source.get(n, ' '.join(rest[1:]))}")
            n += 1
        elif kind == "ir":
            print(f"    . {' '.join(rest)}")
        else:
            if kind != "code":
                print(f"({kind})")
            for text in next(code):
                print(f"        {text.expandtabs(8)}")


main()
