#!/usr/bin/env python3
"""Minimal RFB (VNC) client: screenshots, pointer and keys, for driving a
running m68k-machine VM over QEMU's VNC server (`VNC=:1` on
scripts/run-qemu-q35.sh or the vm/run-*.sh scripts) while a person can
watch the same display in a real VNC viewer.

Provenance: copied from the project owner's BSD-2 ~/src/amirfb
(tools/rfb_client.py, 2026-12-10), where it drives amirfb's in-guest RFB
server. Changed: this header, `--to host:port` on every command, and exact
reads in the handshake. Notes below about amirfb's server, Copperline and
amiberry are its original context; QEMU's server follows the same RFB rules.

Button bits match src/amiga/rfb_server.c's on_pointer(): bit0 (0x01) left,
bit1 (0x02) middle, bit2 (0x04) right/menu -- standard RFB PointerEvent
mask, but easy to get backwards (right is NOT bit1) since Intuition menus
need the right/menu button specifically (see `menu` below).

Usage (any command takes --to host:port; default 127.0.0.1:5901, = VNC=:1):
  python3 rfb_client.py screenshot <out.ppm> [host[:port]]
  python3 rfb_client.py click <x> <y> [--button N] [--double]
  python3 rfb_client.py move <x> <y>
  python3 rfb_client.py drag <x1> <y1> <x2> <y2> [--button N]
  python3 rfb_client.py menu <x0> <y0> [<x> <y> ...]
  python3 rfb_client.py menu-shots <out_prefix> <x0> <y0> [<x> <y> ...]

`menu` holds the right/menu button through each waypoint in turn (e.g. a
menu-bar title, then a submenu item) and releases at the last one -- the
Amiga Intuition menu gesture. `menu-shots` does the same but grabs a full
screenshot at every waypoint (out_prefix_0.ppm, _1.ppm, ..., _final.ppm
after release) on one held-open connection, useful for watching a pulldown
render/refresh over time.

Converts to PNG for viewing with e.g. `sips -s format png foo.ppm --out foo.png`
(macOS) or ImageMagick's `convert`.
"""
import socket
import struct
import sys
import time

DEFAULT_HOST = "127.0.0.1"
# issue #66: 5901, the live-testing convention, not the real 5900 -- both
# Copperline's --hostsocket-net host and amiberry's own bsdsocket
# emulation bridge the guest's RFB listener straight onto a real host
# socket, so testing on the standard port can collide with an already-
# running real VNC/Screen Sharing server on the host (confirmed live).
# Requires the guest's monitor icon (Devs:Monitors/AmiRFBMon) to have an
# active PORT=5901 ToolType -- see tests/copperline/README.md and the
# amiberry-live-testing skill. Override with host:port for anything else.
DEFAULT_PORT = 5901

BUTTON_LEFT = 0x01
BUTTON_MIDDLE = 0x02
BUTTON_RIGHT = 0x04  # the Amiga "menu" button

# Encodings -- see src/rfb/rfb_proto.h. ENC_RAW is the only one the simple
# free functions below (screenshot/click/drag/menu) advertise; Session
# advertises the full set so it can exercise (and validate) Hextile and the
# resize pseudo-encodings, which the simple path never touches.
ENC_RAW = 0
ENC_COPYRECT = 1
ENC_RRE = 2
ENC_HEXTILE = 5
ENC_PSEUDO_CURSOR = -239
ENC_PSEUDO_EXT_DESKTOP_SIZE = -308

HEXTILE_TILE_SIZE = 16
HEXTILE_RAW = 0x01
HEXTILE_BACKGROUND_SPEC = 0x02
HEXTILE_FOREGROUND_SPEC = 0x04
HEXTILE_ANY_SUBRECTS = 0x08
HEXTILE_SUBRECTS_COLOURED = 0x10


class RfbProtocolError(RuntimeError):
    """A server message violated the protocol invariant a real client relies
    on -- most importantly, a rect whose bounds exceed the client's
    currently-known desktop size (what TigerVNC reports as e.g. "Hextile
    out of bounds"). Session.read_update() raises this instead of silently
    misrendering, so a bug shows up here instead of only in a real viewer."""


