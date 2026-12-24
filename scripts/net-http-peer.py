#!/usr/bin/env python3
"""The far end for scripts/test-q35-prismnet.sh: an HTTP server and a TCP sink.

usage: net-http-peer.py HTTP_PORT SINK_PORT DATA_FILE LOG

GET /data.bin gives DATA_FILE, GET /done and the like an empty answer; the sink
reads until the other side closes. LOG gets "ready" once both listen, and then one line for each. Both listen on
127.0.0.1 only, which QEMU's user network shows the guest as 10.0.2.2.
"""
import http.server
import socketserver
import sys
import threading

http_port, sink_port, data_file, log_file = sys.argv[1:]
data = open(data_file, "rb").read()
log = open(log_file, "a", buffering=1)


class Http(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = data if self.path == "/data.bin" else b"ok\n"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        log.write(f"get {self.path} {len(body)}\n")

    def log_message(self, *args):
        pass


class Sink(socketserver.BaseRequestHandler):
    def handle(self):
        total = 0
        while got := self.request.recv(65536):
            total += len(got)
        log.write(f"sink {total}\n")


socketserver.ThreadingTCPServer.allow_reuse_address = True
sink = socketserver.ThreadingTCPServer(("127.0.0.1", int(sink_port)), Sink)
threading.Thread(target=sink.serve_forever, daemon=True).start()
web = http.server.ThreadingHTTPServer(("127.0.0.1", int(http_port)), Http)
log.write("ready\n")
web.serve_forever()
