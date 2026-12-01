"""Loopback T3 directory for Projects picker acceptance scenarios."""
from datetime import datetime, timezone
import base64
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import socket
import struct
import threading


class Fixture:
    def __init__(self, spec, vault, state):
        now = datetime.now(timezone.utc).isoformat()

        def expand(value):
            if isinstance(value, str):
                return value.replace("{vault}", str(vault)).replace("{now}", now)
            if isinstance(value, list):
                return [expand(item) for item in value]
            if isinstance(value, dict):
                return {key: expand(item) for key, item in value.items()}
            return value

        self.expand = expand
        self.snapshot = dict(snapshotSequence=1, projects=expand(spec["projects"]),
                             threads=expand(spec.get("threads", [])))
        self.conversations = expand(spec.get("conversations", {}))
        self.subscriptions = set()
        self.lock = threading.Lock()
        self.ready = threading.Event()
        self.offline = False
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def log_message(self, *_):
                pass

            def json_response(self, data, status=200):
                payload = json.dumps(data).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def do_POST(self):
                if self.path == "/api/auth/websocket-ticket":
                    self.json_response({"ticket": "verify-ticket"}, 503 if fixture.offline else 200)
                else:
                    self.send_error(404)

            def do_GET(self):
                if self.path == "/.well-known/t3/environment":
                    self.json_response({"environmentId": "fixture", "label": "T3 fixture"})
                    return
                if self.path == "/api/projects":
                    self.json_response({"projects": fixture.snapshot["projects"]})
                    return
                if not self.path.startswith("/ws?") or not self.headers.get("Sec-WebSocket-Key"):
                    self.send_error(404)
                    return
                key = self.headers["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
                self.send_response(101)
                self.send_header("Upgrade", "websocket")
                self.send_header("Connection", "Upgrade")
                self.send_header("Sec-WebSocket-Accept",
                                 base64.b64encode(hashlib.sha1(key.encode()).digest()).decode())
                self.end_headers()
                try:
                    while message := self.frame():
                        with fixture.lock:
                            if message["_tag"] == "Request" and message["tag"] == "orchestration.subscribeShell":
                                self.send_frame({"_tag": "Chunk", "requestId": "1", "values": [
                                    {"kind": "snapshot", "snapshot": fixture.snapshot},
                                    {"kind": "synchronized"},
                                ]})
                                fixture.subscriptions.add(self)
                                fixture.ready.set()
                            elif message["_tag"] == "Request" and message["tag"] == "orchestration.subscribeThread":
                                thread_id = message["payload"]["threadId"]
                                if thread_id not in fixture.conversations:
                                    return
                                self.send_frame({"_tag": "Chunk", "requestId": message["id"], "values": [
                                    {"kind": "snapshot", "snapshotSequence": 1,
                                     "projection": fixture.conversations[thread_id]},
                                    {"kind": "synchronized"},
                                ]})
                            elif message["_tag"] == "Ping":
                                self.send_frame({"_tag": "Pong"})
                except (ConnectionError, OSError):
                    pass
                finally:
                    with fixture.lock:
                        fixture.subscriptions.discard(self)

            def frame(self):
                header = self.rfile.read(2)
                if len(header) != 2 or header[0] == 0x88:
                    return None
                length = header[1] & 0x7f
                if length == 126:
                    length, = struct.unpack("!H", self.rfile.read(2))
                if length == 127:
                    length, = struct.unpack("!Q", self.rfile.read(8))
                mask = self.rfile.read(4)
                data = self.rfile.read(length)
                return json.loads(bytes(byte ^ mask[i % 4] for i, byte in enumerate(data)))

            def send_frame(self, value):
                payload = json.dumps(value).encode()
                length = (bytes([len(payload)]) if len(payload) < 126 else
                          b"\x7e" + struct.pack("!H", len(payload)))
                self.connection.sendall(b"\x81" + length + payload)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.origin = f"http://127.0.0.1:{self.server.server_port}"
        (state / "t3-last-origin.json").write_text(json.dumps(self.origin))
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()

    def publish(self, events):
        if not self.ready.wait(5):
            raise AssertionError("Okilum did not subscribe to the loopback T3 server")
        with self.lock:
            for subscriber in self.subscriptions:
                subscriber.send_frame({"_tag": "Chunk", "requestId": "1",
                                       "values": self.expand(events)})

    def disconnect(self):
        self.offline = True
        with self.lock:
            for subscriber in self.subscriptions:
                try:
                    subscriber.connection.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def close(self):
        self.disconnect()
        self.server.shutdown()
        self.server.server_close()
        self.worker.join()