def _handshake(host, port):
    s = socket.create_connection((host, port), timeout=10)
    s.settimeout(10)
    recv_exact(s, 12)  # ProtocolVersion
    s.sendall(b"RFB 003.008\n")
    n = recv_exact(s, 1)[0]
    types = recv_exact(s, n)
    if 1 not in types:
        raise RuntimeError(f"no None auth offered: {types!r}")
    s.sendall(bytes([1]))
    result = struct.unpack(">I", recv_exact(s, 4))[0]
    if result != 0:
        raise RuntimeError("security handshake failed")
    # ClientInit, shared: keeps other viewers connected (a person watching
    # while this drives the same QEMU session).
    s.sendall(bytes([1]))
    hdr = recv_exact(s, 24)
    width, height = struct.unpack(">HH", hdr[0:4])
    namelen = struct.unpack(">I", hdr[20:24])[0]
    name = recv_exact(s, namelen) if namelen else b""
    # SetPixelFormat: 32bpp/depth24 truecolour, big-endian-flag=0 (little-
    # endian on the wire), R/G/B max 255, shifts 0/8/16 -- chosen so the
    # wire byte order is exactly R,G,B,pad, matching how grab() below reads
    # px[0:3] as R,G,B. (Shifts 16/8/0 here would put the wire order as
    # B,G,R,pad instead -- got this backwards once already: showed a known
    # blue Workbench border as orange, an R/B channel swap, not a real
    # driver or palette issue.)
    pf = struct.pack(">BBBBHHHBBBxxx", 32, 24, 0, 1, 255, 255, 255, 0, 8, 16)
    s.sendall(struct.pack(">B3x", 0) + pf)
    return s, width, height, name


def connect(host=DEFAULT_HOST, port=DEFAULT_PORT):
    s, width, height, name = _handshake(host, port)
    s.sendall(struct.pack(">BxH", 2, 1) + struct.pack(">i", 0))  # SetEncodings: Raw only
    return s, width, height, name


def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise RuntimeError("connection closed")
        buf += chunk
    return buf


