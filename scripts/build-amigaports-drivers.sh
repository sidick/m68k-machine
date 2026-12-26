#!/usr/bin/env bash
# Builds UNMODIFIED 68k drivers of AmigaPorts (https://github.com/AmigaPorts, all MPL-2.0),
# to run them against this project's pcie.library:
#
#   sata.device        AHCI disks          docs/pcie-library.md section 14, docs/boot-modules.md
#   virtionet.device   virtio network      docs/pcie-library.md section 11
#   virtioblk.device   virtio disks        docs/boot-modules.md
#
#   scripts/build-amigaports-drivers.sh [NAME[@REF]...]     (default: all three)
#
# docs/boot-modules.md section 7 says what each was tested with. virtiogfx.card needs the
# Picasso96 headers and has a script of its own, build-virtiogfx-card.sh.
#
# WHY BUILD THEM HERE: their CI keeps its builds for two days and there are no releases. The
# source is fetched into a scratch directory and compiled with this project's toolchain;
# NOTHING from their trees is copied into this repository. The results are separate MPL-2.0
# works that are only *run* (CLAUDE.md licensing firewall). They land in the git-ignored
# nondistribution/emu68/, each with a NAME-PROVENANCE.txt.
#
# The build mirrors each driver's own CMakeLists.txt (flags, per-file options, linker
# script). It does not use CMake, whose CPM helpers expect their container image. A new REF
# with other source files needs a change here; an unknown file is an error, not left out.
#
# DEBUG=0 leaves out the drivers' own log on exec's raw serial output (sata, virtioblk),
# which is how a run on this machine is verified and not assumed.
# PCIE_REF= another pcie.library, whose SFD file the bindings are made from.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$REPO_ROOT/nondistribution/emu68"
DEBUG="${DEBUG:-1}"
PCIE_REF="${PCIE_REF:-e325a48f98fe7bcb9018254059ee275082890f8b}"

# Pinned (CLAUDE.md: by rev, never branch): the commits proven on this machine.
# SOURCES are in link order; end.c marks the end of a module and has to be last.
select_driver() {
    DEBUG_FLAGS=() SMALL=() SHIM=no STRIP=(-s) NOT_BUILT=
    case "$1" in
        sata.device)
            REF=cf04345e9c87300dbb601ff0e4cc9586635e9f23
            SOURCES="ata ahci main init beginio io scsi unit_task partition container rdb hunk end"
            OPTIMIZE=(-O2 -DDEBUG)
            SMALL=(ata ahci)
            [ "$DEBUG" != 1 ] || DEBUG_FLAGS=(-DSATA_DEBUG)
            SHIM=yes ;;
        virtionet.device)
            REF=7a72d7c8f1f735d7a1b8d856deaed5d4e36d6fe2
            SOURCES="main beginio pcie transport reset unit sana hardware"
            OPTIMIZE=(-Os)
            NOT_BUILT=info # a command, VirtioNetInfo
            STRIP=() ;;
        virtioblk.device)
            REF=057c14c
            SOURCES="main init beginio unit_task transport hardware queue io scsi partition rdb_reader memory container rdb hunk end"
            OPTIMIZE=(-O2)
            [ "$DEBUG" != 1 ] || DEBUG_FLAGS=(-DVIRTIOBLK_DEBUG) ;;
        *) echo "error: no driver $1; see the list at the top of $0" >&2; exit 1 ;;
    esac
}

CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
SFDC="${SFDC:-$(dirname "$CC")/sfdc}"
for tool in "$CC" "$SFDC"; do
    [ -x "$tool" ] || { echo "error: $tool not found; set \$M68K_CC / \$SFDC" >&2; exit 1; }
done

