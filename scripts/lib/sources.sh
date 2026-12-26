# Keeps the source that a driver was made from, for giving the driver to others. Source, do not run.

# pack_source DIR: DIR as a tar on stdout, without .git, and without the name of whoever runs this.
pack_source() {
    python3 -I - "$1" <<'END'
import os, sys, tarfile
def plain(t):
    if os.path.basename(t.name) == ".git": return None
    t.uid = t.gid = 0
    t.uname = t.gname = ""
    return t
path = sys.argv[1].rstrip("/")
with tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as tar:
    tar.add(path, os.path.basename(path), filter=plain)
END
}

# keep_source DIR NAME [LICENCE]: the files of the clone DIR as they are, changes included, to $SOURCES_DIR/NAME.tar.xz,
# and its licence, the file LICENCE in it (default LICENSE), to $SOURCES_DIR/LICENSES/NAME.TXT. A clone without
# that file is an error; "none" is for what has none of its own. Does nothing without $SOURCES_DIR.
keep_source() {
    [ -n "${SOURCES_DIR:-}" ] || return 0
    mkdir -p "$SOURCES_DIR/LICENSES"
    [ "${3:-}" = none ] || cp "$1/${3:-LICENSE}" "$SOURCES_DIR/LICENSES/$2.TXT" || exit 1
    pack_source "$1" | xz -T0 >"$SOURCES_DIR/$2.tar.xz"
}
