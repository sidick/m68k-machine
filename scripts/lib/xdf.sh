# Shared helpers for the scripts that patch amibake HDFs with xdftool
# (patch-pcieprobe-hdf.sh, patch-emu68-virtionet-hdf.sh). Source, do not run.
#
# The point of having one copy: "this file is NOT on the image" is the
# classic silent-failure claim (xdftool failing for any reason looks exactly
# like a missing file if you only look at its exit status), so the check is
# written once, positively.

# Locate xdftool into $XDFTOOL, or exit.
xdf_find() {
    XDFTOOL="${XDFTOOL:-xdftool}"
    if ! command -v "$XDFTOOL" >/dev/null 2>&1; then
        local candidate
        for candidate in "$HOME/.local/bin/xdftool" \
            "$HOME/src/amitools/.venv/bin/xdftool" "$HOME/.venvs/amitools/bin/xdftool"; do
            if [ -x "$candidate" ]; then XDFTOOL="$candidate"; break; fi
        done
    fi
    command -v "$XDFTOOL" >/dev/null 2>&1 || {
        echo "error: xdftool not found (pip install amitools)" >&2
        exit 1
    }
}

# xdf_verify IMAGE IMAGE_PATH SOURCE_FILE SCRATCH_DIR
# Read IMAGE_PATH back out of IMAGE and require it byte-identical to SOURCE.
xdf_verify() {
    local image="$1" path="$2" source="$3" scratch="$4"
    local rb="$scratch/readback.$$"
    "$XDFTOOL" -r "$image" read "$path" "$rb" >/dev/null ||
        { echo "error: cannot read $path back from $image" >&2; exit 1; }
    cmp -s "$source" "$rb" || { echo "error: read-back $path differs from $source" >&2; exit 1; }
    rm -f "$rb"
    echo "==>   confirmed: $path is byte-identical to $source"
}

# xdf_assert_absent IMAGE DIR NAME...
# Positively prove none of NAME is in directory DIR of IMAGE: the listing
# itself must succeed, must start with DIR's own entry, and must contain at
# least one file (so a listing that silently came back empty or broken can
# never be read as "absent"); only then are the names searched for.
xdf_assert_absent() {
    local image="$1" dir="$2"; shift 2
    local listing
    listing="$("$XDFTOOL" -r "$image" list "$dir" 2>&1)" ||
        { echo "error: cannot list $dir on $image: $listing" >&2; exit 1; }
    # AmigaDOS names are case-insensitive, so is this comparison.
    if ! printf '%s\n' "$listing" | head -1 | awk -v d="$dir" 'tolower($1)==tolower(d) && $2=="DIR" {ok=1} END {exit !ok}'; then
        echo "error: listing of $dir on $image did not start with the directory itself" >&2
        exit 1
    fi
    if [ "$(printf '%s\n' "$listing" | wc -l | tr -d ' ')" -lt 2 ]; then
        echo "error: listing of $dir on $image has no entries; refusing to call that 'absent'" >&2
        exit 1
    fi
    local name
    for name in "$@"; do
        if printf '%s\n' "$listing" | awk -v n="$name" 'NR>1 && tolower($1)==tolower(n) {found=1} END {exit !found}'; then
            echo "error: $dir/$name is on $image, which must not carry it" >&2
            exit 1
        fi
    done
    echo "==>   confirmed: $dir on the image has none of: $*"
}
