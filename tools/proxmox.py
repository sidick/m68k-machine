#!/usr/bin/env python3
"""One virtual machine on a Proxmox server, for tests on a real x86-64 processor: power, settings, screen, keyboard.

  proxmox.py status | config | start | stop | reset
  proxmox.py set KEY=VALUE...       a setting of the VM, as `qm set` has it; KEY= removes it
  proxmox.py get PATH               any other GET, below /api2/json; ~ is this VM
  proxmox.py upload FILE STORAGE CONTENT [NAME]
                                    a file into a storage, as `iso` or `import`; one of the same name is replaced
  proxmox.py vnc [PORT]             its screen on 127.0.0.1:PORT (default 5999) until interrupted, for
                                    tools/rfb_client.py --to 127.0.0.1:PORT; prints the password,
                                    which is to be used soon: the server gives it a short life
  proxmox.py keys KEY...            presses keys of its PS/2 keyboard one after the other, by QEMU's names: ret, shift-c
  proxmox.py serial [SECONDS]       what its first serial port says, for so long or until interrupted

Which one, and the token to use, are in ~/.config/m68k-proxmox or the file that $M68K_PROXMOX names, which only its owner may
read. `key = value` lines:

  host = 192.0.2.1:8006
  node = pve
  vm = 100
  token = USER@REALM!NAME=SECRET
  fingerprint = AB:CD:...           SHA-256 of the server's certificate, as Proxmox shows it

The token needs rights on that VM only: VM.Audit, VM.PowerMgmt, VM.Console and VM.Config.*. Only the standard library is used.
"""
import base64
import hashlib
import json
import os
import re
import select
import socket
import ssl
import stat
import sys
import time
import urllib.parse


def settings():
    path = os.environ.get("M68K_PROXMOX") or os.path.expanduser("~/.config/m68k-proxmox")
    try:
        with open(path) as f:
            if os.fstat(f.fileno()).st_mode & (stat.S_IRWXG | stat.S_IRWXO):
                sys.exit(f"{path}: others may read it; chmod 600 it")
            lines = [line.split("=", 1) for line in f if "=" in line and not line.startswith("#")]
    except OSError as e:
        sys.exit(f"{e}; see the top of {__file__}")
    found = {key.strip(): value.strip() for key, value in lines}
    for key in ("host", "node", "vm", "token", "fingerprint"):
        if not found.get(key):
            sys.exit(f"{path}: no {key}")
    return found


