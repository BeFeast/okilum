#!/usr/bin/env python3
"""#3563: desktop click → first painted document frame (Read), isolated fixture.

Each trial: a Tk launcher button on workspace 9 (unfocused) records the click
wall time, sets OKILUM_LAUNCHER_CLICK_WALL_MS, and starts the binary through
hyprctl on workspace 9 silent. Metrics (ms):

  click_to_doc_wall   wall clock from click to document_first_paint in the log;
  doc_paint_ms        app trace from process start;
  process_to_doc_ms   same as doc_paint_ms (diagnostic);
  doc_in_first        document and reader_first_paint share one frame;
  first_line          OCR control: pinned heading line visible in the screenshot.

Usage: click_paint.py [--launcher hypr] NAME BIN [NAME BIN ...] OUT

Round 0 per mode is warmup. Cold = fresh HOME/cache per launch; warm reuses one
Mesa cache and index directory per binary (second launch).
"""
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[1]
_HERE = _ROOT / "scripts" / "perf"
if not _HERE.is_dir():
    _HERE = _ROOT / "perf"
sys.path.insert(0, str(_HERE / "editor"))
sys.path.insert(0, str(_HERE / "speed"))
import notes  # noqa: E402

args = sys.argv[1:]
launcher = "direct"
if args[:2] == ["--launcher", "hypr"]:
    launcher, args = "hypr", args[2:]
ROUNDS = int(os.environ.get("AB_ROUNDS", "7"))
MODES = os.environ.get("AB_MODES", "read").split(",")
out = Path(args[-1])
bins = dict(zip(args[0:-1:2], map(Path, args[1:-1:2])))
source_bytes = notes.checked()[notes.SMALL]
FIRST_LINE = source_bytes.split(b"\n", 1)[0].decode("ascii", "replace")


def rows(log: Path):
    result = []
    if log.exists():
        for line in log.read_text(errors="replace").splitlines():
            try:
                result.append(json.loads(line))
            except ValueError:
                pass
    return result


REAL_VAULT, REAL_NOTE = os.environ.get("AB_VAULT"), os.environ.get("AB_NOTE")
LAUNCHER_REQ = out / "launcher.req"
LAUNCHER_STOP = out / "launcher.stop"


def ensure_gui_env() -> None:
    uid = os.getuid()
    os.environ.setdefault("XDG_RUNTIME_DIR", f"/run/user/{uid}")
    hypr = Path(os.environ["XDG_RUNTIME_DIR"]) / "hypr"
    if hypr.is_dir() and "HYPRLAND_INSTANCE_SIGNATURE" not in os.environ:
        os.environ["HYPRLAND_INSTANCE_SIGNATURE"] = next(hypr.iterdir()).name
    os.environ.setdefault("WAYLAND_DISPLAY", "wayland-1")
    os.environ.setdefault("DISPLAY", ":0")


def _xdotool(*argv: str, check: bool = True) -> str:
    ensure_gui_env()
    done = subprocess.run(["xdotool", *argv], capture_output=True, text=True, timeout=10)
    if check and done.returncode:
        raise subprocess.CalledProcessError(done.returncode, done.args, done.stdout, done.stderr)
    return done.stdout


