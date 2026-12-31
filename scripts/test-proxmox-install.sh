#!/usr/bin/env bash
# The installer's work (docs/install-to-disk.md) on a real x86-64 processor: a VM on a Proxmox server (tools/proxmox.py) starts from a USB
# stick, and the Amiga prepares a blank disk. After a restart the test partitions the new drive and copies Workbench there. Then
# the VM starts from that disk without the stick, from UEFI and from a BIOS. scripts/test-install.sh is the same in QEMU, and looks closer.
#
#   scripts/build-driver-rom.sh; scripts/fetch-amipart.sh; scripts/test-proxmox-install.sh
#
# FIRMWARE=uefi or bios: what starts the stick. MENU= as in scripts/test-proxmox-usb.sh.
# SIZE= the disk's in GB (default 8), DISKS= the storage for it (default local-lvm).
# KEEP=DIR for the logs, the installer's log and pictures. TIMEOUT= seconds for the installation.
#
# WHAT IT DOES TO THE VM: it is stopped, and gets a new disk as sata0, which is DELETED at the end; one that is there before is taken from it, which leaves an
# unused disk. No other disk is written to: with one more on SATA or IDE the test does not start. Firmware, display, tablet and usb0 to usb2 are changed, and put back at the end.
# It needs a serial port and an EFI disk, as scripts/test-proxmox.sh says. Never run two tests on the VM at a time.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
FIRMWARE="${FIRMWARE:-uefi}" INPUT=usb TIMEOUT="${TIMEOUT:-600}" SIZE="${SIZE:-8}" DISKS="${DISKS:-local-lvm}"
devices=(keyboard mouse) VDEV="sata.device 1" STICK_AT=$((256 << 20))
case "$FIRMWARE" in
    uefi) bios=ovmf ;;
    bios) bios=seabios MENU="${MENU:-2}" ;;
    *) echo "error: no FIRMWARE=$FIRMWARE" >&2; exit 1 ;;
esac
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-proxmox-install.XXXXXX")" STICK="$TMP/stick.img"
# shellcheck source=lib/proxmox-stick.sh
. scripts/lib/proxmox-stick.sh
fail() {
    echo "FAIL: $1 ($FIRMWARE)" >&2
    tail -4 "$TMP/usb.log" "$TMP/serial.log" 2>/dev/null | cut -c1-160 >&2 || true
    exit 1
}
clean_up() { # the test's disk, by its name: other unused ones are not ours
    local config volume unused
    # BEFORE has a sata0 only if the one of before could not be taken away, and then there is none of ours.
    ! grep -q '^sata0 ' <<<"$BEFORE" || return 0
    config="$(vm config)" || return 1
    volume="$(sed -n 's/^sata0 = \([^,]*\).*/\1/p' <<<"$config")"
    [ -n "$volume" ] || return 0
    vm set sata0= || return 1
    config="$(vm config)" || return 1
    unused="$(awk -v "volume=$volume" '/^unused/ && $3 == volume { print $1 }' <<<"$config")"
    [ -n "$unused" ] && vm set "$unused="
}
# The Amiga finds its disks by number, and sees all of these.
CONFIG_NOW="$(vm config)" # by itself: no answer must not look like no disks
others="$(grep -E '^(sata[1-9]|ide)' <<<"$CONFIG_NOW" | grep -v 'media=cdrom' || true)"
[ -z "$others" ] || { echo "error: the VM has other disks that the Amiga could write to: $others" >&2; exit 1; }

cat >"$TMP/script.txt" <<END
OPEN $VDEV
INIT NEW
ADDPART NAME=HD0 LOW=START HIGH=+48M TYPE=DOS3 BOOTPRI=0 BOOTABLE VOLNAME=Workbench
WRITE
CLOSE
END
# The Amiga goes on only if the installer's answers are these, and any error here is a no.
cat >"$TMP/right.rexx" <<'RIGHT'
/* NAME VARIABLE=VALUE/VARIABLE=VALUE...: makes T:NAME-is-right */
PARSE ARG name pairs
pairs = STRIP(pairs)
DO UNTIL pairs = ''
    PARSE VAR pairs variable '=' value '/' pairs
    IF ~OPEN('f', 'ENV:M68KI_'variable, 'R') THEN EXIT 5
    answer = READCH('f', 200)
    CALL CLOSE('f')
    IF answer ~== value THEN EXIT 5