class Session:
    """A stateful RFB connection that tracks the client's own view of the
    desktop size and actually decodes Hextile (with the same bounds
    validation a real client performs), unlike the simple free functions
    above which only ever request Raw. Use this to reproduce/verify bugs
    that only show up via Hextile or the resize pseudo-encodings -- e.g.
    the 2026-07-26 bug where amirfb_send_full_frame() re-read the raw
    g_amirfb_active_width/height globals instead of the connection's
    already-announced c->width/c->height, so a full-frame rect sent right
    after a resize notification could disagree with the size just
    announced. A real client (TigerVNC) reported that as "HEXTILE_DECODE:
    Hextile out of bounds"; this class raises RfbProtocolError for the same
    underlying condition -- any rect (Raw or Hextile) whose bounds exceed
    the last-announced desktop size, or any Hextile subrect that exceeds
    its own tile.

    Only one RFB client can be connected to the guest at a time -- this
    single connection must do both the pointer/key injection to trigger
    whatever you're testing (e.g. driving ScreenMode prefs to switch modes)
    and the update reading/validation, since a second connection attempt
    would simply be refused while this one is open.
    """

    def __init__(self, host=DEFAULT_HOST, port=DEFAULT_PORT,
                 encodings=(ENC_HEXTILE, ENC_PSEUDO_EXT_DESKTOP_SIZE, ENC_PSEUDO_CURSOR, ENC_RAW)):
        self.sock, self.width, self.height, self.name = _handshake(host, port)
        enc_body = b"".join(struct.pack(">i", e) for e in encodings)
        self.sock.sendall(struct.pack(">BxH", 2, len(encodings)) + enc_body)
        self.img = bytearray(self.width * self.height * 3)

    def close(self):
        self.sock.close()

    def send_pointer(self, x, y, buttons):
        self.sock.sendall(struct.pack(">BBHH", 5, buttons, x, y))

    def request_update(self, incremental=False, x=0, y=0, w=None, h=None):
        w = self.width if w is None else w
        h = self.height if h is None else h
        self.sock.sendall(struct.pack(">BBHHHH", 3, 1 if incremental else 0, x, y, w, h))

    def _recv_exact(self, n):
        return recv_exact(self.sock, n)

    def _resize(self, new_w, new_h):
        self.width, self.height = new_w, new_h
        self.img = bytearray(new_w * new_h * 3)

    def _blit_raw_pixel(self, x, y, px4):
        if 0 <= x < self.width and 0 <= y < self.height:
            o = (y * self.width + x) * 3
            self.img[o:o + 3] = px4[0:3]

    def _decode_raw_rect(self, rx, ry, rw, rh):
        data = self._recv_exact(rw * rh * 4)
        for row in range(rh):
            src_row = data[row * rw * 4:(row + 1) * rw * 4]
            for col in range(rw):
                self._blit_raw_pixel(rx + col, ry + row, src_row[col * 4:col * 4 + 4])

    def _decode_hextile_rect(self, rx, ry, rw, rh):
        """RFC 6143 SS7.7.4. Mirrors src/rfb/rfb_encode.c's hex_encode_tile/
        hex_emit_runs exactly (subrect byte layout: (x<<4)|y, then
        ((w-1)<<4)|(h-1)) -- our encoder always emits h=1 runs, but this
        decodes the general case since that's what a real client does."""
        bg = b"\x00\x00\x00\x00"
        fg = b"\x00\x00\x00\x00"
        tiles_x = (rw + HEXTILE_TILE_SIZE - 1) // HEXTILE_TILE_SIZE
        tiles_y = (rh + HEXTILE_TILE_SIZE - 1) // HEXTILE_TILE_SIZE
        for ty in range(tiles_y):
            tile_y = ry + ty * HEXTILE_TILE_SIZE
            tile_h = min(HEXTILE_TILE_SIZE, rh - ty * HEXTILE_TILE_SIZE)
            for tx in range(tiles_x):
                tile_x = rx + tx * HEXTILE_TILE_SIZE
                tile_w = min(HEXTILE_TILE_SIZE, rw - tx * HEXTILE_TILE_SIZE)
                subenc = self._recv_exact(1)[0]
                if subenc & HEXTILE_RAW:
                    data = self._recv_exact(tile_w * tile_h * 4)
                    for row in range(tile_h):
                        src_row = data[row * tile_w * 4:(row + 1) * tile_w * 4]
                        for col in range(tile_w):
                            self._blit_raw_pixel(tile_x + col, tile_y + row,
                                                  src_row[col * 4:col * 4 + 4])
                    continue
                if subenc & HEXTILE_BACKGROUND_SPEC:
                    bg = self._recv_exact(4)
                if subenc & HEXTILE_FOREGROUND_SPEC:
                    fg = self._recv_exact(4)
                for row in range(tile_h):
                    for col in range(tile_w):
                        self._blit_raw_pixel(tile_x + col, tile_y + row, bg)
                if subenc & HEXTILE_ANY_SUBRECTS:
                    n_subrects = self._recv_exact(1)[0]
                    coloured = bool(subenc & HEXTILE_SUBRECTS_COLOURED)
                    for _ in range(n_subrects):
                        colour = self._recv_exact(4) if coloured else fg
                        xy = self._recv_exact(1)[0]
                        wh = self._recv_exact(1)[0]
                        sx, sy = xy >> 4, xy & 0x0F
                        sw, sh = (wh >> 4) + 1, (wh & 0x0F) + 1
                        if sx + sw > tile_w or sy + sh > tile_h:
                            raise RfbProtocolError(
                                f"Hextile out of bounds: subrect x={sx} y={sy} "
                                f"w={sw} h={sh} exceeds tile {tile_w}x{tile_h} "
                                f"at tile origin ({tile_x},{tile_y}) within rect "
                                f"({rx},{ry},{rw},{rh}); desktop is currently "
                                f"{self.width}x{self.height}")
                        for row in range(sh):
                            for col in range(sw):
                                self._blit_raw_pixel(tile_x + sx + col, tile_y + sy + row, colour)

    def _decode_ext_desktop_size(self, status, rw, rh, num_screens):
        body = self._recv_exact(4 + num_screens * 16)
        n_screens = body[0]
        if n_screens != num_screens:
            raise RfbProtocolError(
                f"ExtendedDesktopSize num-screens mismatch: rect x said "
                f"{num_screens}, body said {n_screens}")
        old_w, old_h = self.width, self.height
        self._resize(rw, rh)
        return {"status": status, "old": (old_w, old_h), "new": (rw, rh)}

    def _decode_cursor(self, w, h):
        bytespp = 4
        mask_row_bytes = (w + 7) // 8
        pixels = self._recv_exact(w * h * bytespp)
        mask = self._recv_exact(mask_row_bytes * h)
        self.last_cursor_pixels = pixels
        self.last_cursor_mask = mask
        self.last_cursor_w = w
        self.last_cursor_h = h

    def read_update(self):
        """Reads exactly one FramebufferUpdate message and decodes/validates
        every rect in it. Returns a list of per-rect result dicts (Raw/
        Hextile rects: {'kind', 'x', 'y', 'w', 'h'}; ExtendedDesktopSize:
        {'kind': 'resize', 'status', 'old', 'new'}). Raises
        RfbProtocolError on any bounds violation, or plain RuntimeError if
        the message isn't a FramebufferUpdate at all."""
        msg_type = self._recv_exact(1)[0]
        if msg_type != 0:
            raise RuntimeError(f"expected FramebufferUpdate (0), got {msg_type}")
        self._recv_exact(1)  # padding
        nrects = struct.unpack(">H", self._recv_exact(2))[0]
        results = []
        for _ in range(nrects):
            rx, ry, rw, rh, enc = struct.unpack(">HHHHi", self._recv_exact(12))
            if enc == ENC_PSEUDO_EXT_DESKTOP_SIZE:
                results.append({"kind": "resize", **self._decode_ext_desktop_size(ry, rw, rh, rx)})
                continue
            if enc == ENC_PSEUDO_CURSOR:
                self._decode_cursor(rw, rh)
                results.append({"kind": "cursor", "x": rx, "y": ry, "w": rw, "h": rh})
                continue
            if rx + rw > self.width or ry + rh > self.height:
                raise RfbProtocolError(
                    f"rect ({rx},{ry},{rw},{rh}) exceeds last-announced "
                    f"desktop size {self.width}x{self.height}")
            if enc == ENC_RAW:
                self._decode_raw_rect(rx, ry, rw, rh)
                results.append({"kind": "raw", "x": rx, "y": ry, "w": rw, "h": rh})
            elif enc == ENC_HEXTILE:
                self._decode_hextile_rect(rx, ry, rw, rh)
                results.append({"kind": "hextile", "x": rx, "y": ry, "w": rw, "h": rh})
            else:
                raise RuntimeError(f"unexpected encoding {enc} in rect ({rx},{ry},{rw},{rh})")
        return results

    def save_ppm(self, out_path):
        with open(out_path, "wb") as f:
            f.write(f"P6\n{self.width} {self.height}\n255\n".encode())
            f.write(bytes(self.img))
        print(f"wrote {out_path} ({self.width}x{self.height})")


