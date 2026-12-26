#!/usr/bin/env bash
# Patches an already-built amibake HDF with PrismNet, a TCP/IP stack for classic
# Amigas (https://github.com/lainejones/PrismNet), on Emu68's virtionet.device, with
# DHCP (docs/pcie-library.md section 14.6). pcie.library comes from the pcibridge
# board ROM, so none is installed. LIBRARY=prometheus: on our own virtionet.device
# instead, with prometheus.library, which is installed (docs/pci-library.md section 2a).
# LIBRARY=openpci: on Benjamin Vernoux' openpci_8139.device of 2005 and his
# openpci.library, over our prometheus.library (docs/pci-library.md section 2b).
#
# DRIVER_FILE= another SANA-II driver than the library's own.
#
# PrismNet is GPL-3.0-only: its released binaries are run as they are, never copied
# from, and stay in nondistribution/. This installs what its own installer would for
# a DHCP set-up without servers and shares, plus its test tools.
#
# Usage: patch-prismnet-hdf.sh <PrismNet directory, unpacked> [out.hdf] [user-startup lines file]
#   out.hdf defaults to nondistribution/m68k-machine-prismnet.hdf. The source image is
#   nondistribution/m68k-machine.hdf, or $M68K_TEST_HDF.
#   Without the third argument PrismNet starts when a program first needs it.
# Requires xdftool (amitools).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# shellcheck source=lib/xdf.sh
. "$SCRIPT_DIR/lib/xdf.sh"
xdf_find

[ $# -ge 1 ] || { echo "usage: $0 <PrismNet directory> [out.hdf] [user-startup lines file]" >&2; exit 2; }
PRISM="$1"
OUT="${2:-$REPO_ROOT/nondistribution/m68k-machine-prismnet.hdf}"
LINES="${3:-/dev/null}"
SRC="${M68K_TEST_HDF:-$REPO_ROOT/nondistribution/m68k-machine.hdf}"
case "${LIBRARY:-pcie}" in
    pcie) DEV="$REPO_ROOT/nondistribution/emu68/virtionet.device" ;;
    prometheus) DEV="$REPO_ROOT/m68k/virtionet-device/virtionet.device" ;;
    openpci) DEV="$REPO_ROOT/nondistribution/openpci/openpci_8139.device" ;;
    *) echo "error: LIBRARY is pcie, prometheus or openpci" >&2; exit 1 ;;
esac
DEV="${DRIVER_FILE:-$DEV}"
[ -f "$SRC" ] || { echo "error: source image not found: $SRC" >&2; exit 1; }
[ -f "$DEV" ] || { echo "error: $DEV not found; see nondistribution/README.md" >&2; exit 1; }
[ -f "$PRISM/C/PrismNet" ] || { echo "error: no C/PrismNet in $PRISM" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/patch-prismnet-hdf.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
cp "$SRC" "$OUT"

printf 'DEVICE=%s UNIT=0\nCONFIG=DHCP\n' "${DEV##*/}" >"$TMP/eth0"
printf 'AUTOSTART=YES\nCOMMAND=C:PrismNet\n' >"$TMP/startup"
printf 'amiga\n' >"$TMP/hostname"
"$XDFTOOL" -r "$OUT" read S/User-Startup "$TMP/user.orig" >/dev/null
cat "$TMP/user.orig" "$LINES" >"$TMP/user.new"

E=Prefs/Env-Archive/PrismNet
FILES=()
ARGS=(makedir Devs/Networks + makedir "$E" + makedir "$E/interfaces" + delete S/User-Startup)
put() { ARGS+=(+ write "$1" "$2"); FILES+=("$1" "$2"); }
put "$DEV" "Devs/Networks/${DEV##*/}"
ABSENT=(pcie.library bcmpcie.library prometheus.library)
if [ "${LIBRARY:-pcie}" != pcie ]; then
    put "$REPO_ROOT/m68k/prometheus-library/prometheus.library" Libs/prometheus.library
    ABSENT=(pcie.library bcmpcie.library)
fi
if [ "${LIBRARY:-pcie}" = openpci ]; then
    put "$REPO_ROOT/nondistribution/openpci/openpci.library" Libs/openpci.library
    ARGS+=(+ makedir Prefs/Env-Archive/OpenPCI)
    put "$REPO_ROOT/nondistribution/openpci/openpci_8139_0.config" Prefs/Env-Archive/OpenPCI/openpci_8139_0.config
fi
put "$PRISM/Libs/bsdsocket.library" Libs/bsdsocket.library
put "$PRISM/Libs/usergroup.library" Libs/usergroup.library
for f in PrismNet NetCtl S2Devs ping traceroute nslookup wget ftp; do put "$PRISM/C/$f" "C/$f"; done
put "$PRISM/Tools/Net/httpbench" C/httpbench
put "$PRISM/Prefs/PrismNet" Prefs/PrismNet
put "$PRISM/Prefs/PrismNet.info" Prefs/PrismNet.info
put "$PRISM/Tools/PrismMon" Tools/PrismMon
put "$PRISM/Tools/PrismMon.info" Tools/PrismMon.info
put "$TMP/eth0" "$E/interfaces/eth0"
put "$TMP/startup" "$E/startup"
put "$TMP/hostname" "$E/hostname"
put "$TMP/user.new" S/User-Startup
"$XDFTOOL" "$OUT" "${ARGS[@]}"

for ((i = 0; i < ${#FILES[@]}; i += 2)); do xdf_verify "$OUT" "${FILES[i + 1]}" "${FILES[i]}" "$TMP"; done
xdf_assert_absent "$OUT" Libs "${ABSENT[@]}"
echo "==> wrote $OUT"