class Server:
    def __init__(self):
        s = settings()
        host, _, port = s["host"].partition(":")
        self.address = (host, int(port or 8006))
        self.token = s["token"]
        self.fingerprint = s["fingerprint"].replace(":", "").lower()
        self.vm = f"/nodes/{s['node']}/qemu/{s['vm']}"

    def connect(self):
        """A TLS connection to the server that the fingerprint is of. Its certificate is its own, so no authority says so."""
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
        tls = context.wrap_socket(socket.create_connection(self.address, timeout=20))
        if hashlib.sha256(tls.getpeercert(True)).hexdigest() != self.fingerprint:
            tls.close()
            sys.exit(f"{self.address[0]}: another certificate than the one expected; nothing was sent")
        return tls

    def request(self, method, path, more="", body=""):
        """Sends it. Returns the connection, the status line and headers, and what came after them."""
        tls = self.connect()
        tls.sendall(
            (
                f"{method} /api2/json{path} HTTP/1.1\r\nHost: {self.address[0]}\r\n"
                f"Authorization: PVEAPIToken={self.token}\r\n"
                f"Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {len(body)}\r\n{more}\r\n{body}"
            ).encode()
        )
        data = b""
        while b"\r\n\r\n" not in data:
            part = tls.recv(4096)
            if not part:
                sys.exit("the server closed the connection")
            data += part
        head, rest = data.split(b"\r\n\r\n", 1)
        return tls, head.decode("latin-1"), rest

    def api(self, method, path, **values):
        tls, head, body = self.request(method, path, "Connection: close\r\n", urllib.parse.urlencode(values))
        while part := tls.recv(65536):
            body += part
        status = head.split("\r\n")[0].split(" ", 1)[1]
        if "chunked" in head.lower():
            whole, body = b"", body
            while body:
                size, body = body.split(b"\r\n", 1)
                size = int(size, 16)
                whole, body = whole + body[:size], body[size + 2 :]
            body = whole
        if not status.startswith("200"):
            sys.exit(f"{method} {path}: {status} {body.decode(errors='replace')[:500]}")
        return json.loads(body)["data"]

    def task(self, path, **values):
        """A POST that starts a task, and its end."""
        self.wait(self.api("POST", path, **values))

    def wait(self, upid):
        node = upid.split(":")[1]  # the node asked passes some on to another
        while True:
            state = self.api("GET", f"/nodes/{node}/tasks/{urllib.parse.quote(upid, safe='')}/status")
            if state["status"] == "stopped":
                how = f"{upid.split(':')[5]}: {state['exitstatus']}"
                if state["exitstatus"].startswith("WARNINGS"):
                    print(how, file=sys.stderr)
                elif state["exitstatus"] != "OK":
                    sys.exit(how)
                return
            time.sleep(0.5)

    def upload(self, path, storage, content, name):
        """Its end closes the connection, as curl's would with `Connection: close`."""
        edge = base64.b16encode(os.urandom(16)).decode()
        head = (
            f'--{edge}\r\nContent-Disposition: form-data; name="content"\r\n\r\n{content}\r\n--{edge}\r\n'
            f'Content-Disposition: form-data; name="filename"; filename="{name}"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode()
        tail = f"\r\n--{edge}--\r\n".encode()
        node = self.vm.split("/")[2]
        size = len(head) + os.path.getsize(path) + len(tail)
        tls = self.connect()
        tls.settimeout(300)
        tls.sendall(
            (
                f"POST /api2/json/nodes/{node}/storage/{storage}/upload HTTP/1.1\r\nHost: {self.address[0]}\r\n"
                f"Authorization: PVEAPIToken={self.token}\r\nConnection: close\r\n"
                f"Content-Type: multipart/form-data; boundary={edge}\r\nContent-Length: {size}\r\n\r\n"
            ).encode()
            + head
        )
        with open(path, "rb") as f:
            while part := f.read(1 << 20):
                tls.sendall(part)
        tls.sendall(tail)
        answer = b""
        while part := tls.recv(65536):
            answer += part
        head, body = answer.split(b"\r\n\r\n", 1)
        if b" 200 " not in head.split(b"\r\n")[0]:
            sys.exit(f"upload: {head.splitlines()[0].decode()} {body.decode(errors='replace')[:300]}")
        self.wait(json.loads(body[body.index(b"{") : body.rindex(b"}") + 1])["data"])

    def websocket(self, proxy):
        """The stream that `vncproxy` or `termproxy` has announced."""
        query = urllib.parse.urlencode({"port": proxy["port"], "vncticket": proxy["ticket"]})
        key = base64.b64encode(os.urandom(16)).decode()
        tls, head, rest = self.request(
            "GET",
            f"{self.vm}/vncwebsocket?{query}",
            "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n"
            f"Sec-WebSocket-Protocol: binary\r\nSec-WebSocket-Key: {key}\r\n",
        )
        if " 101 " not in head.split("\r\n")[0]:
            sys.exit(f"no websocket: {head.splitlines()[0]}")
        return Stream(tls, rest)


class Stream:
    """Bytes over a websocket. One thread does it all, as a TLS connection cannot be read and written at once."""

    def __init__(self, tls, rest):
        self.tls, self.data, self.closed = tls, rest, False

    def send(self, data, opcode=2):
        size = len(data)
        head = bytes([0x80 | opcode])
        if size < 126:
            head += bytes([0x80 | size])
        elif size < 65536:
            head += bytes([0x80 | 126]) + size.to_bytes(2, "big")
        else:
            head += bytes([0x80 | 127]) + size.to_bytes(8, "big")
        mask = os.urandom(4)
        self.tls.settimeout(30)
        self.tls.sendall(head + mask + bytes(b ^ mask[i & 3] for i, b in enumerate(data)))

    def frame(self):
        """The first whole frame there is, as its kind and bytes, or None. The start of one stays for the next time."""
        if len(self.data) < 2:
            return None
        kind, size, at = self.data[0] & 15, self.data[1] & 0x7F, 2
        if size > 125:
            at = 4 if size == 126 else 10
            if len(self.data) < at:
                return None
            size = int.from_bytes(self.data[2:at], "big")
        if len(self.data) < at + size:
            return None
        body, self.data = self.data[at : at + size], self.data[at + size :]
        return kind, body

    def receive(self):
        """What has come so far, without waiting for more. EOFError at the end."""
        if self.closed:
            raise EOFError
        self.tls.settimeout(0.05)
        try:
            part = self.tls.recv(65536)
            self.closed = not part
            self.data += part
            while self.tls.pending():
                self.data += self.tls.recv(65536)
        except TimeoutError:
            pass  # a part of a TLS record, or one that is not for us
        out = b""
        while found := self.frame():
            kind, body = found
            if kind == 8:
                self.closed = True
                break
            if kind == 9:
                self.send(body, 10)
            elif kind < 3:
                out += body
        # What came before the end goes first, and the end is told the next time.
        if self.closed and not out:
            raise EOFError
        return out


def vnc(server, port):
    listener = socket.create_server(("127.0.0.1", port))
    # The password is for each proxy, and a client reads it when it connects. So one proxy is had in advance.
    path = os.path.expanduser(f"~/.cache/m68k-proxmox-vnc-{port}")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    while True:
        proxy = server.api("POST", f"{server.vm}/vncproxy", websocket=1, **{"generate-password": 1})
        stream = server.websocket(proxy)
        with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
            f.write(proxy["password"])
        print(f"127.0.0.1:{port}, password {proxy['password']}, also in {path}", flush=True)
        client, _ = listener.accept()
        os.unlink(path)  # used, and the next client has to wait for its own
        try:
            client.sendall(stream.receive())  # it may have come with the answer
            while not stream.closed:
                ready = select.select([client, stream.tls], [], [])[0]
                if client in ready:
                    data = client.recv(65536)
                    if not data:
                        break
                    stream.send(data)
                if stream.tls in ready:
                    client.sendall(stream.receive())
        except (EOFError, OSError):
            pass
        client.close()
        stream.tls.close()


def serial(server, seconds):
    proxy = server.api("POST", f"{server.vm}/termproxy", serial="serial0")
    stream = server.websocket(proxy)
    stream.send(f"{proxy['user']}:{proxy['ticket']}\n".encode())
    end = time.monotonic() + seconds if seconds else None
    beat = 0
    # Proxmox speaks first on the same stream: a greeting, or why there is no connection. That is not the VM, and goes to
    # stderr. Without a greeting that we know, all goes on as it comes after 10 seconds.
    held = b""
    greeted = False
    patience = time.monotonic() + 10
    try:
        while end is None or time.monotonic() < end:
            if time.monotonic() > beat:
                stream.send(b"2")  # it hangs up on who says nothing
                beat = time.monotonic() + 20
            if select.select([stream.tls], [], [], 1)[0]:
                said = stream.receive()
                if not greeted:
                    held += said
                    said = b""
                    if greeting := re.search(rb"starting serial terminal on interface [^\n]*\n", held):
                        print(held[:greeting.end()].decode("utf-8", "replace").strip(), file=sys.stderr, flush=True)
                        said, held, greeted = held[greeting.end():], b"", True
                sys.stdout.buffer.write(said)
                sys.stdout.buffer.flush()
                if stream.closed:
                    raise EOFError
            if held and time.monotonic() > patience:
                print("[no greeting that we know from Proxmox]", file=sys.stderr, flush=True)
                sys.stdout.buffer.write(held)
                sys.stdout.buffer.flush()
                held, greeted = b"", True
    except EOFError:
        print("\n[the connection ended]", file=sys.stderr)
    finally:
        if held:
            print(held.decode("utf-8", "replace").strip(), file=sys.stderr)


def main(arguments):
    if not arguments or arguments[0] in ("-h", "--help"):
        return print(__doc__)
    server = Server()
    command, rest = arguments[0], arguments[1:]
    if command == "status":
        print(server.api("GET", f"{server.vm}/status/current")["status"])
    elif command == "config":
        for key, value in sorted(server.api("GET", f"{server.vm}/config").items()):
            print(f"{key} = {value}")
    elif command in ("start", "stop", "reset"):
        server.task(f"{server.vm}/status/{command}")
    elif command == "set" and rest and all("=" in item for item in rest):
        values = dict(item.split("=", 1) for item in rest)
        gone = [key for key, value in values.items() if not value]
        values = {key: value for key, value in values.items() if value}
        if gone:
            values["delete"] = ",".join(gone)
        server.task(f"{server.vm}/config", **values)
    elif command == "get" and len(rest) == 1:
        print(json.dumps(server.api("GET", rest[0].replace("~", server.vm)), indent=1))
    elif command == "upload" and len(rest) in (3, 4):
        server.upload(*rest[:3], rest[3] if rest[3:] else os.path.basename(rest[0]))
    elif command == "keys" and rest:
        for key in rest:
            server.api("PUT", f"{server.vm}/sendkey", key=key)
            time.sleep(0.1)
    elif command == "vnc":
        vnc(server, int(rest[0]) if rest else 5999)
    elif command == "serial":
        serial(server, float(rest[0]) if rest else 0)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except KeyboardInterrupt:
        pass
