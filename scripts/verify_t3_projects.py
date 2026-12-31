"""Loopback T3 directory for Projects picker acceptance scenarios."""
from datetime import datetime, timedelta, timezone
import base64
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import socket
import struct
import threading
import time
import re
import uuid

NOW_OFFSET = re.compile(r"\{now(?:-(\d+)([dhm]))?\}")


def stamp(now, match):
    """`{now}` as before; `{now-5d}` / `{now-3h}` / `{now-20m}` that long ago."""
    if not match.group(1):
        return now.isoformat()
    unit = {"d": "days", "h": "hours", "m": "minutes"}[match.group(2)]
    return (now - timedelta(**{unit: int(match.group(1))})).isoformat()


def capture_open_url(rig, root):
    """Record desktop URL handoffs inside the isolated acceptance rig."""
    handlers = root / "t3-handlers"
    handlers.mkdir()
    opened = root / "t3-opened-url"
    scripts = {
        "xdg-mime": "printf '%s\\n' verify-t3.desktop",
        "xdg-open": "printf '%s\\n' \"$1\" > \"$OKILUM_VERIFY_T3_OPENED_URL\"",
    }
    for name, body in scripts.items():
        script = handlers / name
        script.write_text(f"#!/bin/sh\n{body}\n")
        script.chmod(0o700)
    rig.env["PATH"] = f'{handlers}:{rig.env["PATH"]}'
    rig.env["OKILUM_VERIFY_T3_OPENED_URL"] = str(opened)
    return opened


