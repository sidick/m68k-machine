# Finds the assembler. Source, do not run: sets VASM, or stops the script.
#
# Only up to vasm 2.0f, the last under the old licence. After it (July 2026) Frank Wille's vasm is a fork made without
# generative AI, whose new licence is against use in training it. This project is written with an AI's help, so it
# stays with the releases before that, and a newer one that a toolchain update brings along is refused.

VASM="${VASM:-vasmm68k_mot}"
if ! command -v "$VASM" >/dev/null 2>&1; then
    if [ -x /opt/amiga/bin/vasmm68k_mot ]; then
        VASM=/opt/amiga/bin/vasmm68k_mot
    else
        echo "error: vasmm68k_mot not found on PATH or at /opt/amiga/bin; set \$VASM" >&2
        exit 1
    fi
fi

# It has no option for its version alone: without a source it prints that and then an error.
vasm_version="$("$VASM" -v </dev/null 2>&1 | sed -n 's/^vasm \([0-9][0-9.]*[a-z]*\) .*/\1/p' | sed -n 1p || true)"
case "$vasm_version" in
    1.[0-9]* | 2.0 | 2.0[a-f]) ;;
    *)
        echo "error: $VASM is vasm ${vasm_version:-of an unknown version}; only up to 2.0f is used here (scripts/lib/vasm.sh says why). Set \$VASM to an older one" >&2
        exit 1
        ;;
esac