def grab(s, width, height, out_path):
    """Non-incremental full-screen FramebufferUpdateRequest -> PPM."""
    s.sendall(struct.pack(">BBHHHH", 3, 0, 0, 0, width, height))
    msg_type = recv_exact(s, 1)[0]
    if msg_type != 0:
        raise RuntimeError(f"expected FramebufferUpdate, got {msg_type}")
    recv_exact(s, 1)  # padding
    nrects = struct.unpack(">H", recv_exact(s, 2))[0]
    img = bytearray(width * height * 3)
    for _ in range(nrects):
        rx, ry, rw, rh, enc_type = struct.unpack(">HHHHi", recv_exact(s, 12))
        if enc_type != 0:
            raise RuntimeError(f"expected Raw encoding, got {enc_type}")
        data = recv_exact(s, rw * rh * 4)
        for row in range(rh):
            src_row = data[row * rw * 4:(row + 1) * rw * 4]
            for col in range(rw):
                px = src_row[col * 4:col * 4 + 4]
                dst_x, dst_y = rx + col, ry + row
                if dst_x < width and dst_y < height:
                    o = (dst_y * width + dst_x) * 3
                    img[o:o + 3] = px[0:3]
    with open(out_path, "wb") as f:
        f.write(f"P6\n{width} {height}\n255\n".encode())
        f.write(bytes(img))
    print(f"wrote {out_path} ({width}x{height})")


