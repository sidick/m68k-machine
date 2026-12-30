#!/usr/bin/env python3
"""USB devices for the VM of tools/proxmox.py, that this program is: a stick, a keyboard and a mouse.

  proxmox_usb.py DEVICE...          plugs in, in the order of the VM's ports usb0, usb1, ...:
      stick=FILE                    a USB 2.0 stick with that image, which is written to
      keyboard, mouse               with the boot protocol, as in every PC

The VM needs `vga=qxl` and a port `usbN=spice,usb3=1` for each. A real stick would have to be put into the server, and an emulated
one is only for its root. This is the way Proxmox has for devices of the person at the screen: SPICE's USB redirection, for which the token needs
VM.Console. The guest sees them on an xHCI controller.

Commands, a line each, from standard input, until its end or `quit`:

  key NAME...        all down, then all up      down NAME... / up NAME...
  move DX DY         wheel N (up is positive)    press BUTTON / release BUTTON   (left, right, middle)
  sleep SECONDS      unplug DEVICE (stick, keyboard, mouse)

Names of keys are those of KEYS below. Only the standard library is used. SPICE and usbredir are written from what their documents say.
"""

import hashlib
import os
import queue
import re
import select
import socket
import ssl
import struct
import sys
import threading
import time

import proxmox

KEYS = {c: 4 + i for i, c in enumerate("abcdefghijklmnopqrstuvwxyz1234567890")}
KEYS |= {n: 40 + i for i, n in enumerate("return esc backspace tab space minus equal".split())}
KEYS |= {f"f{i}": 57 + i for i in range(1, 13)} | {"period": 55, "slash": 56, "semicolon": 51}
KEYS |= {"right": 79, "left": 80, "down": 81, "up": 82}
MODIFIERS = {n: 1 << i for i, n in enumerate("ctrl shift alt meta rctrl rshift ralt rmeta".split())}
BUTTONS = {"left": 1, "right": 2, "middle": 4}

MAIN, USBREDIR = 1, 9  # channels of SPICE


def say(text):
    print(text, flush=True)