class Fixture:
    def __init__(self, spec, vault, state, outside=None):
        now = datetime.now(timezone.utc)

        def expand(value):
            if isinstance(value, str):
                text = value.replace("{vault}", str(vault))
                text = NOW_OFFSET.sub(lambda m: stamp(now, m), text)
                if outside is not None:
                    text = text.replace("{outside}", str(outside))
                return text
            if isinstance(value, list):
                return [expand(item) for item in value]
            if isinstance(value, dict):
                return {key: expand(item) for key, item in value.items()}
            return value

        self.expand = expand
        self.snapshot = dict(snapshotSequence=1, projects=expand(spec["projects"]),
                             threads=expand(spec.get("threads", [])))
        self.linked = expand(spec.get("linked", []))
        self.linked_discovery_unsupported = spec.get("linked_discovery_unsupported", False)
        self.conversations = expand(spec.get("conversations", {}))
        self.reply = expand(spec.get("reply"))
        self.commands = []
        # T3 command receipts (OrchestrationEngine): a known command ID returns
        # its first result. While `lost_acks` is positive, each accepted
        # command (new or replayed) is committed and the connection dropped
        # instead of acknowledging it; a step's `t3_lost_acks` resets it.
        self.receipts = {}
        self.lost_acks = spec.get("lost_acks", 0)
        self.post_commit_failures = spec.get("post_commit_failures", 0)
        # Opt-in MCP manager tools (#3492): pending ids per thread and recorded sends.
        self.pending = expand(spec.get("pending"))
        self.sends = []
        self.batch_sessions = {}
        self.batch_receipts = {}
        self.batch = spec.get("batch", False)
        self.message_reply = spec.get("message_reply")
        self.linked_messages = spec.get("linked_messages", False)
        self.linked_messages_offline = False
        self.linked_message_attempts = []
        self.linked_message_receipts = {}
        self.manager_creates = []
        self.linked_thread_requests = []
        self.subscriptions = set()
        self.thread_subscriptions = {}
        self.lock = threading.Lock()
        self.ready = threading.Event()
        self.offline = spec.get("offline", False)
        # project.update commands Okilum sent, and any that changed more than
        # the tracked folders (#3400).
        self.mutations = []
        self.violations = []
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
                if self.path == "/api/projects/mutate":
                    body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                    self.json_response(*fixture.mutate(body))
                elif self.path == "/api/auth/websocket-ticket":
                    self.json_response({"ticket": "verify-ticket"}, 503 if fixture.offline else 200)
                elif self.path == "/mcp":
                    body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                    method = body["method"]
                    if method == "notifications/initialized":
                        self.json_response({}, 202)
                        return
                    if method == "initialize":
                        result = {"protocolVersion": "2025-06-18"}
                    elif method == "tools/list":
                        result = {"tools": [{"name": name} for name in (
                            "t3_environment_read", "t3_thread_read", "t3_thread_send",
                            "t3_environment_links", "t3_project_list", "t3_thread_list",
                        ) if name != "t3_environment_links" or not fixture.linked_discovery_unsupported]
                            + ([{"name": "t3_pending_request"}] if fixture.pending is not None else [])
                            + ([{"name": "t3_thread_launch"}] if fixture.linked_messages or fixture.batch else [])}
                    elif method == "tools/call":
                        params = body["params"]
                        name = params["name"]
                        args = params["arguments"]
                        if name == "t3_pending_request" and fixture.pending is not None:
                            require_list = args.get("action") == "list"
                            if not require_list:
                                raise AssertionError(f"Unexpected pending action: {args}")
                            value = {"requestIds": fixture.pending.get(args["threadId"], [])}
                        elif name == "t3_thread_send" and fixture.linked_messages and "environmentId" in args:
                            with fixture.lock:
                                value = fixture.linked_message(args)
                                if value is None:
                                    self.close_connection = True
                                    return
                        elif name == "t3_thread_launch" and fixture.batch:
                            with fixture.lock:
                                request = args["clientRequestId"]
                                assert request.startswith("okilum-batch-"), args
                                fixture.manager_creates.append(args)
                                value = fixture.batch_sessions.setdefault(request, {
                                    "threadId": f"batch-session-{len(fixture.batch_sessions) + 1}",
                                    "projectId": args["projectId"],
                                    "title": args["title"],
                                    "runId": None,
                                })
                        elif name == "t3_thread_read" and fixture.batch:
                            value = {"thread": next(t for t in fixture.batch_sessions.values()
                                                    if t["threadId"] == args["threadId"])}
                        elif name == "t3_thread_send" and fixture.batch:
                            with fixture.lock:
                                assert any(t["threadId"] == args["threadId"]
                                           for t in fixture.batch_sessions.values()), args
                                fixture.sends.append(args)
                                request = args["clientRequestId"]
                                number = len(fixture.batch_receipts) + 1
                                value = fixture.batch_receipts.setdefault(request, {
                                    "threadId": args["threadId"], "messageId": f"batch-message-{number}",
                                    "runId": f"batch-run-{number}", "status": "running", "delivery": "queued",
                                })
                                if fixture.lost_acks:
                                    fixture.lost_acks -= 1
                                    self.close_connection = True
                                    return
                        elif name == "t3_thread_launch" and fixture.linked_messages:
                            with fixture.lock:
                                value = fixture.create_manager(args)
                                if fixture.lost_acks:
                                    fixture.lost_acks -= 1
                                    self.close_connection = True
                                    return
                        elif name == "t3_thread_send" and fixture.pending is not None:
                            with fixture.lock:
                                fixture.sends.append(args)
                            value = {"threadId": args["threadId"], "messageId": f"m{len(fixture.sends)}",
                                     "runId": f"r{len(fixture.sends)}", "status": "running",
                                     "delivery": "queued"}
                        elif name == "t3_environment_links":
                            value = {"environmentId": "fixture", "links": [
                                {"environmentId": peer["id"], "label": peer["label"],
                                 "status": peer.get("status", "unreachable" if peer.get("error") else "reachable"),
                                 "expiresAt": peer.get("expiresAt", "2099-01-01T00:00:00Z"),
                                 "lastError": peer.get("error")}
                                for peer in fixture.linked
                            ]}
                        elif name == "t3_project_list" and "environmentId" not in args:
                            value = {"projects": fixture.snapshot["projects"], "nextCursor": None}
                        else:
                            peer = next(peer for peer in fixture.linked
                                        if peer["id"] == args["environmentId"])
                            if name == "t3_project_list":
                                value = {"projects": peer["projects"], "nextCursor": None}
                            elif name == "t3_thread_list":
                                with fixture.lock:
                                    fixture.linked_thread_requests.append(args)
                                    delay = peer.pop("first_thread_delay", 0)
                                time.sleep(delay)
                                value = {"threads": [thread for thread in peer.get("threads", [])
                                                     if args.get("allProjects") or
                                                     thread["projectId"] == args.get("projectId")],
                                         "nextCursor": None}
                            elif name == "t3_thread_read":
                                if fixture.linked_messages and fixture.linked_messages_offline:
                                    self.json_response({"jsonrpc": "2.0", "id": body["id"],
                                                        "result": {"isError": True, "structuredContent": {
                                                            "code": "environment_unreachable",
                                                            "message": "Linked environment unreachable.",
                                                        }}})
                                    return
                                thread = args["threadId"]
                                value = {"thread": peer["thread_details"][thread]}
                                if fixture.linked_messages:
                                    conversation = peer.get("conversations", {}).get(thread, {})
                                    items = conversation.get("turnItems", [])
                                    value["items"] = [
                                        {"position": pos, "type": item["type"],
                                         "text": item.get("text"), "textTruncated": False,
                                         "creationSource": item.get("creationSource"),
                                         "sourceThreadId": thread,
                                         "messageId": item.get("messageId")}
                                        for pos, item in enumerate(items)
                                    ][-args.get("limit", 100):]
                            else:
                                raise AssertionError(f"Unexpected tool: {name}")
                        result = {"structuredContent": value}
                    else:
                        raise AssertionError(f"Unexpected MCP method: {method}")
                    self.json_response({"jsonrpc": "2.0", "id": body["id"], "result": result})
                else:
                    self.send_error(404)

            def do_GET(self):
                if self.path == "/.well-known/t3/environment":
                    self.json_response({"environmentId": "fixture", "label": "T3 fixture"},
                                       503 if fixture.offline else 200)
                    return
                if self.path == "/api/orchestration/shell":
                    self.json_response(fixture.snapshot)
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
                            elif message["_tag"] == "Request" and message["tag"] in (
                                "orchestration.subscribeThread", "peerLinks.subscribeThread",
                            ):
                                payload = message["payload"]
                                thread_id = payload["threadId"]
                                if message["tag"] == "peerLinks.subscribeThread":
                                    peer = next(peer for peer in fixture.linked
                                                if peer["id"] == payload["environmentId"])
                                    conversations = peer.get("conversations", {})
                                    address = (peer["id"], thread_id)
                                else:
                                    conversations = fixture.conversations
                                    address = thread_id
                                if thread_id not in conversations:
                                    return
                                self.send_frame({"_tag": "Chunk", "requestId": message["id"], "values": [
                                    {"kind": "snapshot", "snapshotSequence": fixture.snapshot["snapshotSequence"],
                                     "projection": conversations[thread_id]},
                                    {"kind": "synchronized"},
                                ]})
                                fixture.thread_subscriptions.setdefault(address, []).append(
                                    (self, message["id"])
                                )
                            elif message["_tag"] == "Request" and message["tag"] == "orchestration.dispatchCommand":
                                fixture.respond(self, message)
                            elif message["_tag"] == "Ping":
                                self.send_frame({"_tag": "Pong"})
                except (ConnectionError, OSError):
                    pass
                finally:
                    with fixture.lock:
                        fixture.subscriptions.discard(self)
                        for subs in fixture.thread_subscriptions.values():
                            subs[:] = [(sub, req) for sub, req in subs if sub is not self]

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

    def create_manager(self, args):
        assert "message" not in args and "attachments" not in args, args
        request = args["clientRequestId"]
        uuid.UUID(request.removeprefix("okilum-"))
        peer = next(peer for peer in self.linked if peer["id"] == args["environmentId"])
        assert args["projectId"] in [project["id"] for project in peer["projects"]], args
        thread_id = f"created-{request}"
        self.manager_creates.append(args)
        details = peer.setdefault("thread_details", {})
        if thread_id not in details:
            summary = {"threadId": thread_id, "projectId": args["projectId"], "title": args["title"],
                       "status": "idle", "model": "Codex", "providerInstanceId": "codex",
                       "runtimeMode": "read-only", "updatedAt": datetime.now(timezone.utc).isoformat()}
            peer.setdefault("threads", []).append(summary)
            details[thread_id] = summary
            peer.setdefault("conversations", {})[thread_id] = {
                "thread": {**summary, "id": thread_id},
                "runs": [], "attempts": [], "turnItems": [], "visibleTurnItems": [],
            }
        return {"threadId": thread_id, "projectId": args["projectId"], "runId": None, "status": None}

    def linked_message(self, args):
        environment, thread_id = args["environmentId"], args["threadId"]
        peer = next(peer for peer in self.linked if peer["id"] == environment)
        key = (environment, thread_id, args["clientRequestId"])
        uuid.UUID(key[2].removeprefix("okilum-"))
        self.linked_message_attempts.append(args)
        if key not in self.linked_message_receipts:
            conversation = peer["conversations"][thread_id]
            receipt = {"threadId": thread_id, "messageId": key[2], "runId": f"run-{key[2]}",
                       "status": "running", "delivery": "started"}
            self.message_item(conversation, (environment, thread_id), thread_id,
                              f"user-{key[2]}", receipt["runId"], "user", args["message"])
            self.message_item(conversation, (environment, thread_id), thread_id,
                              f"assistant-{key[2]}", receipt["runId"], "assistant", "Linked manager reply.")
            self.sends.append(args)
            self.linked_message_receipts[key] = receipt
        if self.lost_acks:
            self.lost_acks -= 1
            return None
        return self.linked_message_receipts[key]

    def message_item(self, conversation, address, thread_id, item_id, run_id, role, text):
        self.snapshot["snapshotSequence"] += 1
        ordinal = max((it.get("ordinal", 0) for it in conversation["turnItems"]), default=0) + 1
        item = {"id": item_id, "threadId": thread_id, "runId": run_id, "ordinal": ordinal,
                "type": f"{role}_message", "status": "completed", "text": text}
        if isinstance(address, tuple) and role == "user":
            item.update(creationSource="mcp", messageId=item_id)
        conversation["turnItems"].append(item)
        conversation.setdefault("visibleTurnItems", []).append(
            {"sourceThreadId": thread_id, "sourceItemId": item_id,
             "visibility": "local", "item": item})
        for sub, req_id in self.thread_subscriptions.get(address, []):
            sub.send_frame({"_tag": "Chunk", "requestId": req_id, "values": [{
                "kind": "event", "sequence": self.snapshot["snapshotSequence"], "event": {
                    "type": "turn-item.updated", "threadId": thread_id, "payload": item,
                },
            }]})

    def respond(self, handler, message):
        command = message["payload"]
        self.commands.append(command)
        receipt = self.receipts.get(command.get("commandId"))
        if receipt is not None:
            self.acknowledge(handler, message, receipt)
            return
        exit = {"_tag": "Failure", "cause": []}
        reply_kind = self.reply.get("kind") if self.reply else None
        attempts = self.commands if reply_kind is None else [
            attempt for attempt in self.commands if attempt["type"] == reply_kind
        ]
        if (self.reply and (reply_kind is None or command["type"] == reply_kind)
                and len(attempts) == self.reply["attempts"]):
            expected = self.reply["command"]
            first = attempts[0]
            if (all(command.get(k) == v for k, v in expected.items())
                    and all(attempt == first for attempt in attempts)
                    and command.get("commandId", "").startswith("okilum-")):
                uuid.UUID(command["commandId"].removeprefix("okilum-"))
                seq = self.snapshot["snapshotSequence"] + 1
                self.snapshot["snapshotSequence"] = seq
                thread = next(t for t in self.snapshot["threads"] if t["id"] == command["threadId"])
                thread.update(status="running", hasPendingUserInput=False)
                exit = {"_tag": "Success", "value": {"sequence": seq}}
                for subscriber in self.subscriptions:
                    subscriber.send_frame({"_tag": "Chunk", "requestId": "1", "values": [{
                        "kind": "thread.updated", "sequence": seq, "location": "active",
                        "thread": thread,
                    }]})
        elif (command.get("type") == "message.dispatch"
              and command.get("threadId") in self.conversations
              and command.get("text", "").strip()
              and command.get("commandId", "").startswith("okilum-")):
            uuid.UUID(command["commandId"].removeprefix("okilum-"))
            thread_id = command["threadId"]
            conv = self.conversations[thread_id]
            seq = self.snapshot["snapshotSequence"] + 1
            run_id = f"run-{seq}"
            self.message_item(conv, thread_id, thread_id, command.get("messageId") or f"msg-{seq}",
                              run_id, "user", command["text"])
            if self.message_reply:
                self.message_item(conv, thread_id, thread_id, f"reply-{seq}", run_id,
                                  "assistant", self.message_reply)
            exit = {"_tag": "Success", "value": {"sequence": seq}}
        if exit["_tag"] == "Success":
            self.receipts[command["commandId"]] = exit
        self.acknowledge(handler, message, exit)

    def acknowledge(self, handler, message, exit):
        if exit["_tag"] == "Success" and self.lost_acks:
            self.lost_acks -= 1
            handler.connection.shutdown(socket.SHUT_RDWR)
            return
        if exit["_tag"] == "Success" and self.post_commit_failures:
            self.post_commit_failures -= 1
            exit = {
                "_tag": "Failure",
                "cause": [{"_tag": "Fail", "error": {
                    "_tag": "OrchestrationDispatchCommandError",
                    "message": "Post-commit step failed",
                }}],
            }
        handler.send_frame({"_tag": "Exit", "requestId": message["id"], "exit": exit})

    def observed_sends(self):
        with self.lock:
            return self.sends.copy()

    def observed_commands(self):
        with self.lock:
            return self.commands.copy()

    def with_operation_id(self, value, command_index):
        if "{operation_id}" not in value:
            return value
        command_id = self.observed_commands()[command_index]["commandId"]
        assert command_id.startswith("okilum-")
        operation_id = command_id.removeprefix("okilum-")
        uuid.UUID(operation_id)
        return value.replace("{operation_id}", operation_id)
    def mutate(self, body):
        """T3's `project.update`, limited to what Okilum may send here."""
        with self.lock:
            self.mutations.append(body)
            allowed = {"type", "commandId", "projectId", "trackFolders", "untrackFolders"}
            project = next((p for p in self.snapshot["projects"]
                            if p["id"] == body.get("projectId")), None)
            if body.get("type") != "project.update" or set(body) - allowed or project is None:
                self.violations.append(body)
                return {"_tag": "EnvironmentRequestInvalidError", "code": "invalid_request"}, 400
            norm = os.path.normpath
            gone = {norm(path) for path in body.get("untrackFolders", [])}
            tracked = [f for f in project.get("trackedFolders", []) if norm(f["path"]) not in gone]
            for folder in body.get("trackFolders", []):
                if all(norm(known["path"]) != norm(folder["path"]) for known in tracked):
                    tracked.append({"path": folder["path"], "name": folder["name"]})
            project["trackedFolders"] = tracked
            seq = self.snapshot["snapshotSequence"] + 1
            self.snapshot["snapshotSequence"] = seq
            event = {"kind": "project.updated", "sequence": seq, "project": project}
            for subscriber in self.subscriptions:
                subscriber.send_frame({"_tag": "Chunk", "requestId": "1", "values": [event]})
            return project, 200

    def tracked(self, project_id):
        with self.lock:
            project = next(p for p in self.snapshot["projects"] if p["id"] == project_id)
            return [folder["path"] for folder in project.get("trackedFolders", [])]

    def observed_linked_thread_requests(self):
        with self.lock:
            return self.linked_thread_requests.copy()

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

    def reconnect(self):
        self.offline = False

    def close(self):
        self.disconnect()
        self.server.shutdown()
        self.server.server_close()
        self.worker.join()
