# shellcheck shell=bash
# For the tests in which the Proxmox VM starts from a USB stick (scripts/test-proxmox-usb.sh, test-proxmox-install.sh). Sourced once
# TMP is set, which it removes at the end; with that, the VM is stopped and its settings are put back.
#
# They have: FIRMWARE (uefi, bios) and its name for Proxmox in `bios`, MENU, INPUT, `devices`, STICK (the image), KEEP, and fail().
SERIAL='' VNC='' USB='' BEFORE=''
PORT="$(python3 -c 'import socket; s = socket.create_server(("127.0.0.1", 0)); print(s.getsockname()[1])')"
vm() { python3 tools/proxmox.py "$@"; }
clean_up() { :; } # for a test that has more to put back, once the VM is stopped
finish() {
    for pid in $SERIAL $VNC $USB; do kill "$pid" 2>/dev/null || true; done
    if [ -n "$BEFORE" ]; then
        [ "$(vm status)" = stopped ] || vm stop || true
        clean_up || echo "WARNING: the test's disk is still there" >&2
        put_back || echo "WARNING: the VM's settings are not as they were" >&2
    fi
    [ -z "${KEEP:-}" ] || { mkdir -p "$KEEP"; cp "$TMP"/*.log "$TMP"/*.png "$KEEP/" 2>/dev/null || true; }
    rm -rf "$TMP" "$HOME/.cache/m68k-proxmox-vnc-$PORT"
}
trap finish EXIT
# A boot order with a disk that is gone would be refused, and every other setting with it.
without_sata0() { sed -E -e '/^sata0 = /d' -e '/^boot = order=/s/([=;])sata0(;|$)/\1/' -e '/^boot = /s/;$//' -e '/^boot = order=$/d'; }
put_back() {
    local key line settings=()
    for key in bios vga tablet boot usb0 usb1 usb2; do
        line="$(sed -n "s/^$key = //p" <<<"$BEFORE")"
        settings+=("$key=$line")
    done
    vm set "${settings[@]}"
}
listen() { # at once: what is said before that is lost
    python3 tools/proxmox.py serial >>"$TMP/serial.log" 2>&1 &
    SERIAL=$!
}
# In a shell of its own: with nobody at the other end it is killed, and this one still has to clean up.
say() { (printf '%s\n' "$@" >&3) || fail "the devices are gone"; }
start_with_stick() { # more settings for the VM
    [ "$(vm status)" = stopped ] || vm stop
    BEFORE="$(vm config)"
    ! grep -q '^sata0 ' <<<"$BEFORE" || { vm set sata0=; BEFORE="$(without_sata0 <<<"$BEFORE")"; }
    vm set "$@" bios=$bios vga=qxl tablet=0 boot=order=usb0 usb0=spice,usb3=1 usb1=spice,usb3=1 usb2=spice,usb3=1
    vm start
    listen
    mkfifo "$TMP/commands"
    python3 tools/proxmox_usb.py "stick=$STICK" ${devices[@]+"${devices[@]}"} <"$TMP/commands" >"$TMP/usb.log" 2>&1 &
    USB=$!
    exec 3>"$TMP/commands"
    for _ in $(seq 40); do [ "$(grep -c 'plugged in' "$TMP/usb.log")" = $((1 + ${#devices[@]})) ] && break; sleep 0.5; done
    kill -0 $USB 2>/dev/null || fail "the devices were not plugged in"
}
password() { # of the next connection
    local file="$HOME/.cache/m68k-proxmox-vnc-$PORT"
    for _ in $(seq 100); do [ ! -s "$file" ] || break; sleep 0.1; done
    cat "$file"
}
screen() { VNC_PASSWORD="$(password)" python3 tools/rfb_client.py "$@" --to "127.0.0.1:$PORT" >/dev/null; }
open_screen() { # just before it is used: a password that waits too long is no longer taken
    [ -z "$VNC" ] || { kill "$VNC" 2>/dev/null || true; wait "$VNC" 2>/dev/null || true; }
    rm -f "$HOME/.cache/m68k-proxmox-vnc-$PORT"
    python3 -u tools/proxmox.py vnc "$PORT" >"$TMP/vnc.log" 2>&1 &
    VNC=$!
}
# Firmware looks for disks when it starts, and has to find them, so it starts again. UEFI not before it is done with its settings:
# they are on the EFI disk, and a reset while it writes there can leave a VM that never starts again.
said() { grep -qa "BdsDxe: " "$TMP/serial.log"; }
SILENT=0 # how often in a row
restart() {
    if [ "$FIRMWARE" = uefi ]; then
        for _ in $(seq 40); do said && break; sleep 1; done
        if said; then
            SILENT=0
        else # one in ten restarts of our VM ends so, at "Start boot option", and by now it writes nothing
            kill -0 $SERIAL 2>/dev/null || fail "the serial connection ended"
            SILENT=$((SILENT + 1))
            [ $SILENT -lt 3 ] ||
                fail "UEFI says nothing. If it does so every time, the VM needs a new EFI disk (the line is in scripts/test-proxmox.sh)"
            echo "(UEFI hangs, so once more)"
        fi
    else
        open_screen # before the menu, which does not wait long
        for _ in $(seq 20); do [ ! -s "$HOME/.cache/m68k-proxmox-vnc-$PORT" ] || break; sleep 0.5; done
    fi
    vm reset
    cat "$TMP/serial.log" >>"$TMP/before.log"
    : >"$TMP/serial.log" # what is asked of it from here on is about this start
}

# In time for the menu there is only the PC's keyboard: firmware looks for one on USB later.
menu() { # the keys that choose the stick, once the menu is open
    if [ "$FIRMWARE" = uefi ]; then
        # It is on the serial port as well, each character with its place.
        python3 -I - "$TMP/serial.log" <<'END'
import re, sys
text = open(sys.argv[1], "rb").read().decode("utf-8", "replace").rpartition('starting Boot0000 "BootManagerMenuApp"')[2]
rows = {}
for row, column, what in re.findall(r"\x1b\[(\d+);(\d+)H([^\x1b]+)", text):
    rows.setdefault(int(row), {})[int(column)] = what
lines = {row: "".join(parts[c] for c in sorted(parts)) for row, parts in rows.items()}
find = lambda name: next((row for row, line in lines.items() if name in line), None)
title, stick, end = find("Please select boot device"), find("m68k-machine stick"), find("ESC to exit")
if not (title and stick and end):
    sys.exit(1)
print("down " * (stick - title - 2) + "ret")  # a line is between them
END
        return
    fi
    # One more Esc would close SeaBIOS', so the lines of text on the screen say whether it is open.
    screen screenshot "$TMP/menu.ppm" 2>/dev/null || return 1
    python3 -I - "$TMP/menu.ppm" <<'END' || return 1
import sys
_, size, _, pixels = open(sys.argv[1], "rb").read().split(b"\n", 3)
w, h = map(int, size.split())
rows = [any(pixels[y * w * 3 : (y + 16) * w * 3]) for y in range(0, h - 15, 16)]
sys.exit(not (w == 720 and rows[:5] == [True, True, True, False, True] and sum(rows) >= 5))
END
    echo "$MENU"
}
# It asks for a moment only, and whoever misses it starts again. UEFI may start the stick by itself then, and has to be stopped
# before the Amiga writes to it. (SeaBIOS is busy with an empty disk and the network.)
passed_by() { grep -qa 'BdsDxe: loading .*m68k-machine stick' "$TMP/serial.log"; }
choose_stick() {
    local try key choice='' PATIENCE=20
    [ "$FIRMWARE" = uefi ] || PATIENCE=30 # each look at its screen takes a new connection
    for try in 1 2 3 4 5; do
        [ "$try" = 1 ] || echo "(no boot menu, so once more)"
        restart
        if [ "$FIRMWARE" = uefi ]; then
            for _ in $(seq 9); do passed_by || menu >/dev/null || vm keys esc esc esc; done
        fi
        MENU_BY=$((SECONDS + PATIENCE))
        until choice="$(menu)" || [ $SECONDS -ge $MENU_BY ] || passed_by; do
            if [ "$FIRMWARE" = bios ]; then vm keys esc; else sleep 1; fi
        done
        [ -z "$choice" ] || sleep 1 # for a last Esc, which closes the menu
        ! passed_by || choice=''
        [ -z "$choice" ] || break
    done
    [ -n "$choice" ] || fail "the boot menu does not open, or without the stick"
    read -ra choice <<<"$choice"
    if [ -n "${KEEP:-}" ] && command -v sips >/dev/null; then # only to look at, and it can come as the display changes its mode
        [ "$FIRMWARE" = bios ] || open_screen
        [ "$FIRMWARE" = bios ] || screen screenshot "$TMP/menu.ppm" 2>/dev/null || echo "(no picture of the menu)"
        [ ! -s "$TMP/menu.ppm" ] || sips -s format png "$TMP/menu.ppm" --out "$TMP/menu.png" >/dev/null
    fi
    if [ "$INPUT" = usb ]; then
        for key in "${choice[@]}"; do say "key ${key/ret/return}"; done
    else
        vm keys "${choice[@]}"
    fi
}

# What a board says when it is over.
stopped() { grep -qa "BOARD-PC: \(PANIC\|STOPPED\)\|\[PANIC\]\|CPU HALTED CLEANLY\|X64 Exception Type" "$TMP/serial.log"; }
listening() { grep -qa "EventLog is listening" "$TMP/serial.log"; }
