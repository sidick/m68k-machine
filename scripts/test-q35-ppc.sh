#!/usr/bin/env bash
# The PowerPC beside the 68k on a PC's board (docs/powerpc-library-notes.md section 5a): Emu68's powerpc.library, both halves from the
# stick by `ppc = yes`, and PPCProbe at the start of AmigaOS, which says over the serial port how it went.
#
#   scripts/fetch-powerpc-library.sh; scripts/patch-ppcprobe-hdf.sh; scripts/test-q35-ppc.sh
#
# ARCH=aarch64 [ACCEL=hvf] for the ARM board. BOARD=pc for board-pc, started off a stick from a BIOS, or with FIRMWARE=uefi from that. It needs scripts/build-driver-rom.sh too.
# SMP=N: processors of the computer, default 2. With more than one the PowerPC has to run on one of its own on a PC, and with 1, on
# the ARM board, or with SETTINGS='ppc_thread = no', in turns with the 68k. MODE=turns says so for an SMP= of another kind: 2,cores=1,threads=2.
# JIT=off or check: as `jit =` in M68K.CFG. The PowerPC has no native code with off, and its own is not checked with check.
# PROFILE=debug: with Rust's checks (not BOARD=pc). HDF=FILE: another disk, whose last words are AWAIT (default: PPCProbe's).
# REFUSED=REGEX: the board has to say that it does without, as REGEX, and go on. With PPC=DIR, where a file is missing or wrong, or
# KICKSTART_ROM=none, which starts AROS.
# SETTINGS='...': more lines for M68K.CFG. DRIVERS=FILE: another set, for the UEFI board too, which has none otherwise. SAYS=REGEX has to be in the log too.
# BOOTS=N: with HDF=nondistribution/ppc-soak/again.hdf (scripts/ppc-soak-images.sh), on which PPCProbe restarts the Amiga: N good runs of it.
# KEEP=DIR for the log and the disk. TIMEOUT= seconds. Needs licensed media CI does not have: run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}" PPC="${PPC:-nondistribution/ppc}"
SMP="${SMP:-2}" SRC="${HDF:-nondistribution/m68k-machine-ppcprobe.hdf}" AWAIT="${AWAIT:-PPCProbe: return code 0}"
[ "$ROM" != none ] || ROM=
for f in ${ROM:+"$ROM"} "$SRC"; do
    [ -f "$f" ] || { echo "error: $f not found; see the top of $0" >&2; exit 1; }
done
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-q35-ppc.XXXXXX")" QPID='' LOG=''
LOG="$TMP/serial.log"
# run-qemu-q35.sh becomes QEMU, so this is QEMU's own number.
stop() { [ -z "$QPID" ] || { kill "$QPID" && wait "$QPID"; } 2>/dev/null || true; }
trap 'stop; [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.hdf "$TMP"/*.img "$KEEP/" 2>/dev/null || true; }; rm -rf "$TMP"' EXIT
cp "$SRC" "$TMP/boot.hdf"
MORE="${JIT:+jit = $JIT\n}${SETTINGS:-}"
printf 'interactive = yes\ndisk = writable\n%s\nppc = yes\n%b\n' "$([ -n "${DRIVERS:-}" ] || echo drivers = no)" "$MORE" >"$TMP/M68K.CFG"
mkdir "$TMP/files"
[ -z "${DRIVERS:-}" ] || cp "$DRIVERS" "$TMP/files/DRIVERS.ROM"
[ ! -f "$PPC/ppc.rom" ] || cp "$PPC/ppc.rom" "$TMP/files/PPC.ROM"
[ ! -f "$PPC/powerpc.library" ] || cp "$PPC/powerpc.library" "$TMP/files/POWERPC.LIBRARY"

