#!/usr/bin/env python3
"""#3563: desktop click → first painted document frame (Read), isolated fixture.

Flow: xdotool clicks the launcher control → Tk writes launch request with
click_wall_ms → harness spawns Okilum with that stamp (no separate launch path).

Metrics (ms):
  doc_paint_ms              app diagnostic: process_start → document_first_paint;
  click_to_log_paint_wall   wall: click → log line first observed;
  visual_capture_wall       wall: click → grim at paint detection (upper bound);
  first_line_ocr            visible heading in the paint-time screenshot.

Usage: click_paint.py [--launcher hypr] NAME BIN [NAME BIN ...] OUT
"""
from __future__ import annotations

import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

_REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(_REPO / "scripts" / "perf" / "editor"))
sys.path.insert(0, str(_REPO / "scripts" / "perf" / "speed"))
import notes  # noqa: E402

from vault_fixtures import write_areas, write_reader_ui, write_tiny  # noqa: E402

args = sys.argv[1:]
launcher = "direct"
if args[:2] == ["--launcher", "hypr"]:
    launcher, args = "hypr", args[2:]
ROUNDS = int(os.environ.get("AB_ROUNDS", "7"))
MODES = os.environ.get("AB_MODES", "read").split(",")
FIXTURE = os.environ.get("AB_FIXTURE", "tiny")
out = Path(args[-1])
bins = dict(zip(args[0:-1:2], map(Path, args[1:-1:2])))
source_bytes = notes.checked()[notes.SMALL]

REAL_VAULT, REAL_NOTE = os.environ.get("AB_VAULT"), os.environ.get("AB_NOTE")
LAUNCHER_REQ = out / "launcher.req"
LAUNCHER_STOP = out / "launcher.stop"
_ENV_KEYS = (
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "OKILUM_STATE_DIR",
    "MESA_SHADER_CACHE_DIR",
    "OKILUM_LAUNCHER_CLICK_WALL_MS",
)


def rows(log: Path):
    result = []
    if log.exists():
        for line in log.read_text(errors="replace").splitlines():
            try:
                result.append(json.loads(line))
            except ValueError:
                pass
    return result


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


def launcher_geometry() -> tuple[int, int, int, int]:
    wid = _xdotool("search", "--name", "okilum-3563-launcher").strip().split("\n")[0]
    geom = {}
    for line in _xdotool("getwindowgeometry", "--shell", wid).splitlines():
        key, _, value = line.partition("=")
        geom[key] = int(value)
    return geom["X"], geom["Y"], geom["WIDTH"], geom["HEIGHT"]


