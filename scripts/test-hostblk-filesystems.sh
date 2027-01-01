#!/usr/bin/env bash
# hostblk's boot ROM loads the file systems that a disk brings in its RDB (docs/hostblk-protocol.md
# section 4b). In the hosted runner, with Kickstart:
#   1. an executable with every kind of hunk that the ROM knows, and PFS3: what is in memory is compared
#      with what tools/rdb-fs-check.py loads from the same file
#   2. a PFS3 partition is formatted, gets files, and gives them back
#   3. AmigaOS starts from a PFS3 partition
#   4. disks whose file system is damaged, in DAMAGED ways: each has to start all the same
#
# Needs Kickstart, the 3.2 disk and nondistribution/amipart/pfs3aio (PFS3= for another; Toni Wilen's, from
# https://github.com/tonioni/pfs3aio/releases), and amiga-gcc. KEEP=DIR leaves the files there.
# BOARD=q35: then 3 once more on the UEFI board in QEMU, where the host serves the disk. ARCH=aarch64 [ACCEL=hvf] for ARM.
# Run by hand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=lib/xdf.sh
. scripts/lib/xdf.sh
xdf_find
ROM="${KICKSTART_ROM:-nondistribution/A1200.47.115.rom}"
IMAGE=nondistribution/m68k-machine.hdf
PFS3="${PFS3:-nondistribution/amipart/pfs3aio}"
CC="${M68K_CC:-/opt/amiga/bin/m68k-amigaos-gcc}"
for f in "$ROM" "$IMAGE" "$PFS3" "$CC"; do
    [ -f "$f" ] || { echo "error: $f not found" >&2; exit 1; }
done
if [ -n "${KEEP:-}" ]; then
    mkdir -p "$KEEP"
    TMP="$KEEP"
else
    TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-hostblk-filesystems.XXXXXX")"
    trap 'rm -rf "$TMP"' EXIT
fi
CHECK=(python3 -I tools/rdb-fs-check.py)
fail() { echo "FAIL: $1" >&2; exit 1; }

cargo build -q --release -p machine-hosted
"$CC" -noixemul -O2 -Wall -o "$TMP/SegDump" m68k/segdump/segdump.c
"${CHECK[@]}" make "$TMP/hunks"

# The system disk's files, without its Startup-Sequence.
rm -rf "$TMP/files"
mkdir "$TMP/files"
"$XDFTOOL" -r "$IMAGE" unpack "$TMP/files" >/dev/null
FILES="$TMP/files/LiveWorkbench"
[ -d "$FILES/C" ] || fail "the system disk's files are not where they were"
cat >"$FILES/S/Startup-Sequence" <<'LINES'
FailAt 30
Stack 60000
C:Assign T: RAM:
If EXISTS SYS:from-pfs
  C:Copy C:Copy DH0:booted
  Echo >DH0:done "done"
  C:Wait 600
EndIf
SYS:SegDump >SYS:log 58585801 SYS:hunks.dump
SYS:SegDump >>SYS:log 50465303 SYS:pfs.dump
Echo >RAM:return ""
SYS:System/Format <RAM:return >>SYS:log DRIVE PF0: NAME One QUICK NOICONS
C:Copy SYS: PF0: ALL CLONE QUIET
C:Copy PF0:Libs SYS:back ALL QUIET
Echo >PF0:from-pfs "yes"
C:Wait 3
Echo >SYS:done "done"
C:Wait 600
LINES

disk() { # OUT
    rm -f "$1"
    rdbtool "$1" create size=100Mi + init rdb_cyls=16 + fsadd "$TMP/hunks" dostype=0x58585801 version=1.2 \
        + fsadd "$PFS3" dostype=PFS3 version=19.2 \
        + add start=16 end=2415 name=DH0 dostype=DOS3 bootable=True pri=0 \
        + add start=2416 end=6399 name=PF0 dostype=PFS3 bootable=True pri=-5 >/dev/null
    "$XDFTOOL" "$1" open part=DH0 + format Test DOS3 >/dev/null
}
run() { # DISK FRAMES LOG
    target/release/machine-hosted --rom "$ROM" --hostblk "$1" --hostblk-writable --cpu-speed max \
        --max-frames "$2" >"$3" 2>&1 || true
}
get() { "$XDFTOOL" -r "$1" open part=DH0 + read "$2" "$3" >/dev/null 2>&1; }

