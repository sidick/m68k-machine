#!/usr/bin/env bash
# Run the m68k-machine try-it image on an ARM64 host (QEMU; KVM on Linux,
# Hypervisor.framework on Apple silicon).
#
#   ./run-aarch64.sh [m68k-machine.qcow2] [extra qemu args...]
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
for f in /usr/share/qemu/edk2-aarch64-code.fd /opt/homebrew/share/qemu/edk2-aarch64-code.fd \
         /usr/share/AAVMF/AAVMF_CODE.fd /usr/share/qemu-efi-aarch64/QEMU_EFI.fd; do
    [ -f "$f" ] && { fw="$f"; break; }
done
[ -n "$fw" ] || { echo "error: no ARM EDK2 firmware found (install qemu-efi-aarch64 / edk2)" >&2; exit 1; }
case "$(uname -s)" in
    Darwin) accel=(-accel hvf -cpu host) ;;
    *) if [ -w /dev/kvm ]; then accel=(-accel kvm -cpu host); else accel=(-cpu cortex-a76); fi ;;
esac
. "$here/vnc.sh"
extra=(${vnc_qemu_args[@]+"${vnc_qemu_args[@]}"})
[ -f "$here/dropin/KICKSTART.ROM" ] && extra+=(-drive "file=fat:ro:$here/dropin,format=raw,if=virtio,readonly=on")
[ -n "${AMIGA_HDF:-}" ] && extra+=(-drive "file=$AMIGA_HDF,format=raw,if=virtio")
exec qemu-system-aarch64 -M virt "${accel[@]}" -m 1G -bios "$fw" \
    -device ramfb \
    -drive file="$img",if=virtio \
    -device virtio-tablet-pci -device virtio-keyboard-pci \
    ${extra[@]+"${extra[@]}"} "$@"
