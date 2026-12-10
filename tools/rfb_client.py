#!/usr/bin/env python3
"""Minimal RFB (VNC) client: screenshots, pointer and keys, for driving a
running m68k-machine VM over QEMU's VNC server (`VNC=:1` on
scripts/run-qemu-q35.sh or the vm/run-*.sh scripts) while a person can
watch the same display in a real VNC viewer.

Provenance: copied from the project owner's BSD-2 ~/src/amirfb
(tools/rfb_client.py, 2026-12-10), where it drives amirfb's in-guest RFB
server. Changed: this header, `--to host:port` on every command, exact
reads in the handshake, and VNC Authentication (`--password`, DES). Notes
below about amirfb's server, Copperline and amiberry are its original
context; QEMU's server follows the same RFB rules.

Button bits match src/amiga/rfb_server.c's on_pointer(): bit0 (0x01) left,
bit1 (0x02) middle, bit2 (0x04) right/menu -- standard RFB PointerEvent
mask, but easy to get backwards (right is NOT bit1) since Intuition menus
need the right/menu button specifically (see `menu` below).

Usage (any command takes --to host:port; default 127.0.0.1:5901, = VNC=:1,
and --password PW; without it, $VNC_PASSWORD or the run scripts' password
file for that display is used):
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
import os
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


# VNC password: --password, else $VNC_PASSWORD, else the file the run
# scripts write for display N (port 5900+N) in their private directory, see
# vm/vnc.sh.
PASSWORD = None


def _password_for(host, port):
    """As bytes: QEMU keys on the raw bytes, whatever their encoding."""
    if PASSWORD is not None:
        return os.fsencode(PASSWORD)
    if os.environb.get(b"VNC_PASSWORD"):
        return os.environb[b"VNC_PASSWORD"]
    # The file only describes servers on this machine.
    if host not in ("127.0.0.1", "localhost", "::1", "0.0.0.0", "::") or port < 5900:
        return None
    base = os.environ.get("XDG_RUNTIME_DIR") or os.path.expanduser("~/.cache")
    path = os.path.join(base, "m68k-machine", f"vnc-{port - 5900}.pw")
    try:
        with open(path, "rb") as f:
            return f.read().rstrip(b"\n")  # vnc.sh writes none; a hand-made file may
    except OSError:
        return None


# DES, encryption only, for RFB's VNC Authentication (FIPS 46-3 tables; the
# stdlib has no DES). Bits are numbered 1..64 from the most significant.
_PC1 = (57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3,
        60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37,
        29, 21, 13, 5, 28, 20, 12, 4)
_PC2 = (14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2,
        41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32)
_SHIFTS = (1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1)
_IP = (58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
       64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
       61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7)
_FP = (40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
       37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
       34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25)
_E = (32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17,
      16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1)
_P = (16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10,
      2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25)
_S = (
    (14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8,
     4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13),
    (15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5,
     0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9),
    (10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1,
     13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12),
    (7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9,
     10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14),
    (2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6,
     4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3),
    (12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8,
     9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13),
    (4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6,
     1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12),
    (13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2,
     7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11),
)


def _permute(value, table, width):
    out = 0
    for pos in table:
        out = (out << 1) | ((value >> (width - pos)) & 1)
    return out


def des_encrypt_block(key, block):
    """One 8-byte block, ECB. Checked against FIPS test vector
    133457799BBCDFF1 / 0123456789ABCDEF -> 85E813540F0AB405."""
    k = _permute(int.from_bytes(key, "big"), _PC1, 64)
    c, d = k >> 28, k & 0xFFFFFFF
    subkeys = []
    for shift in _SHIFTS:
        c = ((c << shift) | (c >> (28 - shift))) & 0xFFFFFFF
        d = ((d << shift) | (d >> (28 - shift))) & 0xFFFFFFF
        subkeys.append(_permute((c << 28) | d, _PC2, 56))
    v = _permute(int.from_bytes(block, "big"), _IP, 64)
    left, right = v >> 32, v & 0xFFFFFFFF
    for sk in subkeys:
        x = _permute(right, _E, 32) ^ sk
        f = 0
        for i in range(8):
            six = (x >> (42 - 6 * i)) & 0x3F
            row = ((six & 0x20) >> 4) | (six & 1)
            f = (f << 4) | _S[i][row * 16 + ((six >> 1) & 0xF)]
        left, right = right, left ^ _permute(f, _P, 32)
    return _permute((right << 32) | left, _FP, 64).to_bytes(8, "big")


def vnc_auth_response(password, challenge):
    """RFB VNC Authentication: DES the 16-byte challenge with the password
    (truncated/zero-padded to 8 bytes) as key, each key byte bit-reversed."""
    pw = password[:8].ljust(8, b"\0")
    key = bytes(int(f"{b:08b}"[::-1], 2) for b in pw)
    return des_encrypt_block(key, challenge[:8]) + des_encrypt_block(key, challenge[8:16])


def _handshake(host, port):
    s = socket.create_connection((host, port), timeout=10)
    s.settimeout(10)
    recv_exact(s, 12)  # ProtocolVersion
    s.sendall(b"RFB 003.008\n")
    n = recv_exact(s, 1)[0]
    if n == 0:
        reason = recv_exact(s, struct.unpack(">I", recv_exact(s, 4))[0])
        raise RuntimeError(f"server refused: {reason.decode(errors='replace')}")
    types = recv_exact(s, n)
    password = _password_for(host, port)
    if 2 in types and password:
        s.sendall(bytes([2]))
        s.sendall(vnc_auth_response(password, recv_exact(s, 16)))
    elif 1 in types:
        s.sendall(bytes([1]))
    elif 2 in types:
        raise RuntimeError("server wants a VNC password: --password, $VNC_PASSWORD, "
                           "or the run script's password file")
    else:
        raise RuntimeError(f"no supported auth offered: {types!r}")
    result = struct.unpack(">I", recv_exact(s, 4))[0]
    if result != 0:
        raise RuntimeError("security handshake failed (wrong password?)")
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
    """host, host:port, :port, [v6] or [v6]:port."""
    if arg.startswith("["):
        host, sep, rest = arg[1:].partition("]")
        if not sep or (rest and not rest.startswith(":")):
            raise SystemExit(f"bad address: {arg}")
        return host, int(rest[1:]) if rest else DEFAULT_PORT
    if arg.count(":") == 1:
        host, port = arg.split(":")
        return host or DEFAULT_HOST, int(port)
    return arg, DEFAULT_PORT  # a bare name, IPv4 or IPv6 address


if __name__ == "__main__":
    argv = sys.argv[1:]
    if not argv:
        raise SystemExit(__doc__)
    cmd = argv[0]
    rest = argv[1:]
    if "--to" in rest:
        i = rest.index("--to")
        if i + 1 >= len(rest):
            raise SystemExit("--to needs a value")
        DEFAULT_HOST, DEFAULT_PORT = _parse_host_port(rest[i + 1])
        del rest[i:i + 2]
    if "--password" in rest:
        i = rest.index("--password")
        if i + 1 >= len(rest):
            raise SystemExit("--password needs a value")
        PASSWORD = rest[i + 1]
        del rest[i:i + 2]
    button = BUTTON_LEFT
    if "--button" in rest:
        i = rest.index("--button")
        if i + 1 >= len(rest):
            raise SystemExit("--button needs a value")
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