D="$TMP/disk.hdf"
disk "$D"
for f in "$FILES"/*; do "$XDFTOOL" "$D" open part=DH0 + write "$f" >/dev/null; done
"$XDFTOOL" "$D" open part=DH0 + write "$TMP/SegDump" SegDump >/dev/null
run "$D" "${FRAMES:-2500}" "$TMP/first.log"
rm -rf "$TMP"/{log,done,booted,back,hunks.dump,pfs.dump}
get "$D" log "$TMP/log" && cat "$TMP/log"
get "$D" done "$TMP/done" || fail "the first start did not get to its end"
get "$D" hunks.dump "$TMP/hunks.dump" || fail "the executable of every kind was not loaded"
"${CHECK[@]}" check "$TMP/hunks" "$TMP/hunks.dump"
get "$D" pfs.dump "$TMP/pfs.dump" || fail "PFS3 was not loaded"
"${CHECK[@]}" check "$PFS3" "$TMP/pfs.dump"
get "$D" back "$TMP/" || fail "nothing came back from the PFS3 partition"
diff -r "$FILES/Libs" "$TMP/back" || fail "files on the PFS3 partition are not the ones that went there"
echo "ok: PFS3 partition"

# The same disk, with PF0 before DH0.
rdbtool "$D" change 1 pri=5 >/dev/null
"$XDFTOOL" "$D" open part=DH0 + delete done >/dev/null
run "$D" "${FRAMES:-1500}" "$TMP/second.log"
get "$D" done "$TMP/done" || fail "AmigaOS did not start from the PFS3 partition"
get "$D" booted "$TMP/booted" && cmp "$TMP/booted" "$FILES/C/Copy" || fail "C: on the PFS3 partition is not right"
echo "ok: started from PFS3"
if [ "${BOARD:-}" = q35 ]; then
    "$XDFTOOL" "$D" open part=DH0 + delete done + delete booted >/dev/null
    M68K_CFG=vm/M68K.CFG KICKSTART_ROM="$ROM" BUILD_PROFILE=release ./scripts/run-qemu-q35.sh \
        -drive "file=$D,if=none,id=boot,format=raw" -device virtio-blk-pci,drive=boot >"$TMP/q35.log" 2>&1 &
    QPID=$!
    for _ in $(seq "${TIMEOUT:-180}"); do
        sleep 1
        ! get "$D" done "$TMP/done" || break
        kill -0 "$QPID" 2>/dev/null || break
    done
    kill "$QPID" 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true
    rm -f "$TMP"/{done,booted}
    get "$D" done "$TMP/done" || fail "the UEFI board did not start from the PFS3 partition"
    get "$D" booted "$TMP/booted" && cmp "$TMP/booted" "$FILES/C/Copy" || fail "C: is not right on the UEFI board"
    echo "ok: the UEFI board, ${ARCH:-x86_64}, started from PFS3"
fi

# Only what it takes to say that DOS is there.
disk "$TMP/small.hdf"
printf 'Echo >SYS:done "done"\n' >"$TMP/small"
"$XDFTOOL" "$TMP/small.hdf" open part=DH0 + makedir S + write "$TMP/small" S/Startup-Sequence >/dev/null
# Undamaged it has to start as well, or the rest says nothing.
run "$TMP/small.hdf" 500 "$TMP/damaged.log"
get "$TMP/small.hdf" done "$TMP/done" || fail "the small disk does not start"
"$XDFTOOL" "$TMP/small.hdf" open part=DH0 + delete done >/dev/null
for ((n = 0; n < ${DAMAGED:-40}; n++)); do
    cp "$TMP/small.hdf" "$TMP/damaged.hdf"
    what="$("${CHECK[@]}" damage "$TMP/damaged.hdf" "$n")"
    run "$TMP/damaged.hdf" 500 "$TMP/damaged.log"
    # xdftool wants a good RDB: the first 512 blocks of the disk as it was.
    dd if="$TMP/small.hdf" of="$TMP/damaged.hdf" bs=512 count=512 conv=notrunc 2>/dev/null
    rm -f "$TMP/done"
    get "$TMP/damaged.hdf" done "$TMP/done" || fail "damage $n, $what: AmigaOS does not start"
    echo "ok: $what$(grep -q 'could NOT be loaded' "$TMP/damaged.log" && echo ', and said so')"
done
echo "ALL PASS: file systems from the RDB with hostblk"
