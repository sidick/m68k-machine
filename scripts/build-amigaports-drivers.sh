#!/usr/bin/env bash
# Builds UNMODIFIED 68k drivers of AmigaPorts (https://github.com/AmigaPorts, all MPL-2.0),
# to run them against this project's pcie.library:
#
#   sata.device        AHCI disks          docs/pcie-library.md section 14, docs/boot-modules.md
#   virtionet.device   virtio network      docs/pcie-library.md section 11
#   virtioblk.device   virtio disks        docs/boot-modules.md
#   intelhd.audio      Intel HDA sound     docs/sound.md; needs AHI. With its mode file, INTELHD,
#                      and its test programs, IntelHdTone and IntelHdInfo
#   realteknet.device  Realtek network     docs/realtek-network.md. With its programs,
#                      RealtekNetInfo and SanaStress-realteknet
#   intelgigabit.device  Intel network     docs/intel-network.md. With IntelGigabitInfo and
#                      SanaStress-intelgigabit
#   ps2.resource       PS/2 keyboard and mouse  docs/ps2.md. With EventLog
#
#   scripts/build-amigaports-drivers.sh [NAME[@REF]...]     (default: all)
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
# FROM= where the drivers' repositories are, for one with changes that are not theirs yet: an
# address or a directory (default https://github.com/AmigaPorts). Say which commit with @REF, as
# the pinned one is without the changes. What is not committed there is not built.
# DEFINES= more options for the compiler, such as -DRTL_TEST_FORCE_8139. OUT_DIR= where to.
# PCIE_REF= another pcie.library, whose SFD file the bindings are made from.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${OUT_DIR:-$REPO_ROOT/nondistribution/emu68}"
read -ra DEFINES <<<"${DEFINES:-}"
DEBUG="${DEBUG:-1}"
AMIGAPORTS=https://github.com/AmigaPorts
FROM="${FROM:-$AMIGAPORTS}"
PCIE_REF="${PCIE_REF:-e325a48f98fe7bcb9018254059ee275082890f8b}"

# Pinned (CLAUDE.md: by rev, never branch): the commits proven on this machine.
# SOURCES are in link order; end.c marks the end of a module and has to be last.
select_driver() {
    DEBUG_FLAGS=() SMALL=() SHIM=no STRIP=(-s) NOT_BUILT= CPU=-m68040 INCLUDES=include/private
    case "$1" in
        sata.device)
            REF=cf04345e9c87300dbb601ff0e4cc9586635e9f23
            SOURCES="ata ahci main init beginio io scsi unit_task partition container rdb hunk end"
            OPTIMIZE=(-O2 -DDEBUG)
            SMALL=(ata ahci)
            [ "$DEBUG" != 1 ] || DEBUG_FLAGS=(-DSATA_DEBUG)
            SHIM=yes ;;
        virtionet.device)
            REF=e9acaeb2cf999d532a07dda71ec010bc48bf4a9d
            SOURCES="main beginio pcie transport reset unit sana hardware"
            OPTIMIZE=(-Os)
            NOT_BUILT=info # a command, VirtioNetInfo
            STRIP=() ;;
        virtioblk.device)
            REF=057c14c
            SOURCES="main init beginio unit_task transport hardware queue io scsi partition rdb_reader memory container rdb hunk end"
            OPTIMIZE=(-O2)
            [ "$DEBUG" != 1 ] || DEBUG_FLAGS=(-DVIRTIOBLK_DEBUG) ;;
        intelhd.audio)
            REF=589dc59
            SOURCES="main exclusion playback hda_controller hda_codec"
            OPTIMIZE=(-Os)
            CPU=-m68020 INCLUDES=include/internal ;;
        realteknet.device)
            REF=c49e1e6
            SOURCES="main beginio pcie transport rtl8139 rings reset unit sana stats counters hardware devices"
            OPTIMIZE=(-Os)
            NOT_BUILT=info ;; # a command, RealtekNetInfo
        intelgigabit.device)
            REF=6629239
            SOURCES="main beginio pcie transport reset unit sana stats hardware devices"
            OPTIMIZE=(-Os)
            NOT_BUILT=info ;; # a command, IntelGigabitInfo
        ps2.resource)
            REF=f7fa34b
            SOURCES="main devicetree controller interrupt events decode end"
            OPTIMIZE=(-O2 -Wno-pointer-sign)
            [ "$DEBUG" != 1 ] || DEBUG_FLAGS=(-DPS2_DEBUG) ;;
        *) echo "error: no driver $1; see the list at the top of $0" >&2; exit 1 ;;
    esac
}

