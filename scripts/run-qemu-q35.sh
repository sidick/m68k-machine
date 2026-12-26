#!/usr/bin/env bash
# Build and run the board-qemu-q35 UEFI application under QEMU's `q35`
# machine with OVMF/edk2 firmware.
#
# Usage: [ARCH=aarch64] scripts/run-qemu-q35.sh [extra qemu args...]
#
# ARCH=aarch64 runs the same crate built for aarch64-unknown-uefi under
# QEMU's ARM `virt` machine with EDK2 (ADR 0001's SystemReady retarget): real
# ECAM from ACPI MCFG, BARs assigned by firmware, exactly as on q35.
#
# Prints the guest's serial output (COM1) to stdout via `-serial stdio`,
# which is what CI greps for the "PHASE0 BOARD-QEMU-Q35: ..." marker line.
# QEMU is left running (headless, no display) until killed -- the harness
# calling this script is expected to kill it once the marker has been
# seen, or after a timeout.
#
# VNC=:N (e.g. VNC=:1, port 5901) serves the display over QEMU's VNC server
# instead, with a virtio tablet and keyboard: watch it with any VNC viewer,
# or drive it from a script (an RFB client) while a person watches. Use with
# M68K_CFG=vm/M68K.CFG, since the board only renders and reads input in
# interactive mode. The server has a password (vm/vnc.sh): it is printed at
# start, and VNC_PASSWORD=... chooses it.
#
# Firmware: probes a short list of known OVMF/edk2 code-pflash paths
# (Homebrew macOS, common Linux distro paths). Override with the
# OVMF_CODE environment variable if none of those match.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-"$repo_root/target"}"
# BUILD_PROFILE=release for runs that need the interpreter's speed (the
# Kickstart experiment, scripts/run-qemu-q35-kickstart.sh); CI uses debug.
profile="${BUILD_PROFILE:-debug}"
case "$profile" in debug|release) ;; *) echo "error: BUILD_PROFILE must be debug or release" >&2; exit 1 ;; esac
profile_flag=()
[[ "$profile" == "release" ]] && profile_flag=(--release)
# CPU_CORE=m68k-rs runs the guest on that core instead of the project's own.
case "${CPU_CORE:-vp}" in
    vp) ;;
    m68k-rs) profile_flag+=(--features m68k-rs) ;;
    *) echo "error: CPU_CORE must be vp or m68k-rs" >&2; exit 1 ;;
esac
arch="${ARCH:-x86_64}"
case "$arch" in
    x86_64) triple=x86_64-unknown-uefi; boot_name=bootx64.efi ;;
    aarch64) triple=aarch64-unknown-uefi; boot_name=bootaa64.efi ;;
    *) echo "error: ARCH must be x86_64 or aarch64" >&2; exit 1 ;;
esac
efi_bin="$target_dir/$triple/$profile/board-qemu-q35.efi"
esp_dir="$target_dir/board-qemu-q35-esp"

echo "==> building board-qemu-q35 for $triple ($profile)" >&2
cargo build -p board-qemu-q35 --target "$triple" --manifest-path "$repo_root/Cargo.toml" ${profile_flag[@]+"${profile_flag[@]}"}

echo "==> assembling ESP at $esp_dir" >&2
rm -rf "$esp_dir"
mkdir -p "$esp_dir/efi/boot"
cp "$efi_bin" "$esp_dir/efi/boot/$boot_name"
# M68K_CFG=path stages a board config (\M68K.CFG: interactive mode, a
# writable disk -- crates/board-qemu-q35/src/interactive.rs).
if [[ -n "${M68K_CFG:-}" ]]; then
    cp "$M68K_CFG" "$esp_dir/M68K.CFG"
    echo "==> staged $M68K_CFG as \\M68K.CFG" >&2
