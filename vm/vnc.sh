# Sourced by the run scripts. With VNC=[host]:N set, fills the array
# vnc_qemu_args with a password-protected VNC server on port 5900+N and
# prints how to connect. macOS Screen Sharing refuses servers without a
# password, so there always is one unless VNC_PASSWORD is set but empty.
#
# VNC_PASSWORD=secret   use this password (VNC authentication uses at most
#                       8 characters); unset, a random one is made each run
# The password is also written to $TMPDIR/m68k-machine-vnc-N.pw (mode 600),
# where tools/rfb_client.py finds it.
vnc_qemu_args=()
if [ -n "${VNC:-}" ]; then
    vnc_host="${VNC%:*}"; vnc_disp="${VNC##*:}"
    [ "$vnc_host" != "$VNC" ] || { echo "error: VNC must be :N or host:N (e.g. VNC=:1)" >&2; exit 1; }
    case "$vnc_disp" in ''|*[!0-9]*) echo "error: VNC must be :N or host:N (e.g. VNC=:1)" >&2; exit 1 ;; esac
    vnc_port=$((5900 + vnc_disp))
    case "$vnc_host" in ''|0.0.0.0|'[::]') vnc_connect=localhost ;; *) vnc_connect="$vnc_host" ;; esac
    if [ -n "${VNC_PASSWORD+set}" ]; then
        vnc_pw="$VNC_PASSWORD"
    else
        vnc_pw="$(head -c 6 /dev/urandom | base64 | tr '+/' 'xy')"
    fi
    if [ -n "$vnc_pw" ]; then
        [ "${#vnc_pw}" -le 8 ] || echo "warning: VNC uses only the first 8 characters of VNC_PASSWORD" >&2
        vnc_pwfile="${TMPDIR:-/tmp}"; vnc_pwfile="${vnc_pwfile%/}/m68k-machine-vnc-$vnc_disp.pw"
        (umask 077; rm -f "$vnc_pwfile"; printf '%s' "$vnc_pw" > "$vnc_pwfile")
        vnc_qemu_args=(-object "secret,id=vncpw,file=$vnc_pwfile" -display none -vnc "$VNC,password-secret=vncpw")
        {
            echo "==> VNC on $vnc_connect:$vnc_port, password: $vnc_pw"
            echo "    macOS Screen Sharing: open 'vnc://:$vnc_pw@$vnc_connect:$vnc_port'"
            echo "    (password also in $vnc_pwfile)"
        } >&2
    else
        vnc_qemu_args=(-display none -vnc "$VNC")
        echo "==> VNC on $vnc_connect:$vnc_port, no password (macOS Screen Sharing needs one)" >&2
    fi
fi