CC="${M68K_CC:-/opt/m68k-amigaos-gcc-16.2/bin/m68k-amigaos-gcc}"
SFDC="${SFDC:-$(dirname "$CC")/sfdc}"
for tool in "$CC" "$SFDC"; do
    [ -x "$tool" ] || { echo "error: $tool not found; set \$M68K_CC / \$SFDC" >&2; exit 1; }
done

[ $# -gt 0 ] || set -- sata.device virtionet.device virtioblk.device intelhd.audio realteknet.device intelgigabit.device ps2.resource
for arg in "$@"; do
    select_driver "${arg%%@*}"
    [ "$FROM" = "$AMIGAPORTS" ] || [[ "$arg" == *@?* ]] || {
        echo "error: with FROM=, say which commit or branch: $arg@REF" >&2
        exit 1
    }
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/build-amigaports.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# shellcheck source=lib/sources.sh
. "$REPO_ROOT/scripts/lib/sources.sh"
clone() { # repository ref from
    git clone -q "$3/$1" "$WORK/$1"
    git -C "$WORK/$1" checkout -q "$2"
}

# Client bindings, from the library's own SFD.
clone pcie.library "$PCIE_REF" "$AMIGAPORTS"
PCIE_COMMIT="$(git -C "$WORK/pcie.library" rev-parse HEAD)"
keep_source "$WORK/pcie.library" "pcie.library-${PCIE_COMMIT:0:7}"
GEN="$WORK/gen"
mkdir -p "$GEN/proto" "$GEN/inline" "$GEN/clib" "$OUT_DIR"
for mode in proto:proto/pcie.h macros:inline/pcie.h clib:clib/pcie_protos.h; do
    "$SFDC" --target=m68k-amigaos --mode="${mode%%:*}" -q -o "$GEN/${mode#*:}" "$WORK/pcie.library/sfd/pcie.sfd"
done

# And those of the two that ps2.resource uses.
bindings_for_ps2() {
    local name sfd
    clone devicetree.resource 84fe330ef7a975407008ab3652f08fd4e96e0786 "$AMIGAPORTS"
    clone interrupt.library 1fd55d40511ebc6ceea34322558a3e8b7814d20c "$AMIGAPORTS"
    for name in devicetree interrupt; do
        sfd="$WORK/interrupt.library/sfd/interrupt.sfd"
        [ "$name" = interrupt ] || sfd="$WORK/devicetree.resource/sfd/devicetree_lib.sfd"
        for mode in proto:proto/$name.h macros:inline/$name.h clib:clib/${name}_protos.h; do
            "$SFDC" --target=m68k-amigaos --mode="${mode%%:*}" -q -o "$GEN/${mode#*:}" "$sfd"
        done
    done
    mkdir -p "$GEN/libraries"
    cp "$WORK/interrupt.library/include/libraries/"*.h "$GEN/libraries/"
    # Its headers go into the driver. Of devicetree.resource, which names no licence, only the interface does.
    keep_source "$WORK/interrupt.library" interrupt.library-1fd55d4
    keep_source "$GEN" ps2.resource-build-gen none
}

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
    clone "$name" "$2" "$FROM"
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

    local common=($CPU -fomit-frame-pointer -ffreestanding -fno-builtin -fno-common
        -Wall -Wextra -noixemul -I"$src/$INCLUDES" -I"$GEN" -I"$WORK/pcie.library/include"
        "${DEBUG_FLAGS[@]}" ${DEFINES[@]+"${DEFINES[@]}"}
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
            # AHI's rule for its Disable and Enable vectors.
            exclusion) options+=(-fcall-saved-d0 -fcall-saved-d1 -fcall-saved-a0 -fcall-saved-a1) ;;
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

    keep_source "$src" "$name-${commit:0:7}"
    [ "$(od -An -t x1 -N 4 "$obj/$name" | tr -d ' \n')" = 000003f3 ] || {
        echo "error: $name is not a hunk executable" >&2
        exit 1
    }
    grep -qa "$name $version" "$obj/$name" || { echo "error: $name does not carry its name" >&2; exit 1; }
    mv "$obj/$name" "$OUT_DIR/$name"
    cat >"$OUT_DIR/${name%.*}-PROVENANCE.txt" <<PROV
$name built $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/build-amigaports-drivers.sh
source:   $FROM/$name @ $commit (MPL-2.0)
bindings: generated by sfdc from https://github.com/AmigaPorts/pcie.library @ $PCIE_COMMIT (MPL-2.0)
compiler: $("$CC" --version | head -1)
options:  ${DEBUG_FLAGS[*]:-none} ${DEFINES[*]:-}$([ "$SHIM" = no ] || echo "; plus a locally written memcpy (not their code)")
This is an UNMODIFIED build of that source, run as a separate work against
this project's own pcie.library; no file from it is part of this repository.
PROV
    echo "built $OUT_DIR/$name ($(wc -c <"$OUT_DIR/$name" | tr -d ' ') bytes) from ${commit:0:7}"
}