def start_launcher_widget():
    ensure_gui_env()
    LAUNCHER_STOP.unlink(missing_ok=True)
    for wid in _xdotool("search", "--name", "okilum-3563-launcher", check=False).split():
        subprocess.run(["xdotool", "windowkill", wid], timeout=5)
    env = {
        **os.environ,
        "OKILUM_3563_LAUNCH_REQUEST": str(LAUNCHER_REQ),
        "OKILUM_3563_LAUNCH_STOP": str(LAUNCHER_STOP),
    }
    proc = subprocess.Popen(
        [sys.executable, str(Path(__file__).with_name("launcher_widget.py"))],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for _ in range(50):
        if _xdotool("search", "--name", "okilum-3563-launcher", check=False).strip():
            return proc
        time.sleep(0.1)
    proc.kill()
    raise RuntimeError("launcher widget did not map")


def simulate_launcher_click() -> float:
    """Physical left click on the launcher control (xdotool); returns click wall ms."""
    wid = _xdotool("search", "--name", "okilum-3563-launcher").strip().split("\n")[0]
    geom = {}
    for line in _xdotool("getwindowgeometry", "--shell", wid).splitlines():
        key, _, value = line.partition("=")
        geom[key] = int(value)
    x = geom["X"] + geom["WIDTH"] // 2
    y = geom["Y"] + geom["HEIGHT"] // 2
    _xdotool("mousemove", str(x), str(y))
    click_wall_ms = time.time() * 1000
    _xdotool("click", "1")
    return click_wall_ms


def stop_launcher_widget(proc):
    LAUNCHER_STOP.touch()
    try:
        proc.wait(3)
    except subprocess.TimeoutExpired:
        proc.kill()


def ocr_first_line(png: Path) -> bool:
    text = subprocess.run(
        ["tesseract", str(png), "stdout", "-l", "eng", "--psm", "6"],
        capture_output=True,
        text=True,
        timeout=30,
    ).stdout
    return FIRST_LINE.split("#", 1)[-1].strip()[:24] in text.replace("\n", " ")


def launch(binary: Path, base: Path, source_mode: bool, mesa_cache: Path | None, index: Path):
    ensure_gui_env()
    home = base / "home"
    state = home / "okilum"
    state.mkdir(parents=True)
    if REAL_VAULT:
        vault, note = Path(REAL_VAULT), REAL_NOTE
    else:
        vault, note = base / "notes", notes.SMALL
        vault.mkdir(parents=True, exist_ok=True)
        (vault / notes.SMALL).write_bytes(source_bytes)
    layout = {"note": note, "source": source_mode, "live_preview": False}
    (state / "reader-ui.json").write_text(
        json.dumps(
            {
                "version": 1,
                "appearance": "light",
                "last_layout": layout,
                "vaults": {str(vault): layout},
            }
        )
    )
    env = {
        **os.environ,
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / "config"),
        "XDG_CACHE_HOME": str(home / "cache"),
        "XDG_DATA_HOME": str(home / "data"),
        "XDG_STATE_HOME": str(home / "state"),
        "OKILUM_STATE_DIR": str(state),
    }
    if str(binary).endswith(".AppImage"):
        inst = out / f"inst-{binary.stem}"
        managed = inst / "data/okilum/Okilum.AppImage"
        if not managed.exists():
            managed.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(binary, managed)
            managed.chmod(0o755)
        env.update(HOME=str(inst), XDG_DATA_HOME=str(inst / "data"))
        binary = managed
    if mesa_cache:
        env["MESA_SHADER_CACHE_DIR"] = str(mesa_cache)
    else:
        env.pop("MESA_SHADER_CACHE_DIR", None)
    argv = [str(binary), "--vault", str(vault), "--index-dir", str(index), "--note", note]
    log = state / "reader-diagnostic.log"
    shot = base / "document.png"

    click_wall_ms = simulate_launcher_click()
    env["OKILUM_LAUNCHER_CLICK_WALL_MS"] = str(click_wall_ms)
    if launcher == "hypr":
        envs = " ".join(
            f"{k}={v}"
            for k, v in env.items()
            if k
            in (
                "HOME",
                "XDG_CONFIG_HOME",
                "XDG_CACHE_HOME",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "OKILUM_STATE_DIR",
                "MESA_SHADER_CACHE_DIR",
                "OKILUM_LAUNCHER_CLICK_WALL_MS",
            )
        )
        done = subprocess.run(
            [
                "hyprctl",
                "dispatch",
                f"hl.dsp.exec_cmd([[env {envs} {' '.join(argv)}]], "
                '{ workspace = "9 silent" })',
            ],
            capture_output=True,
            text=True,
            timeout=5,
        )
        if done.returncode or done.stdout.strip() != "ok":
            raise RuntimeError(f"hyprctl exec: {done.stdout} {done.stderr}")
    else:
        proc = subprocess.Popen(argv, env=env, stdout=(base / "app.log").open("wb"), stderr=subprocess.STDOUT)
    found = None
    t0 = time.monotonic()
    while time.monotonic() - t0 < 30:
        if launcher == "direct" and proc.poll() is not None:
            raise RuntimeError(f"app exited {proc.returncode}")
        evs = rows(log)
        doc = next((r for r in evs if r.get("phase") == "document_first_paint"), None)
        if doc:
            found = (time.time() * 1000 - click_wall_ms, evs, doc)
            break
        time.sleep(0.01)
    if not found:
        subprocess.run(["pkill", "-f", "--", f"--index-dir {index} "], timeout=5)
        raise RuntimeError(f"no document_first_paint within 30 s: {base}")
    click_to_doc_wall, evs, doc = found
    time.sleep(0.35)
    evs = rows(log)
    get = lambda name: next((r for r in evs if r.get("phase") == name), None)
    first = get("reader_first_paint")
    launcher_ev = get("launcher_click")
    proc_start = get("process_start")
    if not REAL_VAULT and (doc.get("details") or {}).get("notes") != 1:
        raise RuntimeError(f"unexpected document event {doc}")
    pids = set(
        subprocess.run(
            ["pgrep", "-f", "--", f"--index-dir {index} "], capture_output=True, text=True, timeout=5
        ).stdout.split()
    )
    clients = json.loads(subprocess.run(["hyprctl", "clients", "-j"], capture_output=True, text=True, timeout=5).stdout)
    ours = [c for c in clients if str(c.get("pid")) in pids]
    subprocess.run(["pkill", "-f", "--", f"--index-dir {index} "], timeout=5)
    gone = time.monotonic() + 10
    while (
        time.monotonic() < gone
        and subprocess.run(["pgrep", "-f", "--", f"--index-dir {index} "], capture_output=True).returncode == 0
    ):
        time.sleep(0.1)
    time.sleep(0.5)
    if len(ours) != 1 or ours[0]["workspace"]["id"] != 9:
        raise SystemExit(f"STOP: window placement {[(c['workspace'], c.get('focusHistoryID')) for c in ours]}")
    if launcher == "hypr" and ours:
        geo = ours[0]
        region = f"{geo['at'][0]},{geo['at'][1]} {geo['size'][0]}x{geo['size'][1]}"
        grim = subprocess.run(["grim", "-g", region, str(shot)], capture_output=True, timeout=10)
        ocr_ok = ocr_first_line(shot) if grim.returncode == 0 and shot.exists() else None
    else:
        ocr_ok = None
    return {
        "click_to_doc_wall_ms": round(click_to_doc_wall, 1),
        "doc_paint_ms": round(doc["elapsed_ms"], 1),
        "process_to_doc_ms": round(doc["elapsed_ms"], 1),
        "doc_in_first": bool(first) and abs(first["elapsed_ms"] - doc["elapsed_ms"]) < 1,
        "launcher_logged": launcher_ev is not None,
        "first_line_ocr": ocr_ok,
        "shot": str(shot) if shot.exists() else None,
        "process_start_ms": round(proc_start["elapsed_ms"], 1) if proc_start else None,
    }


