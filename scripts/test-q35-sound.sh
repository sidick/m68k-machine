#!/usr/bin/env bash
# Sound on the UEFI board, end to end (docs/sound.md): Kickstart, pcie.library from the board
# ROM, AHI, and AmigaPorts' intelhd.audio on QEMU's Intel HDA controller. It needs the two fixes
# in docs/sound.md section 3: without them it finds nothing to play on, and this fails. The
# driver's own IntelHdTone plays 500 Hz on the left and 750 Hz on the right; QEMU records what
# the card puts out, and tools/check_tone.py listens to it.
#
# Needs licensed media and tools CI does not have, so it is run by hand:
#   a Kickstart ROM ($KICKSTART_ROM, default nondistribution/A1200.47.115.rom),
#   nondistribution/m68k-machine.hdf (amibake), nondistribution/ahi/ahi.device (docs/sound.md),
#   nondistribution/emu68/ with the FIXED driver (docs/sound.md section 2 has the command; what
#   build-amigaports-drivers.sh builds by default is without the fixes), xdftool, QEMU, OVMF.
#
# ARCH=aarch64 for the ARM board. CARD=intel-hda for the older controller (ICH6).
# SECONDS_OF_TONE=5. KEEP=DIR keeps the recording and the logs there.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"
# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
SECONDS_OF_TONE="${SECONDS_OF_TONE:-5}"
for f in "$ROM" nondistribution/m68k-machine.hdf nondistribution/ahi/ahi.device \
    nondistribution/emu68/{intelhd.audio,INTELHD,IntelHdTone,IntelHdInfo}; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-sound.XXXXXX")"
QPID=
# run-qemu-q35.sh builds first, so there may be no QEMU yet, or a cargo below it.
stop() {
    [ -z "$QPID" ] || { pkill -P "$QPID" || true; kill "$QPID" || true; } 2>/dev/null
    pkill -f "qemu-system-.*$TMP" 2>/dev/null || true
}
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.txt "$TMP"/*.wav "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT

HDF="$TMP/boot.hdf"
cp nondistribution/m68k-machine.hdf "$HDF"
# The end marker is not in the script as such, to be found in the image only when written.
cat >"$TMP/startup" <<END
FailAt 30
MakeDir RAM:Env RAM:T
Assign ENV: RAM:Env
Assign T: RAM:T
SYS:IntelHdInfo >SYS:info.txt
SYS:IntelHdTone >SYS:tone.txt $SECONDS_OF_TONE
Echo >SYS:done.txt "SOUND" "TEST" "OVER"
END
"$XDFTOOL" "$HDF" delete S/Startup-Sequence + write "$TMP/startup" S/Startup-Sequence \
    + write nondistribution/ahi/ahi.device Devs/ahi.device \
    + makedir Devs/AHI + write nondistribution/emu68/intelhd.audio Devs/AHI/intelhd.audio \
    + makedir Devs/AudioModes + write nondistribution/emu68/INTELHD Devs/AudioModes/INTELHD \
    + write nondistribution/emu68/IntelHdInfo IntelHdInfo \
    + write nondistribution/emu68/IntelHdTone IntelHdTone >/dev/null

LOG="$TMP/serial.log"
cp vm/M68K.CFG "$TMP/M68K.CFG"
echo "pci = pcie" >>"$TMP/M68K.CFG"
# hda-micro has a speaker. The other codecs only have a line output, which the driver leaves alone.
M68K_CFG="$TMP/M68K.CFG" KICKSTART_ROM="$ROM" BUILD_PROFILE=release ./scripts/run-qemu-q35.sh \
    -drive "file=$HDF,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
    -audiodev "wav,id=snd,path=$TMP/sound.wav,out.frequency=48000" \
    -device "${CARD:-ich9-intel-hda}" -device hda-micro,audiodev=snd >"$LOG" 2>&1 &
QPID=$!
for _ in $(seq 400); do
    ! grep -qa "SOUND TEST OVER" "$HDF" || break
    kill -0 "$QPID" 2>/dev/null || break
    sleep 1
done
sleep 2
stop
wait "$QPID" 2>/dev/null || true # the WAV file is whole when QEMU has ended

for f in info.txt tone.txt; do
    "$XDFTOOL" -r "$HDF" read "$f" "$TMP/$f" >/dev/null 2>&1 && cat "$TMP/$f" || echo "(no $f)"
done
grep -aE "8086:(2668|293e)" "$LOG" | sort -u | cut -c1-150 || true
fail() { echo "FAIL: $1" >&2; exit 1; }
grep -qa "SOUND TEST OVER" "$HDF" || { tail -5 "$LOG" >&2; fail "the test did not end"; }
grep -q "^AHI result 0," "$TMP/tone.txt" || fail "IntelHdTone did not play"
python3 -I tools/check_tone.py "$TMP/sound.wav" 500 750 "$SECONDS_OF_TONE"
echo "ALL PASS: intelhd.audio on QEMU's ${CARD:-ich9-intel-hda}"