def screenshot(out_path, host=DEFAULT_HOST, port=DEFAULT_PORT):
    s, width, height, name = connect(host, port)
    print(f"server: {width}x{height} name={name!r}")
    grab(s, width, height, out_path)
    s.close()


def send_pointer(s, x, y, buttons):
    s.sendall(struct.pack(">BBHH", 5, buttons, x, y))


def click(x, y, double=False, button=BUTTON_LEFT, host=DEFAULT_HOST, port=DEFAULT_PORT):
    s, width, height, name = connect(host, port)
    send_pointer(s, x, y, 0)
    time.sleep(0.05)
    send_pointer(s, x, y, button)
    time.sleep(0.05)
    send_pointer(s, x, y, 0)
    if double:
        time.sleep(0.15)
        send_pointer(s, x, y, button)
        time.sleep(0.05)
        send_pointer(s, x, y, 0)
    time.sleep(0.1)
    s.close()
    print(f"{'double-' if double else ''}clicked at {x},{y}")


def move(x, y, host=DEFAULT_HOST, port=DEFAULT_PORT):
    s, width, height, name = connect(host, port)
    send_pointer(s, x, y, 0)
    time.sleep(0.1)
    s.close()
    print(f"moved to {x},{y}")


def drag(x1, y1, x2, y2, steps=10, button=BUTTON_LEFT, host=DEFAULT_HOST, port=DEFAULT_PORT):
    s, width, height, name = connect(host, port)
    send_pointer(s, x1, y1, 0)
    time.sleep(0.1)
    send_pointer(s, x1, y1, button)
    time.sleep(0.1)
    for i in range(1, steps + 1):
        x = x1 + (x2 - x1) * i // steps
        y = y1 + (y2 - y1) * i // steps
        send_pointer(s, x, y, button)
        time.sleep(0.03)
    time.sleep(0.1)
    send_pointer(s, x2, y2, 0)
    time.sleep(0.1)
    s.close()
    print(f"dragged {x1},{y1} -> {x2},{y2}")


def menu(waypoints, host=DEFAULT_HOST, port=DEFAULT_PORT):
    """Hold the menu (right) button through each (x, y) waypoint -- e.g. a
    menu-bar title, then a submenu item -- then release at the last one."""
    s, width, height, name = connect(host, port)
    x0, y0 = waypoints[0]
    send_pointer(s, x0, y0, 0)
    time.sleep(0.1)
    send_pointer(s, x0, y0, BUTTON_RIGHT)
    time.sleep(0.15)
    for (x, y) in waypoints[1:]:
        send_pointer(s, x, y, BUTTON_RIGHT)
        time.sleep(0.15)
    last = waypoints[-1]
    send_pointer(s, last[0], last[1], 0)
    time.sleep(0.1)
    s.close()
    print(f"menu gesture through {waypoints}")


def menu_shots(out_prefix, waypoints, host=DEFAULT_HOST, port=DEFAULT_PORT):
    """Like menu(), but grabs a screenshot at every waypoint on one held-open
    connection: out_prefix_0.ppm (button-down), _1.ppm, ..., and _final.ppm
    after release. Useful for watching whether a pulldown's contents
    render/refresh over time (there's a known display-lag artifact where a
    just-opened menu can render solid black before catching up)."""
    s, width, height, name = connect(host, port)
    x0, y0 = waypoints[0]
    send_pointer(s, x0, y0, 0)
    time.sleep(0.1)
    send_pointer(s, x0, y0, BUTTON_RIGHT)
    time.sleep(0.2)
    grab(s, width, height, f"{out_prefix}_0.ppm")
    for i, (x, y) in enumerate(waypoints[1:], start=1):
        send_pointer(s, x, y, BUTTON_RIGHT)
        time.sleep(0.2)
        grab(s, width, height, f"{out_prefix}_{i}.ppm")
    lastx, lasty = waypoints[-1]
    send_pointer(s, lastx, lasty, 0)
    time.sleep(0.2)
    grab(s, width, height, f"{out_prefix}_final.ppm")
    s.close()


