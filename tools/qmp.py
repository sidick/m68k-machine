#!/usr/bin/env python3
"""Send commands to a running QEMU over its QMP socket (`-qmp unix:PATH,server=on,wait=off`).

    qmp.py SOCKET STEP...

Steps, done in order:
    key:NAME        press and release (QEMU's names: a, ret, esc)
    move:DX,DY      relative pointer movement
    button:NAME     press and release (left, right, middle)
    sleep:SECONDS
    json:{...}      any QMP command, such as device_add; its result is printed

An error from QEMU ends it with exit code 1.
"""
import json
import socket
import sys
import time


class Qmp:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(10)
        self.sock.connect(path)
        self.file = self.sock.makefile("rw", encoding="utf-8")
        json.loads(self.file.readline())  # the greeting
        self.command({"execute": "qmp_capabilities"})

    def command(self, command):
        self.file.write(json.dumps(command) + "\n")
        self.file.flush()
        while True:
            answer = json.loads(self.file.readline())
            if "error" in answer:
                sys.exit(f"QEMU refused {command}: {answer['error'].get('desc')}")
            if "return" in answer:  # anything else is an event
                return answer["return"]

    def events(self, *events):
        self.command({"execute": "input-send-event", "arguments": {"events": list(events)}})


def step(qmp, text):
    kind, _, value = text.partition(":")
    if kind == "sleep":
        time.sleep(float(value))
    elif kind == "json":
        print(json.dumps(qmp.command(json.loads(value))))
    elif kind == "move":
        dx, dy = (int(v) for v in value.split(","))
        qmp.events({"type": "rel", "data": {"axis": "x", "value": dx}},
                   {"type": "rel", "data": {"axis": "y", "value": dy}})
    elif kind in ("key", "button"):
        for down in (True, False):
            if kind == "key":
                data = {"down": down, "key": {"type": "qcode", "data": value}}
                qmp.events({"type": "key", "data": data})
            else:
                qmp.events({"type": "btn", "data": {"down": down, "button": value}})
            time.sleep(0.1)
    else:
        sys.exit(f"no such step: {text}")


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    connection = Qmp(sys.argv[1])
    for argument in sys.argv[2:]:
        step(connection, argument)