def click_launcher_button() -> None:
    x, y, w, h = launcher_geometry()
    _xdotool("mousemove", str(x + w // 2), str(y + h // 2))
    _xdotool("click", "--delay", "0", "1")


def click_negative_control(x: int, y: int) -> None:
    _xdotool("mousemove", str(x), str(y))
    _xdotool("click", "--delay", "0", "1")


def wait_launch_request(timeout_s: float = 3.0) -> float:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if LAUNCHER_REQ.is_file():
            try:
                data = json.loads(LAUNCHER_REQ.read_text(encoding="utf-8"))
            except ValueError:
                # Tk is still writing the request.
                time.sleep(0.001)
                continue
            return float(data["click_wall_ms"])
        time.sleep(0.005)
    raise RuntimeError("launcher click did not write launch request")


def start_launcher_widget():
    ensure_gui_env()
    LAUNCHER_STOP.unlink(missing_ok=True)
    LAUNCHER_REQ.unlink(missing_ok=True)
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


def stop_launcher_widget(proc):
    LAUNCHER_STOP.touch()
    try:
        proc.wait(3)
    except subprocess.TimeoutExpired:
        proc.kill()


def ocr_needle(png: Path, needle: str) -> bool:
    text = subprocess.run(
        ["tesseract", str(png), "stdout", "-l", "eng", "--psm", "6"],
        capture_output=True,
        text=True,
        timeout=30,
    ).stdout
    return needle[:24] in text.replace("\n", " ")


def hypr_exec(env: dict[str, str], argv: list[str]) -> None:
    envs = " ".join(f"{k}={v}" for k, v in env.items() if k in _ENV_KEYS)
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


def window_for_index(index: Path):
    marker = f"--index-dir {index} "
    pids = set(
        subprocess.run(
            ["pgrep", "-f", "--", marker], capture_output=True, text=True, timeout=5
        ).stdout.split()
    )
    clients = json.loads(
        subprocess.run(["hyprctl", "clients", "-j"], capture_output=True, text=True, timeout=5).stdout
    )
    ours = [c for c in clients if str(c.get("pid")) in pids]
    if len(ours) != 1:
        return None, ours
    if ours[0]["workspace"]["id"] != 9:
        raise SystemExit(f"STOP: window workspace {[(c['workspace'], c.get('pid')) for c in ours]}")
    return ours[0], ours


def capture_app_window(index: Path, path: Path) -> bool:
    marker = f"--index-dir {index} "
    pids = [
        p
        for p in subprocess.run(
            ["pgrep", "-f", "--", marker], capture_output=True, text=True, timeout=5
        ).stdout.split()
        if p
    ]
    if len(pids) != 1:
        return False
    wids = [w for w in _xdotool("search", "--pid", pids[0], check=False).strip().split() if w]
    if not wids:
        return False
    wid = wids[0]
    geom = {}
    for line in _xdotool("getwindowgeometry", "--shell", wid).splitlines():
        key, _, value = line.partition("=")
        geom[key] = int(value)
    width, height = geom.get("WIDTH", 0), geom.get("HEIGHT", 0)
    if width < 400 or height < 300 or width > 1800:
        return False
    region = f"{geom['X']},{geom['Y']} {width}x{height}"
    done = subprocess.run(["grim", "-g", region, str(path)], capture_output=True, timeout=10)
    return done.returncode == 0 and path.is_file()


def kill_index(index: Path) -> None:
    subprocess.run(["pkill", "-f", "--", f"--index-dir {index} "], timeout=5)
    gone = time.monotonic() + 10
    while (
        time.monotonic() < gone
        and subprocess.run(["pgrep", "-f", "--", f"--index-dir {index} "], capture_output=True).returncode == 0
    ):
        time.sleep(0.1)


def prepare_vault(base: Path, source_mode: bool) -> tuple[Path, str, str, bool]:
    home = base / "home"
    state = home / "okilum"
    areas = FIXTURE == "areas" and not REAL_VAULT
    if REAL_VAULT:
        vault, note = Path(REAL_VAULT), str(REAL_NOTE)
        needle = os.environ.get("AB_OCR_NEEDLE", "")
        write_reader_ui(state, vault, note, areas=False, source_mode=source_mode)
        return vault, note, needle, False
    vault = base / "notes"
    if areas:
        note, needle = write_areas(vault)
        write_reader_ui(state, vault, note, areas=True, source_mode=source_mode)
    else:
        note = write_tiny(vault, source_bytes, notes.SMALL)
        needle = source_bytes.split(b"\n", 1)[0].decode("ascii", "replace").lstrip("# ").strip()[:32]
        write_reader_ui(state, vault, note, areas=False, source_mode=source_mode)
    return vault, note, needle, areas


def negative_control(index: Path) -> dict:
    LAUNCHER_REQ.unlink(missing_ok=True)
    nx, ny = 12, 12
    click_negative_control(nx, ny)
    time.sleep(1.0)
    req_written = LAUNCHER_REQ.is_file()
    launched = (
        subprocess.run(["pgrep", "-f", "--", f"--index-dir {index} "], capture_output=True).returncode == 0
    )
    return {"negative_click": {"request_written": req_written, "process_launched": launched, "at": [nx, ny]}}


def launch(binary: Path, base: Path, source_mode: bool, mesa_cache: Path | None, index: Path, needle: str):
    ensure_gui_env()
    vault, note, _, _ = prepare_vault(base, source_mode)
    home = base / "home"
    state = home / "okilum"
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
    marker_keep = (out / f"marker-{Path(mesa_cache).name}") if mesa_cache else None
    marker_live = state / "cache" / "okilum" / "gpu-pipelines"
    if marker_keep and marker_keep.is_dir():
        shutil.copytree(marker_keep, marker_live, dirs_exist_ok=True)
    log = state / "reader-diagnostic.log"
    shot = base / "document-at-paint.png"
    shot_late = base / "document-late.png"
    LAUNCHER_REQ.unlink(missing_ok=True)

    click_launcher_button()
    click_wall_ms = wait_launch_request()
    env["OKILUM_LAUNCHER_CLICK_WALL_MS"] = str(click_wall_ms)
    spawn_wall_ms = time.time() * 1000
    if launcher == "hypr":
        hypr_exec(env, argv)
    else:
        proc = subprocess.Popen(argv, env=env, stdout=(base / "app.log").open("wb"), stderr=subprocess.STDOUT)
    found = None
    t0 = time.monotonic()
    geo_at_paint = None
    while time.monotonic() - t0 < 30:
        if launcher == "direct" and proc.poll() is not None:
            raise RuntimeError(f"app exited {proc.returncode}")
        evs = rows(log)
        doc = next((r for r in evs if r.get("phase") == "document_first_paint"), None)
        if doc:
            seen_wall = time.time() * 1000
            if capture_app_window(index, shot):
                geo_at_paint = True
            found = (seen_wall - click_wall_ms, seen_wall, evs, doc, spawn_wall_ms - click_wall_ms)
            break
        time.sleep(0.005)
    if not found:
        kill_index(index)
        raise RuntimeError(f"no document_first_paint within 30 s: {base}")
    click_to_log_paint, paint_seen_wall, evs, doc, click_to_spawn = found
    get = lambda name: next((r for r in evs if r.get("phase") == name), None)
    first = get("reader_first_paint")
    launcher_ev = get("launcher_click")
    proc_start = get("process_start")
    if FIXTURE == "tiny" and not REAL_VAULT and (doc.get("details") or {}).get("notes") != 1:
        raise RuntimeError(f"unexpected document event {doc}")
    if not shot.is_file():
        capture_app_window(index, shot)
    visual_capture_wall = paint_seen_wall - click_wall_ms
    ocr_ok = ocr_needle(shot, needle) if shot.is_file() else False
    kill_index(index)
    if marker_keep and marker_live.is_dir():
        shutil.copytree(marker_live, marker_keep, dirs_exist_ok=True)
    time.sleep(0.35)
    capture_app_window(index, shot_late)
    ocr_late = ocr_needle(shot_late, needle) if shot_late.is_file() else None
    return {
        "click_to_spawn_wall_ms": round(click_to_spawn, 1),
        "click_to_log_paint_wall_ms": round(click_to_log_paint, 1),
        "visual_capture_wall_ms": round(visual_capture_wall, 1),
        "doc_paint_ms": round(doc["elapsed_ms"], 1),
        "doc_in_first": bool(first) and abs(first["elapsed_ms"] - doc["elapsed_ms"]) < 1,
        "launcher_logged": launcher_ev is not None,
        "first_line_ocr": ocr_ok,
        "first_line_ocr_late": ocr_late,
        "shot_at_paint": str(shot) if shot.exists() else None,
        "shot_late": str(shot_late) if shot_late.exists() else None,
        "process_start_ms": round(proc_start["elapsed_ms"], 1) if proc_start else None,
        "fixture": FIXTURE,
    }


def main():
    ensure_gui_env()
    out.mkdir(parents=True, exist_ok=True)
    meta = {
        "fixture": FIXTURE,
        "modes": MODES,
        "rounds": ROUNDS,
        "bins": {k: str(v) for k, v in bins.items()},
        "base_head": os.environ.get("AB_BASE_HEAD", ""),
        "opt_head": os.environ.get("AB_OPT_HEAD", ""),
    }
    (out / "meta.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    widget = start_launcher_widget()
    raw = {}
    neg = negative_control(out / "unused-negative-index-marker")
    print(f"negative_control {json.dumps(neg)}", flush=True)
    if neg["negative_click"]["request_written"] or neg["negative_click"]["process_launched"]:
        stop_launcher_widget(widget)
        raise SystemExit("negative click control failed")
    try:
        for open_mode in MODES:
            for cache_mode in ("cold", "warm"):
                caches = {k: out / f"mesa-{open_mode}-{k}" for k in bins}
                for rnd in range(ROUNDS):
                    order = list(bins) if rnd % 2 == 0 else list(reversed(bins))
                    for name in order:
                        base = out / open_mode / cache_mode / name / f"round{rnd}"
                        index = out / f"index-{FIXTURE}-{open_mode}-{name}" if cache_mode == "warm" else base / "index"
                        _, _, needle, _ = prepare_vault(base, open_mode == "source")
                        r = launch(
                            bins[name],
                            base,
                            open_mode == "source",
                            caches[name] if cache_mode == "warm" else None,
                            index,
                            needle,
                        )
                        print(f"{open_mode} {cache_mode} round {rnd} {name}: {json.dumps(r)}", flush=True)
                        if rnd:
                            key = f"{FIXTURE}/{open_mode}/{cache_mode}/{name}"
                            raw.setdefault(key, []).append(r)
    finally:
        stop_launcher_widget(widget)
    summary = {}
    for k, v in raw.items():
        log_wall = [x["click_to_log_paint_wall_ms"] for x in v]
        visual = [x["visual_capture_wall_ms"] for x in v]
        doc = [x["doc_paint_ms"] for x in v]
        log_wall.sort()
        visual.sort()
        doc.sort()
        p90 = lambda xs: xs[min(len(xs) - 1, int(len(xs) * 0.9))]
        summary[k] = {
            "click_to_log_paint_median_ms": round(statistics.median(log_wall), 1),
            "click_to_log_paint_p90_ms": round(p90(log_wall), 1),
            "visual_capture_median_ms": round(statistics.median(visual), 1),
            "visual_capture_p90_ms": round(p90(visual), 1),
            "doc_paint_median_ms": round(statistics.median(doc), 1),
            "ocr_at_paint": sum(1 for x in v if x["first_line_ocr"]),
            "doc_in_first": sum(x["doc_in_first"] for x in v),
            "n": len(v),
            "click_to_log_paint_ms": log_wall,
            "visual_capture_ms": visual,
        }
    print("CLICK_FP_SUMMARY " + json.dumps(summary))


if __name__ == "__main__":
    main()