fi
# ESP_DISK=path boots from that raw disk image instead of the directory assembled here.
# ESP_DISK=none attaches neither: the arguments bring a disk to boot from, on USB for one.
# ESP_FILE=path stages one more file, such as a driver that M68K.CFG's module = names, or
# all the files in that directory.
if [[ -n "${ESP_FILE:-}" ]]; then
    if [[ -d "$ESP_FILE" ]]; then cp "$ESP_FILE"/* "$esp_dir/"; else cp "$ESP_FILE" "$esp_dir/"; fi
    echo "==> staged $ESP_FILE" >&2
fi
# A Kickstart ROM (licensed, never in the repo) the board loads from the ESP
# instead of booting its embedded AROS. Opt-in; CI never sets it.
if [[ -n "${KICKSTART_ROM:-}" ]]; then
    cp "$KICKSTART_ROM" "$esp_dir/KICKSTART.ROM"
    echo "==> staged $KICKSTART_ROM as \\KICKSTART.ROM" >&2
fi

# Locate OVMF/edk2 code-only (read-only) firmware. Known paths, in order:
# Homebrew macOS (qemu package), then common Linux distro locations. Ubuntu
# 24.04's `ovmf` package renamed the file to OVMF_CODE_4M.fd (4 MB image,
# still at the same /usr/share/OVMF/ directory) -- probed after the older
# OVMF_CODE.fd name so a system with both prefers the one this script has
# used historically.
if [[ "$arch" == aarch64 ]]; then
    known_ovmf_paths=(
        "/opt/homebrew/share/qemu/edk2-aarch64-code.fd"
        "/usr/share/qemu/edk2-aarch64-code.fd"
        "/usr/share/AAVMF/AAVMF_CODE.fd"
        "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd"
    )
else
    known_ovmf_paths=(
        "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
        "/usr/share/qemu/edk2-x86_64-code.fd"
        "/usr/share/OVMF/OVMF_CODE.fd"
        "/usr/share/OVMF/OVMF_CODE_4M.fd"
        "/usr/share/edk2/ovmf/OVMF_CODE.fd"
        "/usr/share/ovmf/OVMF.fd"
        "/usr/share/qemu/OVMF.fd"
    )
fi

ovmf_code="${OVMF_CODE:-}"
if [[ -z "$ovmf_code" ]]; then
    for candidate in "${known_ovmf_paths[@]}"; do
        if [[ -f "$candidate" ]]; then
            ovmf_code="$candidate"
            break
        fi
    done
fi

if [[ -z "$ovmf_code" ]]; then
    echo "error: no OVMF/edk2 code pflash found; set OVMF_CODE=/path/to/firmware.fd" >&2
    exit 1
fi

echo "==> using firmware: $ovmf_code" >&2
# The extra controller's disk: null-backed by default, or a real raw file
# (SATA_IMG=...) when a guest should read and write recognisable data.
sata_blockdev=(-blockdev driver=null-co,node-name=sata0,size=16777216)
if [[ -n "${SATA_IMG:-}" ]]; then
    sata_blockdev=(-blockdev "driver=file,node-name=sata0f,filename=$SATA_IMG,cache.direct=off" -blockdev driver=raw,node-name=sata0,file=sata0f)
fi

# A second AHCI controller (with a null-backed 16 MiB disk) beside q35's
# built-in one, which UEFI itself drives for the ESP: the real-PCIe
# milestones (docs/pcie-library.md) read it through pcibridge and, later,
# hand it to the guest's sata.device without disturbing the firmware's.
if [[ "$arch" == aarch64 ]]; then
    # ARM virt: EDK2 as -bios (no vars store needed), a PCIe root with the
    # same extra AHCI controller. Serial is the PL011 UEFI uses.
    # ACCEL=hvf (Apple silicon) runs the UEFI board natively instead of under
    # TCG; it needs -cpu host.
    if [[ -n "${ACCEL:-}" ]]; then
        machine=(qemu-system-aarch64 -M virt -accel "$ACCEL" -cpu host -bios "$ovmf_code")
    else
        machine=(qemu-system-aarch64 -M virt -cpu cortex-a76 -bios "$ovmf_code")
    fi
else
    machine=(qemu-system-x86_64 -M q35 -drive if=pflash,format=raw,readonly=on,file="$ovmf_code")
fi
# edu and e1000e below interrupt when told to: the board's interrupt checks
# (INTx, MSI, MSI-X). No ROM, or firmware would try to boot from the network.
# E1000E=no leaves the latter out, for a test of a guest driver that would take it for its own.
irq_nic=(-device e1000e,romfile=)
[[ "${E1000E:-}" != no ]] || irq_nic=()
display=(-display none)
if [[ -n "${VNC:-}" ]]; then
    . "$repo_root/vm/vnc.sh"
    display=("${vnc_qemu_args[@]}" -device virtio-tablet-pci -device virtio-keyboard-pci)
    # ARM virt has no display device of its own; q35 has its VGA.
    [[ "$arch" == aarch64 ]] && display+=(-device ramfb)
fi
esp_drive=(-drive "format=raw,file=${ESP_DISK:-fat:rw:$esp_dir}")
[[ "${ESP_DISK:-}" != none ]] || esp_drive=()
echo "==> launching ${machine[0]} ($arch, ${VNC:+VNC $VNC, }-serial stdio)" >&2

exec "${machine[@]}" \
    -m 512M \
    "${display[@]}" \
    -serial stdio \
    ${esp_drive[@]+"${esp_drive[@]}"} \
    -net none \
    -device ich9-ahci,id=sata1 \
    "${sata_blockdev[@]}" \
    -device ide-hd,drive=sata0,bus=sata1.0 \
    -device edu \
    ${irq_nic[@]+"${irq_nic[@]}"} \
    "$@"
