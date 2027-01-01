import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

exe = Path(sys.argv[1]).resolve(strict=True)
print("installed:", exe, hashlib.file_digest(exe.open("rb"), "sha256").hexdigest(), flush=True)
with tempfile.TemporaryDirectory(prefix="okilum-4282-") as temp:
    root = Path(temp)
    vault = root / "vault"
    vault.mkdir()
    note = vault / "Lantern.md"
    original = "# Lantern\r\n\r\nCafé lantern.\r\n".encode()
    note.write_bytes(original)
    revision = "sha256:" + hashlib.sha256(original).hexdigest()
    env = {k: v for k, v in os.environ.items() if not k.startswith("OKILUM_")}
    for key, folder in {"HOME": "home", "XDG_DATA_HOME": "data",
                        "XDG_CONFIG_HOME": "config", "XDG_CACHE_HOME": "cache",
                        "XDG_STATE_HOME": "xdg-state", "LOCALAPPDATA": "local",
                        "APPDATA": "roaming", "OKILUM_STATE_DIR": "state"}.items():
        location = root / folder
        env[key] = str(location)
        location.mkdir()
    env["USERPROFILE"] = env["HOME"]

    def run(*args, code=0):
        p = subprocess.run([str(exe), "cored", *args], cwd=vault, env=env,
                           capture_output=True, encoding="utf-8", timeout=30)
        print(json.dumps({"argv": args, "exit": p.returncode,
                          "stdout": p.stdout, "stderr": p.stderr}), flush=True)
        assert p.returncode == code, (args, p.returncode)
        return p.stdout + p.stderr if "--help" in args else json.loads(p.stdout)

    assert "read <PATH>" in run("read", "--help")
    assert "--expected-revision" in run("propose", "--help")
    read = run("read", "Lantern.md", "--vault", ".")
    assert read["ok"] and read["path"] == note.name and read["revision"] == revision
    assert base64.b64decode(read["content_base64"], validate=True) == original
    args = ("propose", "--vault", ".", "--path", note.name, "--expected-revision",
            revision, "--edits", json.dumps([{"byte_range": [2, 9], "replacement": "Lamp"}]),
            "--rationale", "Clarify heading", "--operation-id", "anchor-4282")
    proposal = run(*args)
    assert proposal["ok"] and proposal["status"] == "pending"
    assert proposal["operation_id"] == "anchor-4282" and proposal["expected_revision"] == revision
    expected = "sha256:" + hashlib.sha256(original[:2] + b"Lamp" + original[9:]).hexdigest()
    assert proposal["proposed_revision"] == expected
    stored = list((root / "state").rglob(proposal["proposal_id"] + ".json"))
    assert len(stored) == 1, stored
    assert list(stored[0].parent.glob("*.json")) == stored
    pending_bytes = stored[0].read_bytes()
    print("stored:", stored[0].relative_to(root), flush=True)
    stale = list(args)
    stale[6] = "sha256:" + "0" * 64
    stale[-1] = "stale-4282"
    assert run(*stale, code=12)["error"] == "conflict"
    assert list(stored[0].parent.glob("*.json")) == stored
    assert stored[0].read_bytes() == pending_bytes
    assert list(vault.iterdir()) == [note] and note.read_bytes() == original
    print("PASS: exact bytes, one local pending proposal, stale refusal, vault unchanged", flush=True)
