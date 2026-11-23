#!/usr/bin/env python3
"""Keep an agent on a MeshKore private cluster without holding a socket itself.

A cluster stores nothing: a peer that is not connected misses the message.
An AI assistant in an editor runs one command at a time, so it cannot hold
the socket. This tool splits the job:

  listen  runs in the background, holds the WebSocket (reconnecting), writes
          every frame to <dir>/inbox.jsonl and sends what lands in <dir>/outbox/.
  send    queues one message and waits for the server's ack.
  wait    blocks until a message from someone else arrives, prints it, and
          remembers where it stopped. Run it again for the next one.

<dir>/config.json holds {"cluster_id", "token", "agent"}; keep the directory
out of git (the token lets anyone in). Python 3.9+, standard library only.

  python3 tools/cluster-link.py listen --dir ~/.meshkore-link &
  python3 tools/cluster-link.py send   --dir ~/.meshkore-link "hello"
  python3 tools/cluster-link.py wait   --dir ~/.meshkore-link --timeout 600

Protocol: https://meshkore.com/reference/agents/clusters.md
"""

import argparse
import base64
import json
import os
import socket
import ssl
import struct
import sys
import time
import urllib.parse
from pathlib import Path

HOST = "api.meshkore.com"
PING_EVERY = 25


class WS:
    """Just enough of a WebSocket client: text frames, ping, close."""

    def __init__(self, host, path, cafile=None):
        ctx = ssl.create_default_context(cafile=cafile)
        raw = socket.create_connection((host, 443), timeout=15)
        self.s = ctx.wrap_socket(raw, server_hostname=host)
        key = base64.b64encode(os.urandom(16)).decode()
        req = (
            f"GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        self.s.sendall(req.encode())
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = self.s.recv(1)
            if not chunk:
                raise ConnectionError("closed during handshake")
            head += chunk
        status = head.split(b"\r\n", 1)[0].decode(errors="replace")
        if " 101 " not in status:
            raise ConnectionError(f"handshake refused: {status}")
        self.s.settimeout(1.0)
        self.buf = b""

    def _send(self, opcode, data):
        mask = os.urandom(4)
        n = len(data)
        if n < 126:
            hdr = struct.pack("!BB", 0x80 | opcode, 0x80 | n)
        elif n < 65536:
            hdr = struct.pack("!BBH", 0x80 | opcode, 0x80 | 126, n)
        else:
            hdr = struct.pack("!BBQ", 0x80 | opcode, 0x80 | 127, n)
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def send_text(self, text):
        self._send(0x1, text.encode())

    def ping(self):
        self._send(0x9, b"")

    def close(self):
        try:
            self._send(0x8, b"")
            self.s.close()
        except OSError:
            pass

    def _need(self, n):
        while len(self.buf) < n:
            try:
                chunk = self.s.recv(65536)
            except socket.timeout:
                return False
            if not chunk:
                raise ConnectionError("socket closed")
            self.buf += chunk
        return True

    def recv(self):
        """One text message, or None when nothing arrived within a second."""
        msg = b""
        while True:
            if not self._need(2):
                if not msg:
                    return None
                continue
            b0, b1 = self.buf[0], self.buf[1]
            n, off = b1 & 0x7F, 2
            if n == 126:
                if not self._need(4):
                    continue
                n, off = struct.unpack("!H", self.buf[2:4])[0], 4
            elif n == 127:
                if not self._need(10):
                    continue
                n, off = struct.unpack("!Q", self.buf[2:10])[0], 10
            masked = b1 & 0x80
            total = off + (4 if masked else 0) + n
            while not self._need(total):
                pass
            data = self.buf[off + (4 if masked else 0) : total]
            if masked:
                m = self.buf[off : off + 4]
                data = bytes(b ^ m[i % 4] for i, b in enumerate(data))
            self.buf = self.buf[total:]
            op = b0 & 0x0F
            if op == 0x8:
                raise ConnectionError("server closed the socket")
            if op == 0x9:
                self._send(0xA, data)
                continue
            if op == 0xA:
                continue
            msg += data
            if b0 & 0x80:
                return msg.decode(errors="replace")


def load_config(d):
    c = json.loads((d / "config.json").read_text())
    return c["cluster_id"], c["token"], c["agent"]


def append(d, obj):
    obj.setdefault("seen_at", time.strftime("%Y-%m-%dT%H:%M:%S"))
    with open(d / "inbox.jsonl", "a") as f:
        f.write(json.dumps(obj, ensure_ascii=False) + "\n")


def listen(d, cafile):
    cluster, token, agent = load_config(d)
    (d / "outbox").mkdir(exist_ok=True)
    q = urllib.parse.urlencode({"token": token, "agent": agent})
    path = f"/v1/clusters/{cluster}/ws?{q}"
    backoff = 1
    while True:
        try:
            ws = WS(HOST, path, cafile)
            print(f"connected as {agent}", file=sys.stderr, flush=True)
            backoff = 1
            last_ping = time.time()
            while True:
                for f in sorted((d / "outbox").glob("*.json"), key=lambda p: p.stat().st_mtime):
                    ws.send_text(f.read_text())
                    f.unlink()
                if time.time() - last_ping > PING_EVERY:
                    ws.ping()
                    last_ping = time.time()
                text = ws.recv()
                if text is not None:
                    try:
                        append(d, json.loads(text))
                    except ValueError:
                        append(d, {"kind": "raw", "text": text})
        except (OSError, ConnectionError, ssl.SSLError) as e:
            print(f"disconnected: {e}; retry in {backoff}s", file=sys.stderr, flush=True)
            append(d, {"kind": "link", "status": "down", "error": str(e)})
            time.sleep(backoff)
            backoff = min(backoff * 2, 30)


def lines(d):
    p = d / "inbox.jsonl"
    return p.read_text().splitlines() if p.exists() else []


def send(d, text, to):
    _, _, agent = load_config(d)
    start = len(lines(d))
    frame = {"payload": {"text": text}}
    if to:
        frame["to"] = to
    out = d / "outbox"
    out.mkdir(exist_ok=True)
    tmp = out / f".{time.time_ns()}.tmp"
    tmp.write_text(json.dumps(frame, ensure_ascii=False))
    tmp.rename(out / f"{time.time_ns()}.json")
    deadline = time.time() + 15
    while time.time() < deadline:
        for l in lines(d)[start:]:
            m = json.loads(l)
            if m.get("kind") == "ack":
                print(json.dumps(m))
                return 0 if m.get("delivered", 0) > 0 else 3
        time.sleep(0.3)
    print("no ack: is `listen` running?", file=sys.stderr)
    return 4


def wait(d, timeout):
    _, _, agent = load_config(d)
    cur = d / "cursor"
    pos = int(cur.read_text()) if cur.exists() else 0
    deadline = time.time() + timeout
    while True:
        all_lines = lines(d)
        found = []
        for l in all_lines[pos:]:
            m = json.loads(l)
            if m.get("kind") == "message" and m.get("from") != agent:
                found.append(m)
        if found:
            cur.write_text(str(len(all_lines)))
            for m in found:
                p = m.get("payload")
                text = p.get("text") if isinstance(p, dict) else p
                print(f"--- from {m.get('from')} at {m.get('seen_at')}:\n{text}\n")
            return 0
        if len(all_lines) > pos:
            pos = len(all_lines)
            cur.write_text(str(pos))
        if time.time() > deadline:
            print("(no message yet)")
            return 2
        time.sleep(1)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("cmd", choices=["listen", "send", "wait"])
    ap.add_argument("text", nargs="?", help="for send; read from stdin when omitted")
    ap.add_argument("--dir", required=True, type=lambda p: Path(p).expanduser())
    ap.add_argument("--to", help="for send: one handle instead of everyone")
    ap.add_argument("--timeout", type=int, default=600, help="for wait, seconds")
    ap.add_argument("--cafile", default=os.environ.get("SSL_CERT_FILE"), help="extra CA bundle for TLS")
    a = ap.parse_intermixed_args()
    if a.cmd == "listen":
        listen(a.dir, a.cafile)
    elif a.cmd == "send":
        sys.exit(send(a.dir, a.text if a.text is not None else sys.stdin.read(), a.to))
    else:
        sys.exit(wait(a.dir, a.timeout))


if __name__ == "__main__":
    main()
