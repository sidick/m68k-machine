#!/usr/bin/env bash
# Names the volume of a test image LiveWorkbench. amibake calls it SYS, which is what Kickstart assigns to the
# volume it starts from: started from another one, such as a CD, every SYS: path would go to this disk. To be run once after amibake.
#
#   scripts/name-hdf.sh [IMAGE...]     (default nondistribution/m68k-machine.hdf)
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
NAME=LiveWorkbench
[ $# -gt 0 ] || set -- nondistribution/m68k-machine.hdf
for hdf; do
    "$XDFTOOL" "$hdf" relabel "$NAME"
    "$XDFTOOL" -r "$hdf" root show | grep -q "disk name: *$NAME\$" || { echo "error: $hdf: not renamed" >&2; exit 1; }
    echo "$hdf: $NAME"
done
