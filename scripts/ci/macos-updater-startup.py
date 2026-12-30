#!/usr/bin/env python3
"""Measure the production Reader with and without a newer offer on one hosted Mac."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid


def timings(log):
    records = [json.loads(line) for line in log.read_text().splitlines(keepends=True)
               if line.endswith("\n")] if log.exists() else []
    note = next((row for row in records if row["phase"] == "document_first_paint"), None)
    frame = next((row for row in records if row["phase"] == "ui_scale"
                  and row["details"]["reason"] == "first_frame"
                  and row["details"]["scale"].get("window_on_screen")), None)
    start = next((row for row in records if row["phase"] == "macos_updater_start"), None)
    discovery = next((row for row in records if row["phase"] == "macos_update_discovery"), None)
    if not all((note, frame, start, discovery)):
        return None
    return {
        "note_ms": note["elapsed_ms"],
        "first_frame_ms": frame["elapsed_ms"],
        "updater_start_ms": start["elapsed_ms"] - start["details"]["duration_ms"],
        "discovery_ms": discovery["elapsed_ms"],
        "available": discovery["details"]["available"],
    }


def launch(work, binary, framework, server, available):
    home = work / "home"
    state = home / "Library/Application Support/com.befeast.okilum"
    state.mkdir(parents=True)
    (state / "update-mode").write_text("ask")
    note = work / "notes/First note.md"
    note.parent.mkdir()
    note.write_text("# First note\n\nReader startup must precede update discovery.\n")
    contents = work / "Startup.app/Contents"
    (contents / "MacOS").mkdir(parents=True)
    executable = contents / "MacOS/okilum"
    shutil.copy2(binary, executable)
    subprocess.run(["ditto", framework, contents / "Frameworks/Sparkle.framework"], check=True)
    address = f"http://127.0.0.1:{server.server_port}"
    version = 2 if available else 1
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": f"com.befeast.okilum.startup-test.{uuid.uuid4().hex}",
        "CFBundleExecutable": "okilum",
        "CFBundleName": "Okilum Startup Test",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "0.1.1",
        "CFBundleVersion": "1",
        "SUFeedURL": f"{address}/{work.name}/appcast.xml",
        "SUEnableAutomaticChecks": True,
        "SUAllowsAutomaticUpdates": False,
        # Public test key from RFC 8032. Ask mode only reads metadata.
        "SUPublicEDKey": "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=",
        "NSAppTransportSecurity": {"NSAllowsLocalNetworking": True},
    }))
    (work / "appcast.xml").write_text(f"""<?xml version="1.0"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel><title>Okilum Startup Test</title>
    <item><title>Build {version}</title>
      <enclosure url="{address}/{work.name}/unused.zip" sparkle:version="{version}"
                 sparkle:shortVersionString="0.1.{version}" length="1" type="application/octet-stream" />
    </item>
  </channel>
</rss>
""")
    subprocess.run(["codesign", "--force", "--sign", "-", contents.parent], check=True)
    # OKILUM_STATE_DIR would disable Sparkle. Use a throwaway home and bundle identity.
    env = {key: value for key, value in os.environ.items() if not key.startswith("OKILUM_")}
    env.update(HOME=str(home), DYLD_FRAMEWORK_PATH=str(framework.parent))
    log = state / "reader-diagnostic.log"
    with subprocess.Popen([executable, "--single-file", note, "--no-history"], env=env) as app:
        try:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline and app.poll() is None:
                if result := timings(log):
                    return result
                time.sleep(0.05)
            raise AssertionError(log.read_text() if log.exists() else "No Reader startup log")
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    app.kill()


def main():
    assert sys.platform == "darwin" and os.environ.get("GITHUB_ACTIONS") == "true"
    binary, framework = (Path(argument).resolve() for argument in sys.argv[1:])
    with tempfile.TemporaryDirectory(prefix="okilum-updater-startup-") as directory:
        handler = partial(SimpleHTTPRequestHandler, directory=directory)
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            server_thread = threading.Thread(target=server.serve_forever)
            server_thread.start()
            try:
                # Record the first launch separately from the pair measured
                # once AppKit and the graphics stack have run on this host.
                for name, available in (("cold-control", False), ("up-to-date", False),
                                        ("new-offer", True)):
                    result = launch(Path(directory) / name, binary, framework, server, available)
                    print(json.dumps({"case": name, **result}), flush=True)
                    assert result["available"] == available, result
                    assert max(result["note_ms"], result["first_frame_ms"]) < result["updater_start_ms"], result
                    assert result["updater_start_ms"] < result["discovery_ms"], result
            finally:
                server.shutdown()
                server_thread.join()


if __name__ == "__main__":
    main()
