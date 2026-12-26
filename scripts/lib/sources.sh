# Keeps the source that a driver was made from, for giving the driver to others. Source, do not run.

# keep_source DIR NAME: the files of the clone DIR as they are, changes included, to $SOURCES_DIR/NAME.tar.xz, and
# its licence to $SOURCES_DIR/LICENSES/NAME.TXT. Nothing without $SOURCES_DIR.
keep_source() {
    [ -n "${SOURCES_DIR:-}" ] || return 0
    mkdir -p "$SOURCES_DIR/LICENSES"
    # Without the attributes that macOS adds.
    COPYFILE_DISABLE=1 tar -C "$(dirname "$1")" --exclude .git -cf - "$(basename "$1")" | xz -T0 >"$SOURCES_DIR/$2.tar.xz"
    if [ -f "$1/LICENSE" ]; then
        cp "$1/LICENSE" "$SOURCES_DIR/LICENSES/$2.TXT"
    else
        echo "note: $2 has no LICENSE" >&2
    fi
}