def main():
    ensure_gui_env()
    out.mkdir(parents=True, exist_ok=True)
    widget = start_launcher_widget()
    raw = {}
    try:
        for open_mode in MODES:
            for cache_mode in ("cold", "warm"):
                caches = {k: out / f"mesa-{open_mode}-{k}" for k in bins}
                for rnd in range(ROUNDS):
                    order = list(bins) if rnd % 2 == 0 else list(reversed(bins))
                    for name in order:
                        base = out / open_mode / cache_mode / name / f"round{rnd}"
                        index = out / f"index-{open_mode}-{name}" if cache_mode == "warm" else base / "index"
                        r = launch(
                            bins[name],
                            base,
                            open_mode == "source",
                            caches[name] if cache_mode == "warm" else None,
                            index,
                        )
                        print(f"{open_mode} {cache_mode} round {rnd} {name}: {json.dumps(r)}", flush=True)
                        if rnd:
                            raw.setdefault(f"{open_mode}/{cache_mode}/{name}", []).append(r)
    finally:
        stop_launcher_widget(widget)
    summary = {}
    for k, v in raw.items():
        wall = [x["click_to_doc_wall_ms"] for x in v]
        doc = [x["doc_paint_ms"] for x in v]
        wall.sort()
        doc.sort()
        p90 = lambda xs: xs[min(len(xs) - 1, int(len(xs) * 0.9))]
        summary[k] = {
            "click_to_doc_median_ms": round(statistics.median(wall), 1),
            "click_to_doc_p90_ms": round(p90(wall), 1),
            "doc_paint_median_ms": round(statistics.median(doc), 1),
            "doc_in_first": sum(x["doc_in_first"] for x in v),
            "n": len(v),
            "click_to_doc_ms": [x["click_to_doc_wall_ms"] for x in v],
        }
    print("CLICK_FP_SUMMARY " + json.dumps(summary))


if __name__ == "__main__":
    main()