END
CALL OPEN('f', 'T:'name'-is-right', 'W')
CALL CLOSE('f')
RIGHT
{
    "$XDFTOOL" -r nondistribution/m68k-machine.hdf type S/User-Startup | sed '/^AMIGA/d'
    cat <<END
FailAt 30
If EXISTS SYS:installed
  SYS:EventLog RAM:events.log 5 SERIAL
  Wait 9999
EndIf
If EXISTS SYS:prepared
  M68K:INSTALL/AmiPart >SYS:info.txt DEV=${VDEV/ /:} INFO
  M68K:INSTALL/AmiPart >SYS:part.txt SCRIPT S:test-script FORCE
  Wait 5
  Copy SYS: Workbench: ALL CLONE QUIET
  Echo >Workbench:installed "\$RC"
  Wait 5
  Echo >SYS:second "SECOND" "PART" "OVER"
  Wait 9999
EndIf
M68K:INSTALL/DiskWork SCAN
Copy T:Install-to-disk.log SYS:install.log
Copy ENV:M68KI_#? SYS:scan
RX S:right.rexx scan Count=1/Dev0=sata.device 0
If NOT EXISTS T:scan-is-right
  Echo >SYS:failed "NOT" "PREPARED"
  Wait 9999
EndIf
M68K:INSTALL/DiskWork PREPARE sata.device 0 REST
Copy T:Install-to-disk.log SYS:install.log
Copy ENV:M68KI_Result SYS:result.txt
Copy ENV:M68KI_Drive SYS:drive.txt
RX S:right.rexx prepare Result=OK PREPARE/Drive=${VDEV/ / unit }
If NOT EXISTS T:prepare-is-right
  Echo >SYS:failed "NOT" "PREPARED"
  Wait 9999
EndIf
Wait 3
Echo >SYS:prepared "x"
Echo >SYS:first "FIRST" "PART" "OVER"
Wait 5
C:Reboot
END
} >"$TMP/startup.txt"
cp nondistribution/m68k-machine.hdf "$TMP/live.hdf"
"$XDFTOOL" "$TMP/live.hdf" delete S/User-Startup + write "$TMP/startup.txt" S/User-Startup \
    + write "$TMP/script.txt" S/test-script + write "$TMP/right.rexx" S/right.rexx + write nondistribution/emu68/EventLog EventLog + makedir scan >/dev/null
KICKSTART="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" HDF="$TMP/live.hdf" \
    DRIVERS=nondistribution/DRIVERS.ROM OUT="$STICK" scripts/build-usb-image.sh >/dev/null

start_with_stick "sata0=$DISKS:$SIZE"
choose_stick

live() { "$XDFTOOL" -r "$TMP/live-now.hdf" "$@"; }
look() {
    dd if="$STICK" of="$TMP/live-now.hdf" bs=1048576 skip=256 2>/dev/null
    live type install.log >"$TMP/install.log" 2>/dev/null || true
}
on_stick() {
    python3 -I -c 'import sys
f = open(sys.argv[1], "rb"); f.seek(int(sys.argv[2])); sys.exit(sys.argv[3].encode() not in f.read())' "$STICK" $STICK_AT "$1"
}
END_AT=$((SECONDS + TIMEOUT))
for part in FIRST SECOND; do
    until on_stick "$part PART OVER"; do
        ! stopped || { look; fail "the board stopped"; }
        if on_stick "NOT PREPARED"; then
            sleep 3
            look
            fail "found $(live type scan/M68KI_Count) blank disks; PREPARE: $(live read result.txt "$TMP/result.log" >/dev/null 2>&1 && cat "$TMP/result.log" || echo "not tried")"
        fi
        { kill -0 $SERIAL && kill -0 $USB; } 2>/dev/null || { look; fail "a connection ended"; }
        [ $SECONDS -lt $END_AT ] || { look; fail "not in time: the $part part"; }
        sleep 2
    done
done
sleep 5
say quit
wait $USB || fail "the devices"
USB=
cp "$TMP/serial.log" "$TMP/installation.log"
look
echo "found: $(live type scan/M68KI_Count): $(live type scan/M68KI_Disk0); $(live type scan/M68KI_Others) other"
[ "$(live type scan/M68KI_Count)" = 1 ] && [ "$(live type scan/M68KI_Others)" = 1 ] || fail "not the blank disk, and the stick as another"
[ "$(live type result.txt)" = "OK PREPARE" ] || fail "PREPARE: $(live type result.txt)"
[ "$(live type drive.txt)" = "${VDEV/ / unit }" ] || fail "the new drive is $(live type drive.txt), not $VDEV"
live type info.txt | tee "$TMP/info.log"
grep -q "No valid RDB found" "$TMP/info.log" || fail "the new drive was not empty"

vm stop
vm set boot=order=sata0 usb0= usb1= usb2=
for bios in ovmf seabios; do
    kill $SERIAL 2>/dev/null || true
    wait $SERIAL 2>/dev/null || true
    vm set bios=$bios
    : >"$TMP/serial.log"
    vm start
    listen
    end=$((SECONDS + 180))
    until listening; do
        ! stopped || fail "the board stopped, from the disk by $bios"
        kill -0 $SERIAL 2>/dev/null || fail "the serial connection ended"
        [ $SECONDS -lt $end ] || fail "it does not start from the disk by $bios"
        sleep 1
    done
    [ $bios != ovmf ] || grep -qa "BdsDxe: starting .*Sata(" "$TMP/serial.log" || fail "UEFI has started something else"
    cp "$TMP/serial.log" "$TMP/disk-$bios.log"
    if [ -n "${KEEP:-}" ] && command -v sips >/dev/null; then
        open_screen
        screen screenshot "$TMP/disk.ppm" 2>/dev/null && sips -s format png "$TMP/disk.ppm" --out "$TMP/disk-$bios.png" >/dev/null || echo "(no picture)"
    fi
    echo "starts from the disk without the stick: $bios"
    vm stop
done
echo "ALL PASS: Proxmox, a blank disk is prepared from a USB stick with $FIRMWARE, and starts without it from UEFI and from a BIOS"