def oaep(message, size):
    """RSA's padding, with SHA-1, as SPICE has it for the password."""

    def mask(seed, length):
        out = b"".join(hashlib.sha1(seed + struct.pack(">I", i)).digest() for i in range(length // 20 + 1))
        return out[:length]

    def xor(a, b):
        return bytes(x ^ y for x, y in zip(a, b))

    block = hashlib.sha1(b"").digest() + bytes(size - len(message) - 42) + b"\x01" + message
    seed = os.urandom(20)
    block = xor(block, mask(seed, len(block)))
    return b"\0" + xor(seed, mask(block, 20)) + block


def rsa_key(der):
    """The two numbers of a SubjectPublicKeyInfo."""

    def item(data):
        size, at = data[1], 2
        if size & 0x80:
            at += size & 0x7F
            size = int.from_bytes(data[2:at], "big")
        return data[at : at + size], data[at + size :]

    _, bits = item(item(der)[0])
    n, rest = item(item(item(bits)[0][1:])[0])
    return int.from_bytes(n, "big"), int.from_bytes(item(rest)[0], "big")


class Spice:
    """One channel. Each is a connection of its own, through the server's proxy."""

    def __init__(self, access, kind, number, session):
        address = re.fullmatch(r"https?://\[?(.+?)\]?:(\d+)", access["proxy"])
        raw = socket.create_connection((address[1], int(address[2])), timeout=20)
        # The "host" is a ticket for the proxy. It refuses HTTP/1.0.
        there = f"{access['host']}:{access['tls-port']}"
        raw.sendall(f"CONNECT {there} HTTP/1.1\r\nHost: {there}\r\n\r\n".encode())
        answer = b""
        while b"\r\n\r\n" not in answer:
            part = raw.recv(1)
            if not part:
                break
            answer += part
        if b" 200 " not in answer.split(b"\r\n")[0]:
            sys.exit(f"SPICE proxy: {answer.split(chr(10).encode())[0].decode(errors='replace')}")
        # The authority comes from the API, whose certificate is pinned. Its names are not hosts' names.
        context = ssl.create_default_context(cadata=access["ca"].replace("\\n", "\n"))
        context.check_hostname = False
        context.verify_flags &= ~getattr(ssl, "VERIFY_X509_STRICT", 0)
        self.tls = context.wrap_socket(raw)
        names = {k: v for part in self.tls.getpeercert()["subject"] for k, v in part}
        if names["commonName"] != access["host-subject"].rsplit("CN=", 1)[1]:
            sys.exit("SPICE: the certificate is another computer's")
        # A TLS connection is not for two threads at once. So one does it all, and others leave their data in `out`.
        self.out, self.data = queue.SimpleQueue(), b""
        self.wake, self.woken = socket.socketpair()
        caps = 0b1011  # the way to log in is chosen, it is SPICE's own, and headers are short
        link = struct.pack("<IBBIII", session, kind, number, 1, 0, 18) + struct.pack("<I", caps)
        self.tls.sendall(b"REDQ" + struct.pack("<III", 2, 2, len(link)) + link)
        magic, _, _, size = struct.unpack("<4sIII", self.exactly(16))
        if magic != b"REDQ":
            sys.exit("SPICE: this is something else")
        reply = self.exactly(size)
        self.check(reply[:4])
        n, e = rsa_key(reply[4:166])
        secret = oaep(access["password"].encode() + b"\0", 128)
        self.tls.sendall(struct.pack("<I", 1) + pow(int.from_bytes(secret, "big"), e, n).to_bytes(128, "big"))
        self.check(self.exactly(4))
        self.window = self.seen = 0

    @staticmethod
    def check(error):
        if any(error):
            sys.exit(f"SPICE: error {int.from_bytes(error, 'little')}")

    def exactly(self, size):
        while len(self.data) < size:
            part = self.tls.recv(65536)
            if not part:
                raise EOFError
            self.data += part
        got, self.data = self.data[:size], self.data[size:]
        return got

    def send(self, kind, body):
        self.out.put(struct.pack("<HI", kind, len(body)) + body)
        self.wake.send(b"x")

    def flush(self):
        while not self.out.empty():
            self.tls.settimeout(30)
            self.tls.sendall(self.out.get())

    def messages(self):
        """What comes, but for what every channel has to answer."""
        while True:
            self.flush()
            while len(self.data) >= 6 and len(self.data) >= 6 + struct.unpack_from("<I", self.data, 2)[0]:
                kind, size = struct.unpack("<HI", self.exactly(6))
                body = self.exactly(size)
                if kind == 3:  # how often it wants to hear that messages have come
                    generation, self.window = struct.unpack("<II", body[:8])
                    self.seen = 0
                    self.send(1, struct.pack("<I", generation))
                    continue
                self.seen += 1
                if self.window and self.seen == self.window:
                    self.seen = 0
                    self.send(2, b"")
                if kind == 4:
                    self.send(3, body[:12])
                else:
                    yield kind, body
            self.flush()
            if not self.tls.pending():
                ready = select.select([self.tls, self.woken], [], [])[0]
                if self.woken in ready:
                    self.woken.recv(4096)
                if self.tls not in ready:
                    continue
            self.tls.settimeout(0.05)
            try:
                part = self.tls.recv(65536)
            except TimeoutError:
                continue  # a part of a TLS record, or one that is not for us
            if not part:
                return
            self.data += part


OK, CANCELLED, INVALID, STALL = 0, 1, 2, 4


class Device:
    """The usbredir protocol, and what every USB device answers. The others say what they are and take the data."""

    speed, vendor, product, version, name = 1, 0x1209, 0, 0x100, ""  # 0x1209 is for free projects
    packet0 = 64
    header = struct.Struct("<III")  # until both have said what they can do

    def __init__(self, channel):
        self.channel, self.lock = channel, threading.RLock()
        self.peer, self.receiving, self.there = None, set(), True
        self.data, self.next, self.active = b"", 0, 0

    def run(self):
        for kind, body in self.channel.messages():
            if kind != 101:
                continue
            self.data += body
            while len(self.data) >= self.header.size:
                kind, size, number = self.header.unpack_from(self.data)
                end = self.header.size + size
                if len(self.data) < end:
                    break
                body, self.data = self.data[self.header.size : end], self.data[end:]
                with self.lock:
                    if self.there:
                        self.take(kind, number, body)

    def packet(self, kind, number, body):
        self.channel.send(101, self.header.pack(kind, len(body), number) + body)

    def plug_in(self):
        interface, *ends = self.interface
        arrays = [[number] + [0] * 31 for number in (0, *interface)]
        self.packet(4, 0, struct.pack("<I", 1) + b"".join(map(bytes, arrays)))
        types, every, size = [255] * 32, [0] * 32, [0] * 32
        types[0] = types[16] = 0
        size[0] = size[16] = self.packet0
        for end, kind, most, interval in ends:
            at = (end & 0x80) >> 3 | end & 15
            types[at], every[at], size[at] = kind, interval, most
        self.packet(5, 0, bytes(types + every + [0] * 32) + struct.pack("<32H", *size))
        self.packet(1, 0, struct.pack("<BBBBHHH", self.speed, 0, 0, 0, self.vendor, self.product, self.version))
        say(f"usb: {self.name} plugged in")

    def unplug(self):
        with self.lock:
            self.there = False
            self.receiving.clear()
            self.packet(2, 0, b"")
        say(f"usb: {self.name} unplugged")

    def take(self, kind, number, body):
        if kind == 0:
            self.peer = int.from_bytes(body[64:68], "little")
            # The version, sizes of packets, numbers of 64 bits, lengths of 32: QEMU wants the last three on xHCI.
            caps = (1 << 1) | (1 << 4) | (1 << 5) | (1 << 6)
            if self.peer & caps != caps:
                raise ConnectionError("the other side is too old")
            self.packet(0, 0, b"m68k-machine".ljust(64, b"\0") + struct.pack("<I", caps))
            self.header = struct.Struct("<IIQ")
            self.plug_in()
        elif kind == 3:
            self.receiving.clear()
            self.active = 0
            self.reset()
        elif kind == 6:
            self.active = body[0]
            self.reset()
            self.packet(8, number, bytes([OK, self.active]))
            say(f"usb: {self.name} configured")
        elif kind == 7:
            self.packet(8, number, bytes([OK, self.active]))
        elif kind in (9, 10):
            self.packet(11, number, bytes([OK, body[0], 0]))
        elif kind == 15:
            self.receiving.add(body[0])
            self.packet(17, number, bytes([OK, body[0]]))
            self.ready()
        elif kind == 16:
            self.receiving.discard(body[0])
            self.packet(17, number, bytes([OK, body[0]]))
        elif kind == 21:
            self.cancel(number)
        elif kind == 100:
            self.control(number, body)
        elif kind == 101:
            end, _, low, _, high = struct.unpack_from("<BBHIH", body)
            self.bulk(number, end, low | high << 16, body[10:])

    def bulk_done(self, number, end, status, size, data=b""):
        head = struct.pack("<BBHIH", end, status, size & 0xFFFF, 0, size >> 16)
        self.packet(101, number, head + data)

    def control(self, number, body):
        end, request, kind, _, value, index, length = struct.unpack_from("<BBBBHHH", body)
        answer = self.asked(kind, request, value, index, body[10:])
        status = OK
        if answer is None:
            status, answer = STALL, b""
        answer = answer[:length]
        size = len(answer) if kind & 0x80 else length if status == OK else 0
        self.packet(100, number, struct.pack("<BBBBHHH", end, request, kind, status, value, index, size) + answer)

    def asked(self, kind, request, value, index, data):
        """The answer, or None for what it does not know."""
        if (kind, request) == (0x80, 6):
            return self.descriptor(value >> 8, value & 0xFF)
        if kind & 0x7F < 3 and request == 0:
            return b"\0\0"
        if (kind, request, value) == (2, 1, 0):
            self.cleared(index)
            return b""
        if kind in (0, 1, 2) and request in (1, 3):
            return b""
        return None

    def descriptor(self, kind, number):
        if kind == 1:
            usb = 0x200
            return struct.pack(
                "<BBHBBBBHHHBBBB", 18, 1, usb, 0, 0, 0, self.packet0, self.vendor, self.product, self.version, 1, 2, 3, 1
            )
        if kind == 2:
            (cls, sub, protocol), *ends = self.interface
            body = bytes([9, 4, 0, 0, len(ends), cls, sub, protocol, 0]) + self.between
            for end, how, most, interval in ends:
                body += struct.pack("<BBBBHB", 7, 5, end, how, most, interval)
            return struct.pack("<BBHBBBBB", 9, 2, 9 + len(body), 1, 1, 0, 0x80, 50) + body
        if kind == 3 and number < 4:
            text = ["\u0409", "m68k-machine", self.name, "0123456789ABCDEF"][number].encode("utf-16-le")
            return bytes([len(text) + 2, 3]) + text
        if kind == 6 and self.speed == 2:
            return struct.pack("<BBHBBBBBB", 10, 6, 0x200, 0, 0, 0, 64, 1, 0)
        return None

    between = b""

    def reset(self):
        pass

    def ready(self):
        pass

    def cleared(self, end):
        pass

    def cancel(self, number):
        pass

    def bulk(self, number, end, size, data):
        self.bulk_done(number, end, STALL, 0)


class Stick(Device):
    """USB mass storage, bulk only, with SCSI's commands."""

    speed, product, name, packet0 = 2, 1, "stick", 64
    IN, OUT = 0x81, 0x02
    interface = ((8, 6, 0x50), (IN, 2, 512, 0), (OUT, 2, 512, 0))

    def __init__(self, channel, path):
        super().__init__(channel)
        self.file = open(path, "r+b", buffering=0)
        self.blocks = os.path.getsize(path) // 512
        self.sense = (0, 0)
        self.read = self.written = 0
        self.reset()

    def reset(self):
        self.command = None  # the data still to come from the computer, and what is then done with it
        self.answer, self.status, self.halted, self.waiting = None, None, False, []

    def cancel(self, number):
        """The computer no longer waits for this one, so the next answer is not for it."""
        if number in [n for n, _ in self.waiting]:
            self.waiting = [(n, size) for n, size in self.waiting if n != number]
            self.bulk_done(number, self.IN, CANCELLED, 0)

    def cleared(self, end):
        if end == self.IN:
            self.halted = False
            self.serve()

    def asked(self, kind, request, value, index, data):
        if (kind, request) == (0xA1, 0xFE):
            return b"\0"
        if (kind, request) == (0x21, 0xFF):
            self.reset()
            return b""
        return super().asked(kind, request, value, index, data)

    def bulk(self, number, end, size, data):
        if end == self.IN:
            self.waiting.append((number, size))
            self.serve()
            return
        if self.command:
            self.command[0] += data
        elif len(data) == 31 and data[:4] == b"USBC":
            self.begin(data)
        else:
            self.bulk_done(number, end, STALL, 0)
            return
        self.bulk_done(number, end, OK, len(data))
        if self.command and len(self.command[0]) >= self.command[1]:
            got, _, block, tag = self.command
            self.command = None
            if block is None:
                self.finish(tag, 1, len(got))
            else:
                self.file.seek(block * 512)
                self.file.write(got)
                self.written += len(got)
                self.finish(tag, 0, 0)
        self.serve()

    def finish(self, tag, failed, left):
        self.status = struct.pack("<4sIIB", b"USBS", tag, left, failed)

    def begin(self, cbw):
        tag, length = struct.unpack_from("<II", cbw, 4)
        to_host, scsi = cbw[12] & 0x80, cbw[15:31]
        self.answer = self.status = None
        if scsi[0] in (0x2A, 0xAA) and not to_host:
            block, blocks = self.extent(scsi)
            fits = block + blocks <= self.blocks and blocks * 512 == length
            self.sense = (0, 0) if fits else (5, 0x21)
            self.command = [b"", length, block if fits else None, tag]
            return
        answer = self.scsi(scsi)
        if answer is not None:
            self.sense = self.sense if scsi[0] == 3 else (0, 0)
        if length and not to_host:  # data that nothing is done with
            self.command = [b"", length, None, tag]
            return
        answer, failed = (b"", 1) if answer is None else (answer[:length], 0)
        if length:
            self.answer = answer, length
        self.finish(tag, failed, length - len(answer))

    def serve(self):
        while self.waiting and not self.halted and (self.answer or self.status):
            number, size = self.waiting.pop(0)
            if self.answer:
                data, length = self.answer
                if not data:  # less than was asked for
                    self.answer, self.halted = None, True
                    self.bulk_done(number, self.IN, STALL, 0)
                    return
                part, data = data[:size], data[size:]
                length -= len(part)
                # One that is not full ends the data by itself.
                self.answer = (data, length) if data or (length and len(part) % 512 == 0) else None
            else:
                part, self.status = self.status, None
            self.bulk_done(number, self.IN, OK, len(part), part)

    @staticmethod
    def extent(scsi):
        if scsi[0] & 0xE0 == 0xA0:
            return struct.unpack_from(">II", scsi, 2)
        block, _, blocks = struct.unpack_from(">IBH", scsi, 2)
        return block, blocks

    def scsi(self, scsi):
        """The data, or None with the reason in `sense`."""
        what = scsi[0]
        if what in (0x00, 0x1B, 0x1E, 0x2F, 0x35):  # ready? start, lock, verify, write what is kept back
            return b""
        if what == 0x03:
            key, code = self.sense
            self.sense = (0, 0)
            return bytes([0x70, 0, key, 0, 0, 0, 0, 10, 0, 0, 0, 0, code, 0, 0, 0, 0, 0])
        if what == 0x12 and not scsi[1] & 1:
            return bytes([0, 0x80, 4, 2, 31, 0, 0, 0]) + b"m68k    " + b"Stick           " + b"1.00"
        if what == 0x1A:
            return bytes([3, 0, 0, 0])
        if what == 0x5A:
            return bytes([0, 6, 0, 0, 0, 0, 0, 0])
        if what == 0x25:
            return struct.pack(">II", self.blocks - 1, 512)
        if what == 0x23:
            return struct.pack(">IIBBH", 8, self.blocks, 2, 0, 512)
        if what == 0xA0:
            return struct.pack(">IIQ", 8, 0, 0)
        if what in (0x28, 0xA8):
            block, blocks = self.extent(scsi)
            if block + blocks <= self.blocks:
                self.file.seek(block * 512)
                self.read += blocks * 512
                return self.file.read(blocks * 512)
            self.sense = (5, 0x21)
            return None
        self.sense = (5, 0x20)
        return None


class Hid(Device):
    """A keyboard or mouse: reports on an interrupt endpoint."""

    def __init__(self, channel):
        super().__init__(channel)
        self.reports, self.boot = [], False

    @property
    def between(self):
        return struct.pack("<BBHBBBH", 9, 0x21, 0x111, 0, 1, 0x22, len(self.layout))

    def reset(self):
        self.boot = False
        self.reports.clear()  # what nobody asked for is not for the next driver

    def asked(self, kind, request, value, index, data):
        if (kind, request, value) == (0x81, 6, 0x2200):
            return self.layout
        if (kind, request, value) == (0x81, 6, 0x2100):
            return self.between
        if kind == 0xA1:
            return {1: self.now(), 2: b"\0", 3: bytes([not self.boot])}.get(request)
        if kind == 0x21 and request in (9, 10, 11):
            if request == 11:
                self.boot = value == 0
            return b""
        return super().asked(kind, request, value, index, data)

    def report(self):
        with self.lock:
            self.reports.append(self.now())
            self.ready()

    def ready(self):
        while self.reports and 0x81 in self.receiving:
            report = self.reports.pop(0)
            self.packet(103, self.next, struct.pack("<BBH", 0x81, OK, len(report)) + report)
            self.next += 1


class Keyboard(Hid):
    product, name = 2, "keyboard"
    interface = ((3, 1, 1), (0x81, 3, 8, 10))
    # Eight modifiers, a byte of nothing, five lamps, six keys: what the HID document has for the boot protocol.
    layout = bytes.fromhex(
        "05010906a101050719e029e71500250175019508810295017508810195057501050819012905910295017503910195067508150025650507190029658100c0"
    )

    def __init__(self, channel):
        super().__init__(channel)
        self.modifiers, self.keys = 0, []

    def now(self):
        return bytes([self.modifiers, 0, *self.keys[:6]]).ljust(8, b"\0")

    def change(self, down, names):
        for name in names:
            if name in MODIFIERS:
                self.modifiers = self.modifiers & ~MODIFIERS[name] | (MODIFIERS[name] if down else 0)
            elif down and KEYS[name] not in self.keys:
                self.keys.append(KEYS[name])
            elif not down and KEYS[name] in self.keys:
                self.keys.remove(KEYS[name])
            self.report()
            time.sleep(0.03)


class Mouse(Hid):
    product, name = 3, "mouse"
    interface = ((3, 1, 2), (0x81, 3, 4, 10))
    # Three buttons, two axes and a wheel.
    layout = bytes.fromhex(
        "05010902a1010901a1000509190129031500250195037501810295017505810105010930093109381581257f750895038106c0c0"
    )

    def __init__(self, channel):
        super().__init__(channel)
        self.buttons, self.moved = 0, (0, 0, 0)

    def now(self):
        return struct.pack("<Bbbb", self.buttons, *self.moved)[: 3 if self.boot else 4]

    def move(self, *moved):
        while any(moved):
            step = [max(-100, min(100, n)) for n in moved]
            self.moved, moved = step, [n - s for n, s in zip(moved, step)]
            self.report()
            self.moved = (0, 0, 0)
            time.sleep(0.02)


def obey(devices, line):
    """One command."""
    word, *rest = line.split()
    if word == "sleep":
        time.sleep(float(rest[0]))
    elif word == "unplug":
        devices[rest[0]].unplug()
    elif word in ("key", "down", "up"):
        keyboard = devices["keyboard"]
        if word != "up":
            keyboard.change(True, rest)
        if word != "down":
            keyboard.change(False, rest[::-1])
    elif word == "move":
        devices["mouse"].move(int(rest[0]), int(rest[1]), 0)
    elif word == "wheel":
        for _ in range(abs(int(rest[0]))):
            devices["mouse"].move(0, 0, 1 if int(rest[0]) > 0 else -1)
    elif word in ("press", "release"):
        mouse, button = devices["mouse"], BUTTONS[rest[0]]
        mouse.buttons = mouse.buttons & ~button | (button if word == "press" else 0)
        mouse.report()
        time.sleep(0.03)
    else:
        raise KeyError(word)


def main():
    kinds = {"stick": Stick, "keyboard": Keyboard, "mouse": Mouse}
    wanted = [word.partition("=")[::2] for word in sys.argv[1:]]
    names = [name for name, _ in wanted]
    if not wanted or set(names) - set(kinds) or len(set(names)) < len(names):
        sys.exit(__doc__)
    server = proxmox.Server()
    access = server.api("POST", f"{server.vm}/spiceproxy", proxy=server.address[0])
    channel = Spice(access, MAIN, 0, 0)
    first = channel.messages()
    kind, body = next(first)
    if kind != 103:
        sys.exit(f"SPICE: message {kind} at the start")
    session = struct.unpack_from("<I", body)[0]
    ended = queue.Queue()  # why, or None if it was asked to

    def run(work, name):
        def whole():
            try:
                work()
                ended.put(f"{name}: the connection ended")
            except Exception as why:
                ended.put(f"{name}: {why!r}")

        threading.Thread(target=whole, daemon=True).start()

    run(lambda: [None for _ in first], "main")
    devices = {}
    for number, (name, path) in enumerate(wanted):
        redirection = Spice(access, USBREDIR, number, session)
        devices[name] = kinds[name](redirection, *([path] if name == "stick" else []))
        run(devices[name].run, name)

    def commands():
        for line in sys.stdin:
            if line.strip() == "quit":
                break
            if line.strip():
                try:
                    obey(devices, line)
                except (KeyError, ValueError, IndexError) as why:
                    say(f"usb: not understood: {line.strip()} ({why!r})")
        ended.put(None)
        threading.Event().wait()

    run(commands, "commands")
    why = ended.get()
    if "stick" in devices:
        say(f"usb: stick: {devices['stick'].read} bytes read, {devices['stick'].written} written")
    if why:
        sys.exit(f"usb: {why}")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