# The mode file AHI reads, and the test programs, which their build leaves out by default.
build_intelhd_extras() {
    local src="$WORK/intelhd.audio" obj="$WORK/intelhd.audio.obj"
    local include=(-I"$src/include/internal" -I"$GEN" -I"$WORK/pcie.library/include")
    "$CC" -m68020 -ffreestanding -Wall -Wextra -c "$src/audio_modes/mode.c" -o "$obj/mode.o"
    "$(dirname "$CC")/m68k-amigaos-objcopy" -O binary --only-section=.data "$obj/mode.o" "$OUT_DIR/INTELHD"
    [ "$(head -c 4 "$OUT_DIR/INTELHD")" = FORM ] || { echo "error: INTELHD is no IFF file" >&2; exit 1; }
    "$CC" -m68020 -mcrt=clib2 -Os -Wall -Wextra "$src/tests/tone.c" -o "$OUT_DIR/IntelHdTone"
    "$CC" -m68020 -mcrt=nix20 -Os -Wall -Wextra -DINTELHD_DIAGNOSTIC "${include[@]}" \
        "$src"/tests/controller_test.c "$src"/src/hda_controller.c "$src"/src/hda_codec.c -o "$OUT_DIR/IntelHdInfo"
    echo "built $OUT_DIR/INTELHD, IntelHdTone and IntelHdInfo"
}

build_network_extras() { # name info-program
    local src="$WORK/$1" stress="SanaStress-${1%.device}" # each repository has one
    local options=(-Os -m68040 -Wall -Wextra ${DEFINES[@]+"${DEFINES[@]}"}
        -I"$src/include/private" -I"$GEN" -I"$WORK/pcie.library/include")
    "$CC" "${options[@]}" "$src"/src/{info,hardware,devices}.c -o "$OUT_DIR/$2"
    "$CC" "${options[@]}" "$src/tests/sanastress.c" -o "$OUT_DIR/$stress"
    echo "with it:  $2 and $stress, from the same commit" >>"$OUT_DIR/${1%.device}-PROVENANCE.txt"
    echo "built $OUT_DIR/$2 and $stress"
}

for arg in "$@"; do
    name="${arg%%@*}"
    select_driver "$name"
    [ "$arg" = "$name" ] || REF="${arg#*@}"
    [ "$name" != ps2.resource ] || bindings_for_ps2
    build "$name" "$REF"
    case "$name" in
        intelhd.audio) build_intelhd_extras ;;
        ps2.resource)
            "$CC" -O2 -m68020 -noixemul -Wall -Wextra -Wno-pointer-sign "$WORK/$name/tests/eventlog.c" -o "$OUT_DIR/EventLog"
            echo "built $OUT_DIR/EventLog" ;;
        realteknet.device) build_network_extras "$name" RealtekNetInfo ;;
        intelgigabit.device) build_network_extras "$name" IntelGigabitInfo ;;
    esac
done
