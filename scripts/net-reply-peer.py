#!/usr/bin/env python3
"""The other end of a QEMU `-netdev dgram`, for C:VNetTest: each UDP datagram is
an Ethernet frame. Answers VNetTest's frame with the reply it waits for, the one
`machine-hosted` sends (crates/machine-hosted/src/netharness.rs).

Usage: net-reply-peer.py <listen port> <QEMU's port> <log>
"""

import socket
import sys
import time

ETHERTYPE = bytes.fromhex("88b5")
SOURCE = bytes.fromhex("026d364b00fe")
REPLY = b"M68KVNET-RX-REPLY-0001"


def main():
    listen, qemu = int(sys.argv[1]), ("127.0.0.1", int(sys.argv[2]))
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", listen))
    with open(sys.argv[3], "w", buffering=1) as log:
        while True:
            frame = sock.recv(65536)
            if frame[12:14] != ETHERTYPE:
                continue
            log.write(f"frame {frame.hex()}\n")
            # The guest may not be listening yet, and drops what it does not wait for: say it
            # for a while. Often, as VNetTest listens for a number of turns and not for a
            # time, and on a fast host those are over in less than 0.25 s.
            for _ in range(500):
                time.sleep(0.01)
                answer = frame[6:12] + SOURCE + ETHERTYPE + REPLY
                sock.sendto(answer.ljust(60, b"\0"), qemu)


main()