: >"$LOG"
if [ "${BOARD:-}" = pc ]; then
    printf '%b\n' "$MORE" >"$TMP/M68K.CFG"
    PPC="$PPC" OUT="$TMP/pc.img" HDF="$TMP/boot.hdf" CONFIG="$TMP/M68K.CFG" LIMINE=yes DRIVERS="${DRIVERS:-nondistribution/DRIVERS.ROM}" \
        KICKSTART="$ROM" scripts/build-usb-image.sh >/dev/null
    fw=()
    if [ "${FIRMWARE:-bios}" = uefi ]; then
        for f in "${OVMF_CODE:-}" /opt/homebrew/share/qemu/edk2-x86_64-code.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd; do
            [ ${#fw[@]} != 0 ] || [ ! -f "$f" ] || fw=(-drive "if=pflash,format=raw,readonly=on,file=$f")
        done
        [ ${#fw[@]} != 0 ] || { echo "error: no OVMF found; set OVMF_CODE" >&2; exit 1; }
    fi
    qemu-system-x86_64 ${fw[@]+"${fw[@]}"} -m 1024 -smp "$SMP" -display none -vga std -M q35,i8042=off -device qemu-xhci \
        -drive "file=$TMP/pc.img,format=raw,if=none,id=b" -device usb-storage,drive=b,bootindex=0 \
        -serial "file:$LOG" 2>"$TMP/qemu.log" &
else
    M68K_CFG="$TMP/M68K.CFG" ESP_FILE="$TMP/files" KICKSTART_ROM="$ROM" BUILD_PROFILE="${PROFILE:-release}" E1000E=no \
        ./scripts/run-qemu-q35.sh -smp "$SMP" -drive "file=$TMP/boot.hdf,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot \
        $([ "${ARCH:-x86_64}" != aarch64 ] || echo -device ramfb) >"$LOG" 2>&1 &
fi
QPID=$!

fail() {
    echo "FAIL: $1" >&2
    tr -d '\r' <"$LOG" | grep -a "ppc\|PPC\|PANIC\|panicked" | tail -20 | cut -c1-160 >&2 || true
    tail -3 "$LOG" | cut -c1-160 >&2
    exit 1
}
says() { grep -qa -- "$1" "$LOG"; }
END_AT=$((SECONDS + ${TIMEOUT:-900}))
still() { # waiting for $1
    kill -0 "$QPID" 2>/dev/null || fail "QEMU ended before: $1"
    ! says "BOARD-PC: \(PANIC\|STOPPED\)\|\[PANIC\]\|CPU HALTED CLEANLY\|PPC | Exception\|ppc: STUCK" || fail "it stopped before: $1"
    [ $SECONDS -lt $END_AT ] || fail "not in time: $1"
    sleep 0.5
}
await() { until says "$1"; do still "$1"; done; }

await "starting the guest\|reset vector: "
if [ -n "${REFUSED:-}" ]; then
    says "ppc = yes: NOT done, as .*$REFUSED" || fail "not that word about it: $REFUSED"
    await "progress: frame [0-9][0-9][0-9]"
    [ -z "${SAYS:-}" ] || says "$SAYS" || fail "not in the log: $SAYS"
    ! says "ppc: beside the 68k\|PPC |" || fail "there is a PowerPC all the same"
    echo "ALL PASS: no PowerPC ($REFUSED), ${BOARD:-${ARCH:-x86_64}}"
    exit
fi
says "ppc: beside the 68k" || fail "no PowerPC"
HOW="in turns with"
[ "$SMP" = 1 ] || [ "${ARCH:-x86_64}" != x86_64 ] || [ "${MODE:-}" = turns ] || HOW="on a processor of its own"
case "${SETTINGS:-}" in *"ppc_thread = no"*) HOW="in turns with" ;; esac
await "ppc: .*$HOW"
[ -z "${SAYS:-}" ] || says "$SAYS" || fail "not in the log: $SAYS"
if [ -n "${BOOTS:-}" ]; then
    until [ "$(grep -ac "PPCPROBE result: ALL PASS" "$LOG")" -ge "$BOOTS" ]; do
        ! says "PPCPROBE .*FAIL" || fail "PPCProbe after a restart"
        still "$BOOTS starts"
    done
    [ "$(grep -ac "Booting Emu68-PowerPC Kernel" "$LOG")" -ge "$BOOTS" ] || fail "the PowerPC was not restarted"
    echo "ALL PASS: PowerPC, ${BOARD:-${ARCH:-x86_64}}, $BOOTS starts of the Amiga"
    exit
fi
await "$AWAIT"
await "^ppc: [0-9]* instructions"
if [ -z "${HDF:-}" ]; then
    for line in "PPC | \[PPC\] Boot message received" "PPCPROBE what went back and forth: PASS" \
        "PPCPROBE it runs beside the 68k: PASS" "PPCPROBE result: ALL PASS"; do
        says "$line" || fail "no: $line"
    done
fi
! says "PPC | Exception" || fail "a crash of the PowerPC"
[ "$(grep -ac "Booting Emu68-PowerPC Kernel" "$LOG")" = 1 ] || fail "its kernel was started more than once"
case "${JIT:-on}" in
    off) ! says "^ppc: native code\|^jit: " || fail "native code with jit = off" ;;
    *) await "^ppc: .* jit: [1-9]"
       ! says "BLOCKS WRONG" || fail "native code of the 68k's that is wrong" ;;
esac
grep -a "^ppc: [0-9]" "$LOG" | tail -3 | tr -d '\r'
echo "ALL PASS: PowerPC ${HOW% with}, ${BOARD:-${ARCH:-x86_64}}, jit = ${JIT:-default}"
