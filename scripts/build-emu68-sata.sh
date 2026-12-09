#!/usr/bin/env bash
# Builds the UNMODIFIED AmigaPorts sata.device
# (https://github.com/AmigaPorts/sata.device, MPL-2.0) so it can be run
# against this project's pcie.library (docs/pcie-library.md section 14, the
# "does the real driver work on a real AHCI controller" test).
#
# Same arrangement as build-emu68-virtionet.sh, and for the same reason:
# their source is fetched into a scratch directory and compiled with this
# project's toolchain; NOTHING from their tree is copied into this
# repository. The result is a separate MPL-2.0 work that is only *run*
# (CLAUDE.md licensing firewall), landing in the git-ignored
# nondistribution/emu68/ with a PROVENANCE.txt.
#
# The build mirrors the driver's own CMakeLists.txt (flags, per-file
# options, linker script). The ONE addition is a six-line memcpy: GCC 16
# lowers a struct copy in ata.c to a memcpy call, which their -nostdlib link
# does not provide. That shim is written here, is not their code, and is
# linked in as a separate object.
#
# SATA_DEBUG (their documented option) is ON by default: it makes the driver
# narrate through exec's raw serial output, which is how a run on this
# machine is verified rather than assumed. SATA_DEBUG=0 builds without.
#
# Usage: build-emu68-sata.sh [sata.device-ref] [pcie.library-ref]
# (default: the pinned commits below)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$REPO_ROOT/nondistribution/emu68"

# Pinned (CLAUDE.md: by rev, never branch) so the M3 result is reproducible;
# pass refs to try newer ones. These are the commits it was first proven on.
SATA_REF="${1:-cf04345e9c87300dbb601ff0e4cc9586635e9f23}"
PCIE_REF="${2:-e325a48f98fe7bcb9018254059ee275082890f8b}"

CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
SFDC="${SFDC:-$(dirname "$CC")/sfdc}"
for tool in "$CC" "$SFDC"; do
    if [ ! -x "$tool" ]; then
        echo "error: $tool not found; set \$M68K_CC / \$SFDC" >&2
        exit 1
    fi
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-emu68-sata.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

clone() { # url ref dir
    git clone -q "$1" "$3"
    if [ -n "$2" ]; then git -C "$3" checkout -q "$2"; fi
}
clone https://github.com/AmigaPorts/sata.device.git "$SATA_REF" "$WORK/sata"
clone https://github.com/AmigaPorts/pcie.library.git "$PCIE_REF" "$WORK/pcie"
SATA_COMMIT="$(git -C "$WORK/sata" rev-parse HEAD)"
PCIE_COMMIT="$(git -C "$WORK/pcie" rev-parse HEAD)"

GEN="$WORK/gen"
mkdir -p "$GEN/proto" "$GEN/inline" "$GEN/clib"
"$SFDC" --target=m68k-amigaos --mode=proto  -q -o "$GEN/proto/pcie.h" "$WORK/pcie/sfd/pcie.sfd"
"$SFDC" --target=m68k-amigaos --mode=macros -q -o "$GEN/inline/pcie.h" "$WORK/pcie/sfd/pcie.sfd"
"$SFDC" --target=m68k-amigaos --mode=clib   -q -o "$GEN/clib/pcie_protos.h" "$WORK/pcie/sfd/pcie.sfd"

PROJECT_VERSION="$(sed -n 's/.*VERSION \([0-9]*\.[0-9]*\)).*/\1/p' "$WORK/sata/CMakeLists.txt" | head -1)"
MAJOR="${PROJECT_VERSION%%.*}"
MINOR="${PROJECT_VERSION##*.}"
VERSTRING="\$VER: sata.device ${PROJECT_VERSION} ($(date +%-d.%-m.%Y)) AmigaPorts sata.device ${SATA_COMMIT:0:7}"

DBG=()
[ "${SATA_DEBUG:-1}" = 1 ] && DBG=(-DSATA_DEBUG)

B="$WORK/obj"
mkdir -p "$B"
INC=(-I"$WORK/sata/include/private" -I"$GEN" -I"$WORK/pcie/include")
COMMON=(-m68040 -fomit-frame-pointer -ffreestanding -fno-builtin -fno-common
        -Wall -Wextra -noixemul "${INC[@]}" "${DBG[@]}")

OBJS=()
# sata_transport: -Os, per their CMakeLists.txt.
for f in ata ahci; do
    "$CC" -Os "${COMMON[@]}" -c "$WORK/sata/src/$f.c" -o "$B/$f.o"
    OBJS+=("$B/$f.o")
done
# the device proper: -O2 -DDEBUG, and beginio.c with call-saved scratch regs.
for f in main init beginio io scsi unit_task partition container rdb hunk end; do
    extra=()
    [ "$f" = beginio ] && extra=(-fcall-saved-d1 -fcall-saved-a0 -fcall-saved-a1)
    "$CC" -O2 -DDEBUG "${COMMON[@]}" "${extra[@]}" \
        "-DVERSION_STRING=\"$VERSTRING\"" -DLIBRARY_VERSION="$MAJOR" \
        -DLIBRARY_REVISION="$MINOR" '-DLIBRARY_NAME="sata.device"' \
        -c "$WORK/sata/src/$f.c" -o "$B/$f.o"
    OBJS+=("$B/$f.o")
done

# The memcpy this build environment needs (see the header). Ours, not theirs.
cat > "$WORK/memcpy_shim.c" <<'SHIM'
typedef unsigned long size_t;
void *memcpy(void *d, const void *s, size_t n)
{
    unsigned char *dd = d;
    const unsigned char *ss = s;
    while (n--)
        *dd++ = *ss++;
    return d;
}
SHIM
"$CC" -Os -m68040 -ffreestanding -fno-builtin -fno-tree-loop-distribute-patterns -c "$WORK/memcpy_shim.c" -o "$B/memcpy_shim.o"
OBJS+=("$B/memcpy_shim.o")

mkdir -p "$OUT_DIR"
"$CC" -m68020 -nostdlib -nostartfiles -noixemul -s \
    -Wl,-T"$WORK/sata/ldscript.lds" -o "$OUT_DIR/sata.device" \
    "${OBJS[@]}" -lgcc -lm

MAGIC=$(od -An -t x1 -N 4 "$OUT_DIR/sata.device" | tr -d ' \n')
if [ "$MAGIC" != "000003f3" ]; then
    echo "error: output is not a hunk executable (magic 0x$MAGIC)" >&2
    exit 1
fi
strings "$OUT_DIR/sata.device" | grep -q "sata.device" || { echo "error: output does not carry its device name" >&2; exit 1; }

cat > "$OUT_DIR/sata-PROVENANCE.txt" <<PROV
sata.device built $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-emu68-sata.sh
source:   https://github.com/AmigaPorts/sata.device @ $SATA_COMMIT (MPL-2.0)
bindings: generated by sfdc from https://github.com/AmigaPorts/pcie.library @ $PCIE_COMMIT (MPL-2.0)
compiler: $("$CC" --version | head -1)
options:  SATA_DEBUG=${SATA_DEBUG:-1}; plus a locally written memcpy (not their code)
This is an UNMODIFIED build of their source, run as a separate work against
this project's own pcie.library; no file from it is part of this repository.
PROV
echo "built $OUT_DIR/sata.device ($(wc -c < "$OUT_DIR/sata.device" | tr -d ' ') bytes)"
