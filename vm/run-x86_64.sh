#!/usr/bin/env bash
# Run the m68k-machine try-it image on an x86-64 host (QEMU, KVM if present).
#
#   ./run-x86_64.sh [m68k-machine.qcow2] [extra qemu args...]
#
# Your own Kickstart ROM: put it in ./dropin/KICKSTART.ROM.
# Your own AmigaOS disk image (an RDB .hdf): AMIGA_HDF=/path/to/disk.hdf
# VNC=:N (e.g. VNC=:1, port 5901): no window; the display, keyboard and
# pointer are served over VNC instead, with a password (printed at start;
# VNC_PASSWORD=... to choose it). See vnc.sh.
# See README.TXT.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
img="${1:-$here/m68k-machine.qcow2}"; shift || true
fw=""
for f in /usr/share/qemu/edk2-x86_64-code.fd /opt/homebrew/share/qemu/edk2-x86_64-code.fd \
         /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/edk2/ovmf/OVMF_CODE.fd; do
    [ -f "$f" ] && { fw="$f"; break; }
done
[ -n "$fw" ] || { echo "error: no OVMF firmware found (install ovmf / edk2)" >&2; exit 1; }
accel=tcg; [ -w /dev/kvm ] && accel=kvm
. "$here/vnc.sh"
extra=(${vnc_qemu_args[@]+"${vnc_qemu_args[@]}"})
[ -f "$here/dropin/KICKSTART.ROM" ] && extra+=(-drive "file=fat:ro:$here/dropin,format=raw,if=virtio,readonly=on")
[ -n "${AMIGA_HDF:-}" ] && extra+=(-drive "file=$AMIGA_HDF,format=raw,if=virtio")
exec qemu-system-x86_64 -M q35 -accel "$accel" -m 1G \
    -drive if=pflash,format=raw,readonly=on,file="$fw" \
    -drive file="$img",if=virtio \
    -device virtio-tablet-pci -device virtio-keyboard-pci \
    ${extra[@]+"${extra[@]}"} "$@"
