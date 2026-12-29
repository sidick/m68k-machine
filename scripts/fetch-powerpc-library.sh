#!/usr/bin/env bash
# Fetches Emu68's powerpc.library, both halves, to nondistribution/ppc (docs/powerpc-library-notes.md):
#
#   powerpc.library   the 68k's, for `--boot-module`
#   ppc.rom           the PowerPC's, for `--ppc-rom`
#
# They are Michal Schulz's, with parts by Dennis van der Boon, under the MPL-2.0 and the MIT licence, and are used as
# they are. Emu68's release has them inside its kernel, and nowhere else. They have to be from the same build.
#
# Requires curl and python3.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="$SCRIPT_DIR/../nondistribution/ppc"
# With another release: machine-core's ppc::EMU68_VERSION too.
URL="https://github.com/michalsc/Emu68/releases/download/v26.0/Emu68-pistorm.zip"

mkdir -p "$OUT"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fetch-powerpc-library.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
curl -fsSL --retry 3 -o "$WORK/emu68.zip" "$URL"

python3 -I - "$WORK/emu68.zip" "$OUT" <<'END'
import gzip, hashlib, struct, sys, zipfile

SUMS = {
    "emu68.zip": "b064be423104aeb23544c09af0b5c3ab53bb6cc7162b2e496cbbed4b9156f4d4",
    "powerpc.library": "308db4048e626d845f7c7f890622cc975bc54e9d560d475ee1409e236975f1b2",
    "ppc.rom": "3df4ada6942915485b134bac1b954c63442cbd8044b47ddb83b41cf87ebac010",
}

def check(name, data):
    have = hashlib.sha256(data).hexdigest()
    if have != SUMS[name]:
        sys.exit(f"error: {name} is not the expected one: SHA-256 {have}")

def only(data, what):
    at = data.find(what)
    if at < 0 or data.find(what, at + 1) >= 0:
        sys.exit(f"error: {what!r} is not in the kernel exactly once")
    return at

archive, out = sys.argv[1:]
check("emu68.zip", open(archive, "rb").read())
kernel = gzip.decompress(zipfile.ZipFile(archive).read("Emu68-pistorm.gz"))

# The 68k's half is a program file: a header for one hunk, code, relocations, symbols, end.
at = kernel.rfind(struct.pack(">I", 0x3F3), 0, only(kernel, b"$VER: powerpc "))
end = at + 24
long = lambda: struct.unpack_from(">I", kernel, end)[0]
while True:
    kind, end = long() & 0x3FFFFFFF, end + 4
    if kind == 0x3E9:  # code
        end += 4 + 4 * long()
    elif kind == 0x3EC:  # relocations: count, hunk, offsets, and 0 after the last
        while count := long():
            end += 8 + 4 * count
        end += 4
    elif kind == 0x3F0:  # symbols: length, name, value, and 0 after the last
        while count := long():
            end += 8 + 4 * count
        end += 4
    elif kind == 0x3F2:
        break
    else:
        sys.exit(f"error: a hunk of type {kind:#x} in powerpc.library")
library = kernel[at:end]

# The PowerPC's begins 16 bytes before its version, and is 64 KB.
at = only(kernel, b"$VER: Emu68-PowerPC-ROM ") - 16
rom = kernel[at:at + 0x10000]

for name, data in (("powerpc.library", library), ("ppc.rom", rom)):
    check(name, data)
    open(f"{out}/{name}", "wb").write(data)
    print(f"{out}/{name}: {len(data)} bytes")
END
