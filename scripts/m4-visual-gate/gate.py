#!/usr/bin/env python3
"""Compare an isolated Sprint render with the last installed, accepted Sprint."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

import compare


HERE = Path(__file__).resolve().parent
FIXTURES = HERE.parents[1] / "tests/fixtures/lifecycle-vault"
sys.path.insert(0, str(HERE.parent / "m4-smoke"))
from macos_smoke import compile_swift_helper

SCHEMA = 1
TIME_LIMIT = 170
NOTE = "VisualFixture.md"
BODY = """# Input normalization

Keep sensor samples in the unit interval before writing a batch to disk.

> [!note]- Calibration note
> Details remain collapsed.

## Runtime clamp

Clamp a single sample at the point where it enters the pipeline.

```cpp
// TypingAnchor
return sample;
```

## Test fixture

This text follows the fence.
"""
CROPS = {
    "toolbar": (68, 0, 1200, 46),
    "sidebar": (0, 46, 250, 90),
    "menu": (140, 46, 635, 700),
    "switcher": (250, 55, 1000, 680),
    "tooltip": (600, 125, 1170, 470),
    "editor": (250, 95, 1170, 535),
    "whats-new": (760, 0, 1200, 68),
}
REQUIRED = (
    "toolbar-light", "sidebar-light", "vault-menu", "tooltip", "editor", "fence-up",
    "fence-down", "closing-fence-up", "closing-fence-down", "whats-new",
    "toolbar-dark", "sidebar-dark", "vault-menu-many", "vault-switcher",
    "vault-switcher-search",
)


def write_json(path, value):
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as file:
        tmp = Path(file.name)
        try:
            json.dump(value, file, ensure_ascii=True, indent=2)
            file.write("\n")
            file.flush()
            os.replace(tmp, path)
        finally:
            tmp.unlink(missing_ok=True)


def bundle(app):
    with (app / "Contents/Info.plist").open("rb") as file:
        info = plistlib.load(file)
    build, source = info["CFBundleVersion"], info["OkilumSourceCommit"]
    if not re.fullmatch(r"[1-9][0-9]*", build) or not re.fullmatch(r"[a-f0-9]{40}", source):
        raise ValueError("The app bundle must identify its build number and full source commit")
    name = info["CFBundleExecutable"]
    if name != "okilum":
        raise ValueError("Unexpected bundle executable")
    return {"build": build, "source": source}, app / "Contents/MacOS" / name


def install_fixture(root, theme, count):
    state = root / "state"
    state.mkdir()
    vault = root / "OrchardVault"
    shutil.copytree(FIXTURES, vault)
    declaration = vault / ".okilum/vault.json"
    layout = json.loads(declaration.read_text())
    write_json(declaration, {**layout, "name": "OrchardVault"})
    (vault / NOTE).write_text(BODY)
    (vault / "Field guide.md").write_text("# Field guide\n")
    write_json(state / "features.json", {"agents": True, "second_brain": True})
    write_json(state / "reader-ui.json", {"version": 1, "appearance": theme, "note_open_mode": "read"})
    key = hashlib.sha256(os.fsencode(vault)).hexdigest()[:24]
    (state / "sidebar").mkdir()
    at = int(time.time())
    write_json(state / f"sidebar/{key}.json", {"left_mode": "tree", "now_enabled": False,
               "recent": [[NOTE, at - 5], ["Field guide.md", at - 10]]})
    roots = [vault]
    for i in range(1, count):
        other = root / ("index-needle" if i == 11 else f"Sample {i:02}")
        if i != 3:  # An unavailable vault is still a known vault.
            other.mkdir()
            (other / ".okilum").mkdir()
            write_json(other / ".okilum/vault.json", {"version": 1, "name": f"Sample {i:02}"})
        roots.append(other)
    write_json(state / "update-session.json", {
        "schema": 1,
        "recent_roots": list(map(str, roots)),
        "last_opened": {str(path): at - 60 * i for i, path in enumerate(roots)},
    })


class Reader:
    def __init__(self, helper, app, root, theme, count, output):
        self.helper = helper
        self.app = app.resolve()
        self.root = root
        self.log = output / f"app-{theme}.log"
        self.index = 0
        install_fixture(root, theme, count)
        # No inherited application CLI, profile, networking or service overrides.
        env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "LANG") if key in os.environ}
        home = root / "home"
        home.mkdir()
        env.update(HOME=str(home), OKILUM_STATE_DIR=str(root / "state"), OKILUM_M4_VISUAL_FIXTURE=str(root),
                   OKILUM_M4_VISUAL_PARENT_PID=str(os.getpid()),
                   TMPDIR=str(root.parent), XDG_CACHE_HOME=str(root / "cache"),
                   XDG_STATE_HOME=str(root / "state"))
        with self.log.open("w") as log:
            started = subprocess.run([str(helper), "--gate-launch", str(self.app)], env=env,
                                     stdin=subprocess.DEVNULL, stderr=log,
                                     stdout=subprocess.PIPE, text=True, timeout=9)
        if started.returncode:
            raise RuntimeError(self.log.read_text().strip() or "LaunchServices did not launch the visual fixture")
        self.pid = int(started.stdout)
        if self.pid <= 0:
            raise RuntimeError("LaunchServices returned no isolated Reader PID")
        self.id = None

    def __enter__(self):
        return self

    def __exit__(self, *_):
        subprocess.run([str(self.helper), "--gate-stop", str(self.pid), str(self.app)],
                       check=True, timeout=3)
        diagnostic = self.root / "state/reader-diagnostic.log"
        if diagnostic.is_file():
            with self.log.open("ab") as output, diagnostic.open("rb") as source:
                source.seek(max(0, diagnostic.stat().st_size - 20000))
                shutil.copyfileobj(source, output)

    def alive(self):
        try:
            os.kill(self.pid, 0)
        except ProcessLookupError as error:
            raise RuntimeError("Isolated Reader exited before the check finished") from error

    def wait_file(self, path, seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.alive()
            if path.is_file():
                return path.read_text()
            time.sleep(0.025)
        raise TimeoutError(f"Isolated Reader did not write {path.name}")

    def run_helper(self, *args):
        return json.loads(subprocess.check_output([str(self.helper), *args], timeout=5))

    def frame(self):
        self.alive()
        if self.id is None:
            self.id = int(self.wait_file(self.root / "window", 12))
        window = self.run_helper("--gate-window", str(self.pid), str(self.id))
        if not window["owned"]:
            raise RuntimeError("WindowServer did not expose the isolated Reader window")
        if not window["background"]:
            raise RuntimeError("Could not verify that the isolated Reader stayed in the background")
        frame = self.root / "frame.png"
        frame.unlink(missing_ok=True)
        # Window-only capture. A desktop/rectangle fallback can expose other apps.
        subprocess.run(["/usr/sbin/screencapture", "-x", "-o", "-l", str(self.id), str(frame)],
                       check=True, timeout=5)
        self.alive()
        image = compare.open_rgb(frame)
        expected = (compare.SIZE, tuple(n * 2 for n in compare.SIZE))
        if image.size not in expected:
            raise RuntimeError(f"Unexpected Reader image size {image.size}")
        if image.size == compare.SIZE:
            image = image.resize(expected[1])
        return image

    def ocr(self, image):
        path = self.root / "ocr.png"
        image.save(path)
        return self.run_helper("--ocr", str(path))

    def input(self, kind, **fields):
        idx = self.index
        self.index += 1
        write_json(self.root / f"input-{idx}.json", {"kind": kind, **fields})
        result = json.loads(self.wait_file(self.root / f"output-{idx}.json", 3))
        if "error" in result:
            raise RuntimeError(result["error"])
        return result["editor"]

    def point_at(self, kind, crop, match):
        x, y, w, h = match
        left, top, right, bottom = crop
        self.input(kind, x=left + (right - left) * (x + w / 2),
                   y=top + (bottom - top) * (y + h / 2))

    def until_text(self, box, label, seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            frame = self.frame()
            crop = frame.crop(compare.pixel_box(box))
            if compare.find_text(self.ocr(crop), label, required=False):
                return frame
            time.sleep(0.15)
        raise TimeoutError(f"Did not see {label!r} in isolated Reader")


def save_region(report, key, frame, crop):
    region = frame.crop(compare.pixel_box(crop))
    region.save(report / "after" / f"{key}.png")
    return region


def assertion(errors, label, check, *args):
    try:
        check(*args)
    except ValueError as error:
        errors.append(f"{label}: {error}")


def check_editor(reader, report, errors):
    crop = CROPS["editor"]
    reader.input("edit")
    time.sleep(0.25)
    editor = reader.input("caret", marker="TypingAnchor")
    if not editor or "// TypingAnchor\n" not in editor["text"]:
        raise RuntimeError("Typing control is not in the C++ source editor")
    initial = reader.until_text(crop, "TypingAnchor", 6)
    region = save_region(report, "editor", initial, crop)
    marker = compare.find_text(reader.ocr(region), "TypingAnchor")
    above = (crop[0], crop[1], crop[2], crop[1] + marker[1] * (crop[3] - crop[1]) - 22)
    above = compare.pixel_box(above)
    reference = initial.crop(above)
    if reference.width < 300 or reference.height < 90:
        raise RuntimeError("The typing control leaves too little document above the C++ block")
    changed_frames = 0
    for _ in range(30):
        editor = reader.input("key", key="x")
        # Wait for the first compositor frame after this key before sending the next.
        time.sleep(0.055)
        current = reader.frame().crop(above)
        stats, diff = compare.compare(reference, current, strict=True)
        if stats["failed"]:
            changed_frames += 1
            if changed_frames == 1:
                reference.save(report / "typing-before.png")
                current.save(report / "typing-after.png")
                diff.save(report / "typing-diff.png")
    if not editor or "TypingAnchor" + 30 * "x" + "\n" not in editor["text"]:
        errors.append("Editor did not receive all 30 typed keys on the C++ line")
    if changed_frames:
        errors.append(f"{changed_frames}/30 captures moved or changed pixels above the C++ block")
    for position, marker, prefix in (("opening", "```cpp", "fence"),
                                     ("closing", "return sample;\n```", "closing-fence")):
        for key, delta in (("up", -1), ("down", 1)):
            start = reader.input("caret", marker=marker)
            after = reader.input("key", key=key)
            if not start or not after or after["line"] != start["line"] + delta:
                errors.append(f"{key.title()} did not move one line from the end of the {position} C++ fence")
            time.sleep(0.12)
            save_region(report, f"{prefix}-{key}", reader.frame(), crop)


def mask_fixture_paths(image, lines):
    # Keep the path labels visible and preserve their row layout. Redact only
    # the changing private temporary path text from comparison copies.
    from PIL import ImageDraw
    draw = ImageDraw.Draw(image)
    for item in lines:
        text = compare.clean(item["text"])
        if "okilum-visual-" in text or "/var/folders/" in text:
            x, y, w, h = (item[key] for key in ("x", "y", "w", "h"))
            left = max(0, round(x * image.width) - 3)
            top = max(0, round(y * image.height) - 3)
            right = min(image.width - 1, round((x + w) * image.width) + 3)
            bottom = min(image.height - 1, round((y + h) * image.height) + 3)
            draw.rectangle((left, top, right, bottom), fill=image.getpixel((left, top)))


def run_theme(helper, app, report, theme, build, errors):
    dark = theme == "dark"
    with tempfile.TemporaryDirectory(prefix="okilum-visual-") as directory:
        with Reader(helper, app, Path(directory).resolve(), theme, 12 if dark else 5, report) as reader:
            editor_box = CROPS["editor"]
            frame = reader.until_text(editor_box, "Input normalization", 12)
            toolbar_box = CROPS["toolbar"]
            toolbar = save_region(report, f"toolbar-{theme}", frame, toolbar_box)
            toolbar_text = reader.ocr(toolbar)
            assertion(errors, "Toolbar " + theme, compare.toolbar, toolbar_text)
            sidebar = save_region(report, f"sidebar-{theme}", frame, CROPS["sidebar"])
            assertion(errors, "Sidebar " + theme, compare.sidebar, reader.ocr(sidebar))
            vault = compare.find_text(toolbar_text, "OrchardVault", required=False)
            reader.point_at("click", toolbar_box, vault or (0.15, 0.1, 0.08, 0.6))
            time.sleep(0.35)
            snapshot = reader.frame()
            menu_name = "vault-menu-many" if dark else "vault-menu"
            menu = save_region(report, menu_name, snapshot, CROPS["menu"])
            menu_text = reader.ocr(menu)
            assertion(errors, menu_name, compare.vault_menu, menu_text, dark)
            menu.save(report / f"{menu_name}-raw.png")
            mask_fixture_paths(menu, menu_text)
            menu.save(report / "after" / f"{menu_name}.png")
            if dark:
                all_vaults = compare.find_text(menu_text, "All vaults", required=False)
                if all_vaults:
                    reader.point_at("click", CROPS["menu"], all_vaults)
                    time.sleep(0.35)
                switcher = save_region(report, "vault-switcher", reader.frame(), CROPS["switcher"])
                lines = reader.ocr(switcher)
                assertion(errors, "Vault switcher", compare.vault_switcher, lines)
                switcher.save(report / "vault-switcher-raw.png")
                mask_fixture_paths(switcher, lines)
                switcher.save(report / "after/vault-switcher.png")
                if all_vaults:
                    for key in "needle":
                        reader.input("key", key=key)
                    time.sleep(0.35)
                filtered = save_region(report, "vault-switcher-search", reader.frame(), CROPS["switcher"])
                lines = reader.ocr(filtered)
                assertion(errors, "Vault switcher search", compare.vault_switcher, lines, True)
                mask_fixture_paths(filtered, lines)
                filtered.save(report / "after/vault-switcher-search.png")
                return
            reader.input("key", key="escape")
            reader.input("move", x=730, y=500)
            frame = reader.until_text(editor_box, "TypingAnchor", 5)
            line = compare.find_text(reader.ocr(frame.crop(compare.pixel_box(editor_box))), "TypingAnchor")
            y = editor_box[1] + (editor_box[3] - editor_box[1]) * (line[1] + line[3] / 2)
            # The block language badge is alongside Copy at the right edge of
            # the rendered document. Probe only the fixed set of badge positions.
            tooltip = CROPS["tooltip"]
            for x in range(1130, 709, -18):
                reader.input("move", x=x, y=y)
                time.sleep(0.06)
                snapshot = reader.frame()
                lines = reader.ocr(snapshot.crop(compare.pixel_box(tooltip)))
                if compare.find_text(lines, ".cpp", required=False):
                    break
            card = save_region(report, "tooltip", snapshot, tooltip)
            assertion(errors, "C++ tooltip", compare.tooltip, lines, card)
            reader.input("move", x=730, y=500)
            check_editor(reader, report, errors)
            reader.input("notes")
            deadline = time.monotonic() + 12
            while True:
                snapshot = reader.frame()
                full = snapshot.crop(compare.pixel_box((760, 0, 1200, 720)))
                lines = reader.ocr(full)
                if not any("loading" in compare.clean(line["text"]) for line in lines) or time.monotonic() >= deadline:
                    break
                time.sleep(0.2)
            full.save(report / "whats-new-full.png")
            save_region(report, "whats-new", snapshot, CROPS["whats-new"])
            assertion(errors, "What's new", compare.notes, lines, build)


def region_hashes(directory):
    return {name: hashlib.sha256((directory / f"{name}.png").read_bytes()).hexdigest()
            for name in REQUIRED}


def report_path(root, path):
    value = Path(path)
    if value.is_absolute() or len(value.parts) != 2 or not re.fullmatch(r"[1-9][0-9]*", value.parts[0]):
        raise ValueError("Invalid report reference")
    if not re.fullmatch(r"run-[a-z0-9_]+", value.parts[1]):
        raise ValueError("Invalid report attempt")
    return root / value


def baseline(root, installed):
    pointer = root / "accepted.json"
    if not pointer.exists():
        return None
    record = json.loads(pointer.read_text())
    if record["schema"] != SCHEMA or record["candidate"] != installed:
        raise ValueError("Accepted baseline does not identify the currently installed app")
    images = report_path(root, record["report"]) / "after"
    if region_hashes(images) != record["captures"]:
        raise ValueError("Accepted baseline images are incomplete or have changed")
    return images


def comparison(baseline_dir, report):
    from compare import compare, open_rgb
    stats = {}
    if baseline_dir is None:
        return stats
    for region in REQUIRED:
        name = region + ".png"
        previous = baseline_dir / name
        shutil.copyfile(previous, report / "before" / name)
        current = report / "after" / name
        if current.is_file():
            stats[region], diff = compare(open_rgb(previous), open_rgb(current))
            diff.save(report / "diff" / name)
    return stats


def capability(executable):
    if sys.platform != "darwin":
        raise RuntimeError("The visual gate requires macOS")
    env = {key: os.environ[key] for key in ("HOME", "PATH", "TMPDIR") if key in os.environ}
    result = subprocess.run([str(executable), "--m4-visual-gate-capability"], env=env,
                            capture_output=True, text=True, timeout=8)
    if result.returncode or result.stdout.strip() != "okilum-m4-visual-gate-v1":
        raise RuntimeError("This build has no focus-safe visual fixture mode; GUI was not launched")


def marker(result):
    print("M4 visual gate: " + json.dumps(result, ensure_ascii=True, separators=(",", ":")), flush=True)


def check(args):
    started = time.monotonic()
    expected = {"build": args.build, "source": args.source}
    result = {"schema": SCHEMA, "candidate": expected, "status": "ERROR", "dry_run": args.dry_run}
    report = None
    try:
        if not args.report_root.is_absolute() or not args.report_root.parent.is_dir():
            raise ValueError("Visual gate report directory must be absolute and its parent must exist")
        if not re.fullmatch(r"[1-9][0-9]*", args.build) or not re.fullmatch(r"[a-f0-9]{40}", args.source):
            raise ValueError("Invalid expected candidate identity")
        attempts = args.report_root / args.build
        attempts.mkdir(parents=True, exist_ok=True)
        report = Path(tempfile.mkdtemp(prefix="run-", dir=attempts))
        result["report"] = str(report.relative_to(args.report_root))
        for name in ("after", "before", "diff"):
            (report / name).mkdir()
        candidate, executable = bundle(args.app)
        if candidate != expected:
            raise ValueError("Staged bundle identity differs from the Sprint candidate")
        # This query exits before any AppKit startup, including on unsupported
        # pre-gate builds, where the command-line parser rejects the flag.
        capability(executable)
        try:
            from PIL import Image as _Image
        except ImportError as error:
            raise RuntimeError("The visual gate Python needs Pillow") from error
        installed = bundle(args.installed)[0] if args.installed.is_dir() else None
        base = baseline(args.report_root, installed)
        result["baseline"] = installed if base else None
        errors = []
        with tempfile.TemporaryDirectory(prefix="okilum-visual-tools-") as temp:
            helper = compile_swift_helper(Path(temp))
            if helper is None:
                raise RuntimeError("Swift Vision helper did not compile")
            permissions = json.loads(subprocess.check_output([str(helper), "--check-permissions"], timeout=5))
            if not permissions.get("screen_recording"):
                raise RuntimeError("Window capture permission is unavailable")
            for theme in ("light", "dark"):
                run_theme(helper, args.app, report, theme, args.build, errors)
        stats = comparison(base, report)
        result["regions"] = stats
        result["captures"] = region_hashes(report / "after")
        override = args.report_root / "override" / args.build
        approved = override.is_file() and override.read_text().strip() == args.source
        changed = [name for name, diff in stats.items() if diff["failed"]]
        if errors:
            result.update(status="FAIL", reason=errors[0], assertions=errors)
        elif base is None or changed:
            reason = ("No accepted baseline" if base is None else "Visual difference: " + ", ".join(changed))
            result.update(status="PASS" if approved else "FAIL", reason=reason, override=approved)
        else:
            result.update(status="PASS", reason="Mockup assertions and accepted baseline match")
    except Exception as error:
        result.update(status="ERROR", reason=f"{type(error).__name__}: {error}")
        if report:
            # Useful evidence from a partial run, when available, never an acceptance.
            try:
                installed = bundle(args.installed)[0] if args.installed.is_dir() else None
                comparison(baseline(args.report_root, installed), report)
            except Exception:
                pass
    result["seconds"] = round(time.monotonic() - started, 3)
    try:
        if report:
            write_json(report / "result.json", result)
        if result["status"] == "PASS" and not args.dry_run:
            write_json(args.receipt, {"report": result["report"], "candidate": expected})
    except OSError as error:
        result.update(status="ERROR", reason=f"Could not persist visual gate result: {error}")
    marker({key: result[key] for key in (
        "schema", "candidate", "status", "dry_run", "reason", "seconds", "report", "override"
    ) if key in result})
    return 0 if result["status"] == "PASS" else 1


def accept(args):
    pending = json.loads(args.receipt.read_text())
    report = report_path(args.report_root, pending["report"])
    result = json.loads((report / "result.json").read_text())
    actual, _ = bundle(args.installed)
    if (result["schema"] != SCHEMA or result["status"] != "PASS" or result["dry_run"]
            or result["report"] != pending["report"] or result["candidate"] != actual
            or pending["candidate"] != actual or region_hashes(report / "after") != result["captures"]):
        raise ValueError("Installed bundle does not match the verified gate result")
    write_json(args.report_root / "accepted.json", {
        "schema": SCHEMA, "candidate": actual, "report": result["report"], "captures": result["captures"],
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    test = sub.add_parser("check")
    commit = sub.add_parser("accept")
    for command in (test, commit):
        command.add_argument("--installed", type=Path, required=True)
        command.add_argument("--report-root", type=Path, required=True)
    test.add_argument("--app", type=Path, required=True)
    test.add_argument("--build", required=True)
    test.add_argument("--source", required=True)
    test.add_argument("--receipt", type=Path)
    test.add_argument("--dry-run", action="store_true", help="Run the same checks without publishing an install receipt")
    commit.add_argument("--receipt", required=True, type=Path)
    args = parser.parse_args()
    if args.action == "accept":
        accept(args)
        return 0
    if not args.dry_run and args.receipt is None:
        parser.error("check requires --receipt unless --dry-run is set")

    def timeout(_signum, _frame):
        raise TimeoutError("Visual gate exceeded its 170 s budget")

    signal.signal(signal.SIGTERM, timeout)
    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(TIME_LIMIT)
    return check(args)


if __name__ == "__main__":
    sys.exit(main())
