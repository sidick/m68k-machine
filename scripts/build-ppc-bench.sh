#!/usr/bin/env bash
# Builds crates/ppc-vp/bench/bench.bin, which examples/bench.rs runs: CoreMark
# (m68k/cpubench/coremark, unchanged) and a few programs of our own, for a G3.
#
# Needs a clang with PowerPC (Homebrew's `llvm`; Apple's has none), and the linker
# that comes with Rust. The result is committed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

LLVM="${LLVM:-/opt/homebrew/opt/llvm/bin}"
LLD="$(ls "$(rustc --print sysroot)"/lib/rustlib/*/bin/rust-lld | head -1)"
SRC=crates/ppc-vp/bench
MARK=m68k/cpubench/coremark
OUT="$SRC/bench.bin"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ppc-bench.XXXXXX")"
trap 'rm -rf "${TMP:?}"' EXIT

CFLAGS=(--target=powerpc-none-eabi -mcpu=750 -O2 -ffreestanding -fno-pic -mno-altivec
        -ffp-contract=fast -Wall -Wextra -Wno-unused-parameter -Wno-sign-compare
        -DTOTAL_DATA_SIZE=2000 -include "$SRC/port.h" -I"$MARK")
for f in core_list_join core_matrix core_state core_util; do
    "$LLVM/clang" "${CFLAGS[@]}" -c "$MARK/$f.c" -o "$TMP/$f.o"
done
"$LLVM/clang" "${CFLAGS[@]}" -Dmain=coremark_main -c "$MARK/core_main.c" -o "$TMP/core_main.o"
"$LLVM/clang" "${CFLAGS[@]}" -c "$SRC/bench.c" -o "$TMP/bench.o"

# One flat piece at 0x10000, .bss included, so that there is nothing to load.
cat >"$TMP/link.ld" <<'END'
ENTRY(_start)
SECTIONS {
    . = 0x10000;
    _start = .;
    .all : { *(.text.start) *(.text .text.*) *(.rodata .rodata.*) *(.sdata2 .sdata2.*)
             *(.data .data.*) *(.sdata .sdata.*) *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON) }
    /DISCARD/ : { *(.comment) *(.eh_frame) *(.note*) }
}
END
"$LLD" -flavor gnu -m elf32ppc -T "$TMP/link.ld" "$TMP"/*.o -o "$TMP/bench.elf"
"$LLVM/llvm-objcopy" -O binary --set-section-flags .all=alloc,load,contents "$TMP/bench.elf" "$OUT"

# The table has to be at the start: five branches.
python3 -I - "$OUT" <<'END'
import sys, struct
image = open(sys.argv[1], "rb").read()
words = struct.unpack(">5I", image[:20])
assert all(word >> 26 == 18 for word in words), [hex(word) for word in words]
print(f"built {sys.argv[1]}: {len(image)} bytes")
END
