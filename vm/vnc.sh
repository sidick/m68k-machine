# Sourced by the run scripts. With VNC=[host]:N[,qemu-vnc-options] set,
# fills the array vnc_qemu_args with a password-protected VNC server on
# port 5900+N and prints how to connect. macOS Screen Sharing refuses
# servers without a password, so there always is one unless VNC_PASSWORD is
# set but empty.
#
# VNC_PASSWORD=secret   use this password (VNC authentication uses at most
#                       8 bytes); unset, a random one is made each run
# The password is also written to vnc-N.pw in a private per-user directory,
# $XDG_RUNTIME_DIR/m68k-machine or else ~/.cache/m68k-machine (mode 700;
# never a shared /tmp, where someone else could plant the file first), where
# tools/rfb_client.py finds it.

# Percent-encodes $1 for a URL, byte by byte (od does the splitting; bash
# 3.2 mangles non-ASCII bytes itself).
vnc_urlencode() {
    local out="" h
    for h in $(printf '%s' "$1" | od -An -tx1 -v); do
        case "$h" in
            3[0-9]|4[1-9a-f]|5[0-9a]|6[1-9a-f]|7[0-9a]|2d|2e|5f|7e) out="$out$(printf "\\x$h")" ;;
            *) out="$out%$(printf '%s' "$h" | tr a-f A-F)" ;;
        esac
    done
    printf '%s' "$out"
}

vnc_qemu_args=()
if [ -n "${VNC:-}" ]; then
    vnc_addr="${VNC%%,*}"
    vnc_host="${vnc_addr%:*}"; vnc_disp="${vnc_addr##*:}"
    case "$vnc_addr" in unix:?*) vnc_host=unix ;; unix:) vnc_host="$vnc_addr" ;; esac
    case "$vnc_host" in
        "$vnc_addr") echo "error: VNC must be :N or host:N (e.g. VNC=:1)" >&2; exit 1 ;;
        unix) vnc_disp=unix; vnc_where="${vnc_addr#unix:}" ;;
        *)  case "$vnc_disp" in ''|*[!0-9]*) echo "error: VNC must be :N or host:N (e.g. VNC=:1)" >&2; exit 1 ;; esac
            case "$vnc_host" in ''|0.0.0.0|'[::]') vnc_where=localhost ;; *) vnc_where="$vnc_host" ;; esac
            vnc_where="$vnc_where:$((5900 + vnc_disp))" ;;
    esac
    vnc_pwdir="${XDG_RUNTIME_DIR:-$HOME/.cache}/m68k-machine"
    mkdir -p "$vnc_pwdir" && chmod 700 "$vnc_pwdir"
    [ -O "$vnc_pwdir" ] && [ ! -L "$vnc_pwdir" ] ||
        { echo "error: $vnc_pwdir isn't a directory of your own" >&2; exit 1; }
    vnc_pwfile="$vnc_pwdir/vnc-$vnc_disp.pw"
    rm -f "$vnc_pwfile"
    vnc_opts=""; [ "$vnc_addr" = "$VNC" ] || vnc_opts=",${VNC#*,}"
    if [ -n "${VNC_PASSWORD+set}" ]; then
        vnc_pw="$VNC_PASSWORD"
    else
        vnc_pw="$(head -c 6 /dev/urandom | base64 | tr '+/' 'xy')"
    fi
    if [ -n "$vnc_pw" ]; then
        if command -v iconv >/dev/null; then
            printf '%s' "$vnc_pw" | iconv -f UTF-8 -t UTF-8 >/dev/null 2>&1 ||
                { echo "error: VNC_PASSWORD must be UTF-8 (QEMU rejects anything else)" >&2; exit 1; }
        fi
        vnc_bytes="$(LC_ALL=C; echo "${#vnc_pw}")"
        [ "$vnc_bytes" -le 8 ] || echo "warning: VNC uses only the first 8 bytes of VNC_PASSWORD" >&2
        case "$vnc_opts" in *,password*) echo "error: VNC sets its own password options; use VNC_PASSWORD" >&2; exit 1 ;; esac
        (umask 077; printf '%s' "$vnc_pw" > "$vnc_pwfile")
        vnc_qemu_args=(-object "secret,id=vncpw,file=$vnc_pwfile" -display none
                       -vnc "$vnc_addr,password-secret=vncpw$vnc_opts")
        vnc_url_pw="$(vnc_urlencode "$vnc_pw")"
        {
            echo "==> VNC on $vnc_where, password: $vnc_pw"
            [ "$vnc_disp" = unix ] ||
                echo "    macOS Screen Sharing: open 'vnc://:$vnc_url_pw@$vnc_where'"
            echo "    (password also in $vnc_pwfile)"
        } >&2
    else
        vnc_qemu_args=(-display none -vnc "$VNC")
        echo "==> VNC on $vnc_where, no password (macOS Screen Sharing needs one)" >&2
    fi
fi