XK_BackSpace = 0xFF08
XK_Tab = 0xFF09
XK_Return = 0xFF0D
XK_Escape = 0xFF1B
XK_Delete = 0xFFFF

NAMED_KEYS = {
    "return": XK_Return, "enter": XK_Return,
    "tab": XK_Tab, "backspace": XK_BackSpace,
    "escape": XK_Escape, "esc": XK_Escape,
    "delete": XK_Delete, "del": XK_Delete,
}


def type_text(text, host=DEFAULT_HOST, port=DEFAULT_PORT, delay=0.02):
    """Send each character of `text` as a KeyEvent down+up. Printable
    keysyms <= 0xFF map 1:1 to Latin-1/ASCII (see on_key/MapANSI() in
    src/amiga/rfb_server.c), so plain ASCII text needs no translation."""
    s, width, height, name = connect(host, port)
    sess_send_key = lambda keysym, down: s.sendall(struct.pack(">BBxxI", 4, 1 if down else 0, keysym))
    for ch in text:
        keysym = ord(ch)
        sess_send_key(keysym, True)
        time.sleep(delay)
        sess_send_key(keysym, False)
        time.sleep(delay)
    s.close()


def send_key_named(name, host=DEFAULT_HOST, port=DEFAULT_PORT):
    keysym = NAMED_KEYS.get(name.lower())
    if keysym is None:
        raise SystemExit(f"unknown key name: {name!r} (known: {sorted(NAMED_KEYS)})")
    s, width, height, sname = connect(host, port)
    s.sendall(struct.pack(">BBxxI", 4, 1, keysym))
    time.sleep(0.05)
    s.sendall(struct.pack(">BBxxI", 4, 0, keysym))
    time.sleep(0.05)
    s.close()


def _parse_host_port(arg):
    if ":" in arg:
        host, port = arg.split(":", 1)
        return host, int(port)
    return arg, DEFAULT_PORT


if __name__ == "__main__":
    argv = sys.argv[1:]
    if not argv:
        raise SystemExit(__doc__)
    cmd = argv[0]
    rest = argv[1:]
    if "--to" in rest:
        i = rest.index("--to")
        DEFAULT_HOST, DEFAULT_PORT = _parse_host_port(rest[i + 1])
        del rest[i:i + 2]
    button = BUTTON_LEFT
    if "--button" in rest:
        i = rest.index("--button")
        button = 1 << int(rest[i + 1])
        del rest[i:i + 2]
    double = "--double" in rest
    if double:
        rest.remove("--double")

    if cmd == "screenshot":
        out_path = rest[0]
        host, port = _parse_host_port(rest[1]) if len(rest) > 1 else (DEFAULT_HOST, DEFAULT_PORT)
        screenshot(out_path, host, port)
    elif cmd == "click":
        click(int(rest[0]), int(rest[1]), double=double, button=button, host=DEFAULT_HOST, port=DEFAULT_PORT)
    elif cmd == "move":
        move(int(rest[0]), int(rest[1]), host=DEFAULT_HOST, port=DEFAULT_PORT)
    elif cmd == "drag":
        drag(int(rest[0]), int(rest[1]), int(rest[2]), int(rest[3]), button=button, host=DEFAULT_HOST, port=DEFAULT_PORT)
    elif cmd == "menu":
        pts = [int(v) for v in rest]
        menu(list(zip(pts[0::2], pts[1::2])), host=DEFAULT_HOST, port=DEFAULT_PORT)
    elif cmd == "menu-shots":
        prefix = rest[0]
        pts = [int(v) for v in rest[1:]]
        menu_shots(prefix, list(zip(pts[0::2], pts[1::2])), host=DEFAULT_HOST, port=DEFAULT_PORT)
    elif cmd == "type":
        type_text(rest[0], host=DEFAULT_HOST, port=DEFAULT_PORT)
    elif cmd == "key":
        send_key_named(rest[0], host=DEFAULT_HOST, port=DEFAULT_PORT)
    else:
        raise SystemExit(__doc__)