[ $# -gt 0 ] || set -- sata.device virtionet.device virtioblk.device
for arg in "$@"; do select_driver "${arg%%@*}"; done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-amigaports.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

clone() { # repository ref
    git clone -q "https://github.com/AmigaPorts/$1.git" "$WORK/$1"
    git -C "$WORK/$1" checkout -q "$2"
}

# Client bindings, from the library's own SFD.
clone pcie.library "$PCIE_REF"
PCIE_COMMIT="$(git -C "$WORK/pcie.library" rev-parse HEAD)"
GEN="$WORK/gen"
mkdir -p "$GEN/proto" "$GEN/inline" "$GEN/clib" "$OUT_DIR"
for mode in proto:proto/pcie.h macros:inline/pcie.h clib:clib/pcie_protos.h; do
    "$SFDC" --target=m68k-amigaos --mode="${mode%%:*}" -q -o "$GEN/${mode#*:}" "$WORK/pcie.library/sfd/pcie.sfd"
done

# GCC 16 makes a memcpy() call of a struct copy in sata.device's ata.c, and their -nostdlib
# link has none. Written here, not their code, and linked in as an object of its own.
cat >"$WORK/memcpy_shim.c" <<'SHIM'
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

build() { # name ref
    local name="$1" src="$WORK/$1" obj="$WORK/$1.obj" commit version f
    clone "$name" "$2"
    commit="$(git -C "$src" rev-parse HEAD)"
    version="$(sed -n 's/^project(.*VERSION \([0-9]*\.[0-9]*\)).*/\1/p' "$src/CMakeLists.txt" | head -1)"
    [ -n "$version" ] || { echo "error: $name: no version in its CMakeLists.txt" >&2; exit 1; }

    local listed built
    listed="$(cd "$src/src" && ls ./*.c | sed 's#^\./##;s#\.c$##' | sort)"
    built="$(printf '%s\n' $SOURCES $NOT_BUILT | sort)"
    [ "$listed" = "$built" ] || {
        echo "error: $name @ $commit has other source files than this script knows:" >&2
        diff <(echo "$built") <(echo "$listed") >&2 || true
        exit 1
    }

    local common=(-m68040 -fomit-frame-pointer -ffreestanding -fno-builtin -fno-common
        -Wall -Wextra -noixemul -I"$src/include/private" -I"$GEN" -I"$WORK/pcie.library/include"
        "${DEBUG_FLAGS[@]}"
        "-DVERSION_STRING=\"\$VER: $name $version ($(date +%-d.%-m.%Y)) AmigaPorts $name ${commit:0:7}\""
        -DLIBRARY_VERSION="${version%%.*}" -DLIBRARY_REVISION="${version##*.}" "-DLIBRARY_NAME=\"$name\"")
    local objects=() options
    mkdir -p "$obj"
    for f in $SOURCES; do
        options=("${OPTIMIZE[@]}")
        [[ " ${SMALL[*]} " != *" $f "* ]] || options=(-Os)
        case "$f" in
            # BeginIO() is called with these registers in use.
            beginio) options+=(-fcall-saved-d1 -fcall-saved-a0 -fcall-saved-a1) ;;
            # Or GCC turns the loops of memset() and memcpy() into calls to themselves.
            memory) options+=(-fno-tree-loop-distribute-patterns) ;;
        esac
        "$CC" "${options[@]}" "${common[@]}" -c "$src/src/$f.c" -o "$obj/$f.o"
        objects+=("$obj/$f.o")
    done
    if [ "$SHIM" = yes ]; then
        "$CC" -Os -m68040 -ffreestanding -fno-builtin -fno-tree-loop-distribute-patterns \
            -c "$WORK/memcpy_shim.c" -o "$obj/memcpy_shim.o"
        objects+=("$obj/memcpy_shim.o")
    fi
    "$CC" -m68020 -nostdlib -nostartfiles -noixemul "${STRIP[@]}" \
        -Wl,-T"$src/ldscript.lds" -o "$obj/$name" "${objects[@]}" -lgcc

    [ "$(od -An -t x1 -N 4 "$obj/$name" | tr -d ' \n')" = 000003f3 ] || {
        echo "error: $name is not a hunk executable" >&2
        exit 1
    }
    grep -qa "$name $version" "$obj/$name" || { echo "error: $name does not carry its name" >&2; exit 1; }
    mv "$obj/$name" "$OUT_DIR/$name"
    cat >"$OUT_DIR/${name%.*}-PROVENANCE.txt" <<PROV
$name built $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-amigaports-drivers.sh
source:   https://github.com/AmigaPorts/$name @ $commit (MPL-2.0)
bindings: generated by sfdc from https://github.com/AmigaPorts/pcie.library @ $PCIE_COMMIT (MPL-2.0)
compiler: $("$CC" --version | head -1)
options:  ${DEBUG_FLAGS[*]:-none}$([ "$SHIM" = no ] || echo "; plus a locally written memcpy (not their code)")
This is an UNMODIFIED build of their source, run as a separate work against
this project's own pcie.library; no file from it is part of this repository.
PROV
    echo "built $OUT_DIR/$name ($(wc -c <"$OUT_DIR/$name" | tr -d ' ') bytes) from ${commit:0:7}"
}

for arg in "$@"; do
    name="${arg%%@*}"
    select_driver "$name"
    [ "$arg" = "$name" ] || REF="${arg#*@}"
    build "$name" "$REF"
done
