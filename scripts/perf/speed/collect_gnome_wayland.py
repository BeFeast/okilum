#!/usr/bin/env python3
"""Native Linux GNOME Wayland speed-budget collector (#2094 / #3562 / #3564).

Equivalent controls to ``scripts/perf/speed/collect.py`` +
``scripts/perf/editor/probe.py``, adapted for a live GNOME Wayland session on
real GPU hardware (no Xvfb, no X11):

- Runs an Okilum release binary with isolated ``HOME``, ``XDG_*_HOME``,
  ``OKILUM_STATE_DIR``, vault, and index dir per launch.
- Uses exact pinned ``tiny.md`` (3 KiB) and ``ten-mib.md`` (10 MiB) from
  ``notes.checked()``.
- Interleaved rounds: 1 warmup (round 0) + N measured rounds (default 10).
- Harness isolation for typing latency (#3564):
  * Captures the ``before`` GNOME Shell screenshot *before* compositor
    settlement and a short continuous-typing warmup burst (default ``"abc"`` at
    50 ms cadence), then waits for at least 2 compositor update cycles before
    starting the burst so screenshot GPU readback never overlaps the measured
    keystroke's Vulkan present.
  * Keeps the CPU/compositor in a realistic continuous-typing state rather than
    falling back to an idle sleep under ``powersave``.
  * Enforces a hard isolation guard (``check_harness_isolation``) on every
    measured round: fails as ``NoEvidence`` if ``post_screenshot_gap_ms`` is
    below ``min_post_screenshot_gap_ms`` (default 50 ms) or fewer than
    ``min_settle_frames`` (default 2) compositor updates completed after the
    screenshot.
- Positive controls per round:
  * painted Source content frame of the exact document (``editor_latency_frame``)
  * exactly 1 visible window for ``proc.pid`` in GNOME Shell
  * typing: Clutter virtual keyboard warmup burst + measured ``x`` -> matching
    document and strictly increasing generation, ordered ``CLOCK_MONOTONIC``
    phase stamps (``typing_phases.phases``), GNOME Shell screenshot pixel change
    (checked outside the timed interval), Wayland clipboard
    (``wl-paste --no-newline``) matching ``warmup_keys + "x" + source``.

Supports both single-binary full ``#2094`` collection (default) and
single-session interleaved multi-binary typing comparison via
``--compare label=/path/to/binary`` (repeatable).
"""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import time

SCRIPT_DIR = Path(__file__).resolve().parent
PERF_ROOT = Path(os.environ.get("OKILUM_PERF_ROOT", str(SCRIPT_DIR.parent)))
for _sub in (SCRIPT_DIR, PERF_ROOT / "speed", PERF_ROOT / "editor"):
    if str(_sub) not in sys.path:
        sys.path.insert(0, str(_sub))

import notes  # noqa: E402
import probe  # noqa: E402
import typing_phases  # noqa: E402

LARGE_OPEN_LIMIT_SECONDS = 120
APP_METRICS = ("cold_start_ms", "typing_ms", "open_10mib_ms")
SEARCH_RUNS = 30
SEARCH_NOTES = 10_000

DEFAULT_SETTLE_FRAMES = 2
DEFAULT_MIN_POST_SCREENSHOT_GAP_MS = 50.0
DEFAULT_WARMUP_KEYS = "abc"
DEFAULT_BURST_INTERVAL_MS = 50.0
MEASURED_KEY = "x"
TYPING_BUDGET_MS = 16.0


def clutter_keyval_expr(ch):
    """Return a Clutter keyval JS expression for a single ASCII letter/digit."""
    if not isinstance(ch, str) or len(ch) != 1 or not ch.isalnum() or not ch.isascii():
        raise ValueError(f"unsupported warmup/measured key: {ch!r} (ASCII alphanumeric only)")
    return f"imports.gi.Clutter.KEY_{ch}"


def in_app_ms(edited):
    """In-app typing latency: ``key_received_ns -> presented_ns`` (fallback ``monotonic_ns``)."""
    key = edited.get("key_received_ns")
    pres = edited.get("presented_ns", 0)
    end = edited.get("monotonic_ns")
    if type(key) is not int or key <= 0 or type(end) is not int or end <= 0:
        raise probe.NoEvidence(f"invalid edit frame stamps for in_app_ms: {edited!r}")
    if type(pres) is not int or pres < 0:
        raise probe.NoEvidence(f"invalid presented_ns: {pres!r}")
    endpoint = pres or end
    if endpoint < key:
        raise probe.NoEvidence(f"in_app stamps out of order: key={key} endpoint={endpoint}")
    return (endpoint - key) / 1e6


def check_harness_isolation(
    *,
    before_shot_done_ns,
    sent_ns,
    settle_frames,
    min_post_screenshot_gap_ms=DEFAULT_MIN_POST_SCREENSHOT_GAP_MS,
    min_settle_frames=DEFAULT_SETTLE_FRAMES,
):
    """Verify harness screenshot work cannot overlap the measured keystroke frame.

    Raises ``probe.NoEvidence`` when the gap between ``before_shot_done_ns`` and
    ``sent_ns`` is smaller than ``min_post_screenshot_gap_ms`` or when fewer
    than ``min_settle_frames`` compositor updates completed after the capture.
    """
    if type(before_shot_done_ns) is not int or before_shot_done_ns <= 0:
        raise probe.NoEvidence(f"invalid before_shot_done_ns: {before_shot_done_ns!r}")
    if type(sent_ns) is not int or sent_ns <= 0:
        raise probe.NoEvidence(f"invalid sent_ns: {sent_ns!r}")
    gap_ms = (sent_ns - before_shot_done_ns) / 1e6
    if gap_ms < 0:
        raise probe.NoEvidence(
            f"harness isolation violation: before screenshot ended after sent_ns ({gap_ms:.3f} ms)"
        )
    if settle_frames < min_settle_frames:
        raise probe.NoEvidence(
            f"harness isolation violation: only {settle_frames} compositor settle frames "
            f"after before-screenshot (required >= {min_settle_frames})"
        )
    if gap_ms < min_post_screenshot_gap_ms:
        raise probe.NoEvidence(
            f"harness isolation violation: post-screenshot gap {gap_ms:.3f} ms < "
            f"{min_post_screenshot_gap_ms:.1f} ms (harness screenshot may overlap measured frame)"
        )
    return {
        "ok": True,
        "post_screenshot_gap_ms": round(gap_ms, 3),
        "min_post_screenshot_gap_ms": float(min_post_screenshot_gap_ms),
        "settle_frames": int(settle_frames),
        "min_settle_frames": int(min_settle_frames),
    }


def _edit_frame_after(log_path, min_monotonic_ns, min_generation):
    """Return the first painted edit frame strictly newer than both thresholds."""
    if not log_path.exists():
        return None
    for line in log_path.read_text(errors="replace").splitlines():
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            continue
        if rec.get("phase") != "editor_latency_frame":
            continue
        det = rec.get("details") or {}
        if det.get("purpose") != "edit" or det.get("outcome") != "painted":
            continue
        if det.get("monotonic_ns", 0) <= min_monotonic_ns:
            continue
        if det.get("generation", 0) <= min_generation:
            continue
        return det
    return None


class GnomeSession:
    def __init__(self):
        os.environ.setdefault("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        os.environ.setdefault("WAYLAND_DISPLAY", "wayland-0")
        os.environ.setdefault(
            "DBUS_SESSION_BUS_ADDRESS", f"unix:path=/run/user/{os.getuid()}/bus"
        )
        from gi.repository import Gio, GLib  # noqa: PLC0415

        self._Gio = Gio
        self._GLib = GLib
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)

    def eval_js(self, js):
        res = self.bus.call_sync(
            "org.gnome.Shell",
            "/org/gnome/Shell",
            "org.gnome.Shell",
            "Eval",
            self._GLib.Variant("(s)", (js,)),
            self._GLib.VariantType("(bs)"),
            self._Gio.DBusCallFlags.NONE,
            20000,
            None,
        )
        ok, text = res.unpack()
        if not ok:
            raise probe.NoEvidence(f"GNOME Shell Eval failed: {text or 'unsafe_mode off?'}")
        return json.loads(text) if text else None

    def stage_refresh_hz(self):
        js = """
        (() => {
          const s = global.stage;
          const views = (s && s.peek_stage_views) ? s.peek_stage_views() : [];
          return views.length > 0 && views[0].get_refresh_rate ? views[0].get_refresh_rate() : null;
        })()
        """
        val = self.eval_js(js)
        if isinstance(val, (int, float)) and val > 1.0:
            return float(val)
        return 60.0

    def wait_compositor_frames(self, frames=DEFAULT_SETTLE_FRAMES, timeout_s=2.0):
        """Wait for ``frames`` compositor update cycles spaced by at least one refresh period."""
        if frames <= 0:
            return {"frames": 0, "elapsed_ms": 0.0, "refresh_hz": self.stage_refresh_hz()}
        refresh_hz = self.stage_refresh_hz()
        frame_period_s = 1.0 / max(refresh_hz, 24.0)
        t0 = time.monotonic_ns()
        completed = 0
        try:
            for _ in range(frames):
                iter_start = time.monotonic()
                self.eval_js(
                    """
                    (() => {
                      const s = global.stage;
                      if (global._qaSettleId) {
                        try { s.disconnect(global._qaSettleId); } catch (e) {}
                        global._qaSettleId = 0;
                      }
                      global._qaSettleDone = false;
                      global._qaSettleId = s.connect("after-update", () => {
                        global._qaSettleDone = true;
                        if (global._qaSettleId) {
                          s.disconnect(global._qaSettleId);
                          global._qaSettleId = 0;
                        }
                      });
                      s.queue_redraw();
                      return true;
                    })()
                    """
                )
                wait_end = iter_start + timeout_s
                while time.monotonic() < wait_end:
                    if self.eval_js("(() => !!global._qaSettleDone)()"):
                        completed += 1
                        break
                    time.sleep(0.002)
                else:
                    raise probe.NoEvidence(
                        f"timed out waiting for compositor after-update frame {completed + 1}/{frames}"
                    )
                rem = frame_period_s - (time.monotonic() - iter_start)
                if rem > 0:
                    time.sleep(rem)
        finally:
            try:
                self.eval_js(
                    """
                    (() => {
                      if (global._qaSettleId) {
                        try { global.stage.disconnect(global._qaSettleId); } catch (e) {}
                        global._qaSettleId = 0;
                      }
                      return true;
                    })()
                    """
                )
            except Exception:
                pass
        return {
            "frames": completed,
            "elapsed_ms": round((time.monotonic_ns() - t0) / 1e6, 3),
            "refresh_hz": round(refresh_hz, 3),
        }

    def windows_for_pid(self, pid):
        js = f"""
        (() => global.get_window_actors().map(a => a.meta_window)
          .filter(w => w.get_pid() === {pid} && !w.minimized)
          .map(w => {{
            const r = w.get_frame_rect();
            return {{
              id: w.get_id(), title: w.get_title(), wm_class: w.get_wm_class(),
              pid: w.get_pid(), focused: w.has_focus(),
              rect: [r.x, r.y, r.width, r.height]
            }};
          }}))()
        """
        return self.eval_js(js) or []

    def focus_pid(self, pid):
        js = f"""
        (() => {{
          const w = global.get_window_actors().map(a => a.meta_window)
            .find(w => w.get_pid() === {pid});
          if (!w) return null;
          if (Main.overview.visible) Main.overview.hide();
          Main.activateWindow(w);
          const r = w.get_frame_rect();
          return {{id: w.get_id(), focused: w.has_focus(), rect: [r.x, r.y, r.width, r.height]}};
        }})()
        """
        return self.eval_js(js)

    def send_key(self, keyval_expr, ctrl=False):
        ctrl_press = (
            "d.notify_keyval(t, C.KEY_Control_L, C.KeyState.PRESSED); t += 1000;" if ctrl else ""
        )
        ctrl_rel = (
            "d.notify_keyval(t + 2000, C.KEY_Control_L, C.KeyState.RELEASED);" if ctrl else ""
        )
        js = f"""
        (() => {{
          const C = imports.gi.Clutter, G = imports.gi.GLib;
          if (!global._qaKbd)
            global._qaKbd = global.stage.context.get_backend().get_default_seat()
              .create_virtual_device(C.InputDeviceType.KEYBOARD_DEVICE);
          const d = global._qaKbd;
          let t = G.get_monotonic_time();
          {ctrl_press}
          d.notify_keyval(t, {keyval_expr}, C.KeyState.PRESSED);
          d.notify_keyval(t + 1000, {keyval_expr}, C.KeyState.RELEASED);
          {ctrl_rel}
          return t;
        }})()
        """
        return self.eval_js(js)

    def screenshot_hash(self, out_path):
        out_path = Path(out_path)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        if out_path.exists():
            out_path.unlink()
        res = self.bus.call_sync(
            "org.gnome.Shell.Screenshot",
            "/org/gnome/Shell/Screenshot",
            "org.gnome.Shell.Screenshot",
            "Screenshot",
            self._GLib.Variant("(bbs)", (False, False, str(out_path))),
            self._GLib.VariantType("(bs)"),
            self._Gio.DBusCallFlags.NONE,
            20000,
            None,
        )
        ok, used = res.unpack()
        if not ok or not os.path.isfile(used) or os.path.getsize(used) < 256:
            raise probe.NoEvidence(f"GNOME screenshot failed: ok={ok}, used={used}")
        return hashlib.sha256(Path(used).read_bytes()).hexdigest()


def stats(samples):
    ordered = sorted(samples)
    return {
        "median_ms": round(statistics.median(ordered), 3),
        "p90_ms": round(ordered[math.ceil(0.9 * len(ordered)) - 1], 3),
        "min_ms": round(ordered[0], 3),
        "max_ms": round(ordered[-1], 3),
        "samples_ms": [round(x, 3) for x in samples],
    }


def sha256_file(path):
    h = hashlib.sha256()
    with Path(path).open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _read_text_opt(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def host_telemetry():
    temps = []
    for p in sorted(Path("/sys/class/thermal").glob("thermal_zone*/temp")):
        val = _read_text_opt(p)
        if val and val.isdigit():
            temps.append(round(int(val) / 1000.0, 1))
    cpu_freqs = []
    for p in sorted(Path("/sys/devices/system/cpu").glob("cpu[0-9]*/cpufreq/scaling_cur_freq")):
        val = _read_text_opt(p)
        if val and val.isdigit():
            cpu_freqs.append(round(int(val) / 1000.0, 1))
    gpu_freq = None
    for p in sorted(Path("/sys/class/drm").glob("card*/gt_cur_freq_mhz")):
        val = _read_text_opt(p)
        if val and val.isdigit():
            gpu_freq = int(val)
            break
    return {
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "loadavg": list(os.getloadavg()),
        "governor": _read_text_opt("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        "epp": _read_text_opt("/sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference"),
        "cpu_mhz": cpu_freqs,
        "gpu_mhz": gpu_freq,
        "thermal_c": temps,
    }


def hardware_info():
    cpu = ""
    if Path("/proc/cpuinfo").exists():
        for line in Path("/proc/cpuinfo").read_text(errors="replace").splitlines():
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    os_pretty = ""
    if Path("/etc/os-release").exists():
        for line in Path("/etc/os-release").read_text(errors="replace").splitlines():
            if line.startswith("PRETTY_NAME="):
                os_pretty = line.split("=", 1)[1].strip().strip('"')
                break
    gpu = ""
    try:
        lspci = subprocess.run(["lspci"], capture_output=True, text=True, timeout=5).stdout
        for line in lspci.splitlines():
            if any(k in line.lower() for k in ("vga", "3d", "display")):
                gpu = line.strip()
                break
    except Exception:
        pass
    return {
        "hostname": platform.node(),
        "os": os_pretty or platform.platform(),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cpu": cpu,
        "logical_cpus": os.cpu_count(),
        "gpu": gpu,
        "desktop": os.environ.get("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
        "session_type": "wayland",
    }


def run_once_wayland(
    session,
    binary,
    base,
    name,
    rep,
    deadline,
    *,
    source,
    open_only=False,
    keep_open=True,
    open_limit=20,
    vk_debug=False,
    keep_shots=False,
    settle_frames=DEFAULT_SETTLE_FRAMES,
    min_post_screenshot_gap_ms=DEFAULT_MIN_POST_SCREENSHOT_GAP_MS,
    warmup_keys=DEFAULT_WARMUP_KEYS,
    burst_interval_ms=DEFAULT_BURST_INTERVAL_MS,
    shared_mesa_cache=None,
):
    home = base / "home"
    state = home / "okilum"
    vault = base / "notes"
    state.mkdir(parents=True)
    vault.mkdir()
    (vault / name).write_bytes(source)
    layout = {"note": name, "source": True, "live_preview": False}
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
    log = state / "reader-diagnostic.log"
    env = dict(
        os.environ,
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / "config"),
        XDG_CACHE_HOME=str(home / "cache"),
        XDG_DATA_HOME=str(home / "data"),
        XDG_STATE_HOME=str(home / "state"),
        OKILUM_STATE_DIR=str(state),
        OKILUM_EDITOR_LATENCY_DIAGNOSTICS="1",
        OKILUM_EDITOR_LAYOUT_DIAGNOSTICS="1",
    )
    if shared_mesa_cache is not None:
        env["MESA_SHADER_CACHE_DIR"] = str(shared_mesa_cache)
    env.pop("DISPLAY", None)
    env.pop("APPIMAGE", None)
    env.pop("APPDIR", None)
    bin_root = Path(binary).resolve().parent.parent.parent
    if (bin_root / "usr" / "lib").is_dir():
        extra = f"{bin_root / 'usr/lib'}:{bin_root / 'usr/lib/x86_64-linux-gnu'}"
        env["LD_LIBRARY_PATH"] = (
            f"{extra}:{env['LD_LIBRARY_PATH']}" if env.get("LD_LIBRARY_PATH") else extra
        )
    if vk_debug:
        env["VK_LOADER_DEBUG"] = "info"

    if not open_only:
        subprocess.run(["wl-copy", "--clear"], env=env, capture_output=True, timeout=3)

    load1 = os.getloadavg()[0]
    launch_ns = time.monotonic_ns()
    app_log = (base / "app.log").open("wb")
    proc = subprocess.Popen(
        [str(binary), "--vault", str(vault), "--index-dir", str(base / "index"), "--note", name],
        env=env,
        stdout=app_log,
        stderr=subprocess.STDOUT,
    )
    try:
        opened = probe.wait_for(
            lambda: probe.frame_event(log, "open"),
            proc,
            deadline,
            "source content frame",
            open_limit,
        )
        sample = {"open_first_ms": (opened["monotonic_ns"] - launch_ns) / 1e6}

        def find_one_window():
            wins = session.windows_for_pid(proc.pid)
            return wins[0] if len(wins) == 1 else None

        win = probe.wait_for(find_one_window, proc, deadline, "one visible GNOME window", 10)
        if open_only:
            proof = {
                "scenario": f"source:{name}",
                "rep": rep,
                "load1": load1,
                "launch_ns": launch_ns,
                "opened": opened,
                "bytes": len(source),
                "window": win,
                "boundary": "launch to first painted Source content frame",
            }
            (base / "sample.json").write_text(
                json.dumps({"sample": sample, "evidence": proof}, indent=2)
            )
            return sample, proof

        session.focus_pid(proc.pid)
        time.sleep(0.15)
        session.send_key("imports.gi.Clutter.KEY_Home", ctrl=True)
        time.sleep(0.15)

        # 1. Capture the before-screenshot early, before compositor settlement and
        #    the continuous-typing warmup burst, so screenshot readback never
        #    collides with the measured keystroke's Vulkan present.
        before_png = base / "edit-before.png"
        after_png = base / "edit-after.png"
        before_hash = session.screenshot_hash(before_png)
        before_shot_done_ns = time.monotonic_ns()

        # 2. Wait for compositor frames to finish draining the screenshot readback.
        compositor_settle = session.wait_compositor_frames(settle_frames)

        # 3. Send a short continuous-typing warmup burst at a realistic human
        #    cadence so the CPU/compositor stay warm without an idle sleep.
        prev_gen = opened["generation"]
        warmup_key_events = []
        for ch in warmup_keys:
            key_expr = clutter_keyval_expr(ch)
            w_sent_ns = time.monotonic_ns()
            session.send_key(key_expr, ctrl=False)
            w_edited = probe.wait_for(
                lambda s=w_sent_ns, g=prev_gen: _edit_frame_after(log, s, g),
                proc,
                deadline,
                f"warmup key {ch!r} painted frame",
                10,
            )
            if (
                w_edited["document"] != opened["document"]
                or w_edited["generation"] <= prev_gen
                or w_edited["mutation_ns"] < w_sent_ns
            ):
                raise probe.NoEvidence(
                    f"warmup key {ch!r} frame has a stale or foreign source identity"
                )
            w_phases = typing_phases.phases(w_edited, w_sent_ns)
            prev_gen = w_edited["generation"]
            warmup_key_events.append(
                {
                    "key": ch,
                    "sent_ns": w_sent_ns,
                    "generation": prev_gen,
                    "in_app_ms": round(in_app_ms(w_edited), 3),
                    "typing_ms": round(w_phases["typing_ms"], 3),
                    "frame_ms": round(w_phases["frame"], 3),
                }
            )
            remaining_s = (burst_interval_ms / 1000.0) - ((time.monotonic_ns() - w_sent_ns) / 1e9)
            if remaining_s > 0:
                time.sleep(remaining_s)

        # 4. Inject and time the measured keystroke.
        sent_ns = time.monotonic_ns()
        session.send_key(clutter_keyval_expr(MEASURED_KEY), ctrl=False)
        edited = probe.wait_for(
            lambda: _edit_frame_after(log, sent_ns, prev_gen),
            proc,
            deadline,
            "matching mutation/content frame",
            10,
        )
        if (
            edited["document"] != opened["document"]
            or edited["generation"] <= prev_gen
            or edited["mutation_ns"] < sent_ns
        ):
            raise probe.NoEvidence("edit frame has a stale or foreign source identity")

        # 5. Enforce the post-screenshot isolation check outside the timed span.
        isolation = check_harness_isolation(
            before_shot_done_ns=before_shot_done_ns,
            sent_ns=sent_ns,
            settle_frames=compositor_settle["frames"],
            min_post_screenshot_gap_ms=min_post_screenshot_gap_ms,
            min_settle_frames=settle_frames,
        )

        sample["input_frame_ms"] = (edited["monotonic_ns"] - sent_ns) / 1e6
        sample["in_app_ms"] = in_app_ms(edited)

        pixel_check_ns = time.monotonic_ns()
        if session.screenshot_hash(after_png) == before_hash:
            probe.wait_for(
                lambda: session.screenshot_hash(after_png) != before_hash,
                proc,
                min(deadline, time.monotonic() + 2.5),
                "changed edit pixels after submission",
                2.5,
            )
        pixel_verified_ns = time.monotonic_ns()
        if not keep_shots:
            for p in (before_png, after_png):
                if p.exists():
                    p.unlink()

        session.send_key("imports.gi.Clutter.KEY_a", ctrl=True)
        time.sleep(0.1)
        session.send_key("imports.gi.Clutter.KEY_c", ctrl=True)
        time.sleep(0.2)
        expected = (warmup_keys + MEASURED_KEY).encode("ascii") + source

        def buffer_changed():
            cp = subprocess.run(
                ["wl-paste", "--no-newline"], env=env, capture_output=True, timeout=3
            )
            return cp.returncode == 0 and cp.stdout == expected

        probe.wait_for(
            buffer_changed, proc, deadline, "injected edit in the actual copied buffer", 8
        )
        proof = {
            "scenario": f"source:{name}",
            "rep": rep,
            "load1": load1,
            "launch_ns": launch_ns,
            "opened": opened,
            "edited": edited,
            "window": win,
            "pixels_changed": True,
            "buffer_verified": True,
            "binary_kind": "release-binary",
            "input": (
                f"{warmup_keys!r} warmup burst ({burst_interval_ms:g} ms) + "
                f"{MEASURED_KEY!r} at BOF via Clutter virtual keyboard"
                if warmup_keys
                else f"{MEASURED_KEY!r} at BOF via Clutter virtual keyboard"
            ),
            "sent_ns": sent_ns,
            "before_shot_done_ns": before_shot_done_ns,
            "post_screenshot_gap_ms": isolation["post_screenshot_gap_ms"],
            "compositor_settle": compositor_settle,
            "warmup_keys": warmup_keys,
            "burst_interval_ms": burst_interval_ms,
            "warmup_key_events": warmup_key_events,
            "harness_isolation": isolation,
            "in_app_ms": round(sample["in_app_ms"], 3),
            "edit_pixel_check_ns": pixel_check_ns,
            "edit_pixel_verified_ns": pixel_verified_ns,
        }
        (base / "sample.json").write_text(
            json.dumps({"sample": sample, "evidence": proof}, indent=2)
        )
        return sample, proof
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=3)
        app_log.close()
        if log.exists():
            shutil.copy2(log, base / "reader-diagnostic.log")
        shutil.rmtree(home, ignore_errors=True)
        shutil.rmtree(vault, ignore_errors=True)
        shutil.rmtree(base / "index", ignore_errors=True)


def search_metric(report):
    if (
        report.get("schema") != 1
        or report.get("notes") != SEARCH_NOTES
        or report.get("runs") != SEARCH_RUNS
        or not report.get("queries")
    ):
        raise ValueError("search report lacks the 10,000-note, 30-run probe")
    queries = {}
    for row in report["queries"]:
        samples = row.get("samples_ms", [])
        if len(samples) != SEARCH_RUNS or not all(
            type(x) in (int, float) and 0 <= x < math.inf for x in samples
        ):
            raise ValueError(f"search query {row.get('query')!r} has invalid samples")
        queries[row["query"]] = dict(stats(samples), first_ms=row["first_ms"], hits=row["hits"])
    worst = max(queries, key=lambda q: queries[q]["median_ms"])
    return {
        "median_ms": queries[worst]["median_ms"],
        "p90_ms": queries[worst]["p90_ms"],
        "slowest_query": worst,
        "queries": queries,
        "index": {k: report[k] for k in ("scan_ms", "build_ms", "open_ms", "source_bytes")},
    }


def _parse_compare_spec(spec):
    if "=" not in spec:
        raise ValueError(f"invalid --compare spec {spec!r}; expected LABEL=/path/to/binary")
    label, raw_path = spec.split("=", 1)
    label = label.strip()
    if not label:
        raise ValueError(f"empty label in --compare spec {spec!r}")
    path = Path(raw_path).expanduser().resolve(strict=True)
    return label, path


def run_compare_mode(args, out, session, files):
    """Run 1 warmup + N interleaved typing rounds across multiple binaries in one session."""
    candidates = [_parse_compare_spec(s) for s in args.compare]
    labels = [lbl for lbl, _ in candidates]
    if len(set(labels)) != len(labels):
        raise SystemExit(f"duplicate --compare labels: {labels}")

    shared_mesa = None
    if args.shared_mesa_cache:
        shared_mesa = out / "shared-mesa-cache"
        shared_mesa.mkdir(parents=True, exist_ok=True)

    summary = {
        "schema": 1,
        "mode": "compare-typing",
        "platform": "linux-gnome-wayland",
        "host": hardware_info(),
        "telemetry_before": host_telemetry(),
        "rounds": {"warmup": 1, "measured": args.measured_rounds},
        "harness_config": {
            "settle_frames": args.settle_frames,
            "min_post_screenshot_gap_ms": args.min_post_screenshot_gap_ms,
            "warmup_keys": args.warmup_keys,
            "burst_interval_ms": args.burst_interval_ms,
            "shared_mesa_cache": bool(args.shared_mesa_cache),
        },
        "candidates": {
            lbl: {"path": str(path), "sha256": sha256_file(path)} for lbl, path in candidates
        },
        "results": {},
        "rounds_detail": [],
    }
    per_label = {lbl: [] for lbl in labels}
    started = time.monotonic()
    deadline = started + 1800
    total_rounds = args.measured_rounds + 1
    try:
        for rnd in range(total_rounds):
            order = candidates[rnd % len(candidates) :] + candidates[: rnd % len(candidates)]
            round_rec = {"round": rnd, "warmup": rnd == 0, "order": [lbl for lbl, _ in order], "runs": {}}
            for lbl, bin_path in order:
                sample, proof = run_once_wayland(
                    session,
                    bin_path,
                    out / f"round{rnd}" / lbl,
                    notes.SMALL,
                    rnd,
                    deadline,
                    source=files[notes.SMALL],
                    open_only=False,
                    keep_open=True,
                    open_limit=30 if rnd == 0 else 20,
                    settle_frames=args.settle_frames,
                    min_post_screenshot_gap_ms=args.min_post_screenshot_gap_ms,
                    warmup_keys=args.warmup_keys,
                    burst_interval_ms=args.burst_interval_ms,
                    shared_mesa_cache=shared_mesa,
                )
                phase_split = typing_phases.phases(proof["edited"], proof["sent_ns"])
                run_rec = {
                    "open_first_ms": round(sample["open_first_ms"], 3),
                    "in_app_ms": round(sample["in_app_ms"], 3),
                    "typing_ms": round(phase_split["typing_ms"], 3),
                    "post_frame_ms": round(sample["input_frame_ms"], 3),
                    "phases": {k: round(v, 3) for k, v in phase_split.items()},
                    "post_screenshot_gap_ms": proof["post_screenshot_gap_ms"],
                    "compositor_settle": proof["compositor_settle"],
                    "warmup_key_events": proof["warmup_key_events"],
                    "harness_isolation": proof["harness_isolation"],
                    "pixels_changed": proof["pixels_changed"],
                    "buffer_verified": proof["buffer_verified"],
                }
                round_rec["runs"][lbl] = run_rec
                print(
                    f"round {rnd}{' warmup' if rnd == 0 else ''} [{lbl}]: "
                    f"in_app={run_rec['in_app_ms']:.3f}ms "
                    f"typing={run_rec['typing_ms']:.3f}ms "
                    f"(inj={run_rec['phases']['inject']:.2f} "
                    f"app={run_rec['phases']['apply']:.2f} "
                    f"tick={run_rec['phases']['tick']:.2f} "
                    f"frm={run_rec['phases']['frame']:.2f}) "
                    f"gap={run_rec['post_screenshot_gap_ms']:.1f}ms",
                    flush=True,
                )
                if rnd > 0:
                    per_label[lbl].append(run_rec)
            summary["rounds_detail"].append(round_rec)

        for lbl in labels:
            rows = per_label[lbl]
            in_app_s = stats([r["in_app_ms"] for r in rows])
            typing_s = stats([r["typing_ms"] for r in rows])
            summary["results"][lbl] = {
                "rounds": len(rows),
                "in_app_ms": in_app_s,
                "typing_ms": typing_s,
                "post_frame_ms": stats([r["post_frame_ms"] for r in rows]),
                "open_first_ms": stats([r["open_first_ms"] for r in rows]),
                "phases": {
                    p: stats([r["phases"][p] for r in rows]) for p in typing_phases.PHASES
                },
                "post_screenshot_gap_ms": {
                    "min_ms": min(r["post_screenshot_gap_ms"] for r in rows),
                    "max_ms": max(r["post_screenshot_gap_ms"] for r in rows),
                },
                "budget_16ms_p90_typing_met": typing_s["p90_ms"] < TYPING_BUDGET_MS,
                "budget_16ms_p90_in_app_met": in_app_s["p90_ms"] < TYPING_BUDGET_MS,
            }
    finally:
        summary["telemetry_after"] = host_telemetry()
        summary["duration_seconds"] = round(time.monotonic() - started, 3)
        (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(
        json.dumps(
            {
                lbl: {
                    "in_app_med_p90": [r["in_app_ms"]["median_ms"], r["in_app_ms"]["p90_ms"]],
                    "typing_med_p90": [r["typing_ms"]["median_ms"], r["typing_ms"]["p90_ms"]],
                    "budget_16ms_p90_typing_met": r["budget_16ms_p90_typing_met"],
                }
                for lbl, r in summary["results"].items()
            },
            indent=2,
        )
    )


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("binary", type=Path, nargs="?")
    parser.add_argument("outdir", type=Path)
    parser.add_argument("--source-commit", default="")
    parser.add_argument("--build-number", default="")
    parser.add_argument("--measured-rounds", type=int, default=10)
    parser.add_argument("--search-report", type=Path)
    parser.add_argument(
        "--compare",
        action="append",
        default=[],
        metavar="LABEL=PATH",
        help="interleaved typing comparison mode across multiple binaries",
    )
    parser.add_argument(
        "--settle-frames",
        type=int,
        default=DEFAULT_SETTLE_FRAMES,
        help=f"compositor frames to wait after before-screenshot (default {DEFAULT_SETTLE_FRAMES})",
    )
    parser.add_argument(
        "--min-post-screenshot-gap-ms",
        type=float,
        default=DEFAULT_MIN_POST_SCREENSHOT_GAP_MS,
        help=(
            "minimum ms required between before-screenshot completion and sent_ns "
            f"(default {DEFAULT_MIN_POST_SCREENSHOT_GAP_MS:g})"
        ),
    )
    parser.add_argument(
        "--warmup-keys",
        default=DEFAULT_WARMUP_KEYS,
        help=f"preceding continuous-typing burst keys before measured key (default {DEFAULT_WARMUP_KEYS!r})",
    )
    parser.add_argument(
        "--burst-interval-ms",
        type=float,
        default=DEFAULT_BURST_INTERVAL_MS,
        help=f"target ms between warmup burst keys (default {DEFAULT_BURST_INTERVAL_MS:g})",
    )
    parser.add_argument(
        "--shared-mesa-cache",
        action="store_true",
        help="share MESA_SHADER_CACHE_DIR across launches in compare mode",
    )
    args = parser.parse_args(argv)

    out = args.outdir.resolve()
    if out.exists():
        raise SystemExit(f"output already exists: {out}")
    out.mkdir(parents=True)

    session = GnomeSession()
    files = notes.checked()

    if args.compare:
        run_compare_mode(args, out, session, files)
        return

    if args.binary is None:
        raise SystemExit("binary path is required unless --compare is used")
    if not args.source_commit:
        raise SystemExit("--source-commit is required in single-binary mode")

    binary = args.binary.expanduser()
    if not binary.exists():
        raise SystemExit(f"binary not found: {binary}")

    total_rounds = args.measured_rounds + 1  # round 0 is warmup
    build_info_text = subprocess.run(
        [str(binary), "--build-info"], capture_output=True, text=True, timeout=15
    ).stdout.strip()
    real_bin = binary.resolve()

    summary = {
        "schema": 1,
        "source_commit": args.source_commit,
        "build_number": args.build_number,
        "build_info": build_info_text,
        "binary": {
            "path": str(binary),
            "resolved_path": str(real_bin),
            "sha256": sha256_file(real_bin),
        },
        "host": hardware_info(),
        "telemetry_before": host_telemetry(),
        "platform": "linux-gnome-wayland",
        "boundary": (
            "native Linux GNOME Wayland post-present for typing_ms "
            "(presented_ns, fallback monotonic_ns) after compositor settlement and "
            "continuous-typing warmup burst, post-frame for cold_start/open "
            "(no GPU completion or scanout)"
        ),
        "harness_config": {
            "settle_frames": args.settle_frames,
            "min_post_screenshot_gap_ms": args.min_post_screenshot_gap_ms,
            "warmup_keys": args.warmup_keys,
            "burst_interval_ms": args.burst_interval_ms,
        },
        "rounds": {"warmup": 1, "measured": args.measured_rounds},
        "metrics": {},
        "evidence": [],
        "errors": {},
    }

    started = time.monotonic()
    deadline = started + 1800
    raw = {
        "cold_start_ms": [],
        "typing_ms": [],
        "typing_in_app_ms": [],
        "typing_post_frame_ms": [],
        "open_10mib_ms": [],
        "open_10mib_absolute_ms": [],
    }
    phase_rows = []
    gap_rows = []
    evidence, errors = [], {}

    try:
        for rnd in range(total_rounds):
            tiny = big = tiny_proof = typing_sample = phase_split = None
            if "tiny" not in errors:
                try:
                    tiny, tiny_proof = run_once_wayland(
                        session,
                        binary,
                        out / "tiny" / f"round{rnd}",
                        notes.SMALL,
                        rnd,
                        deadline,
                        source=files[notes.SMALL],
                        open_only=False,
                        keep_open=True,
                        open_limit=30 if rnd == 0 else 20,
                        vk_debug=(rnd == 0),
                        keep_shots=(rnd == 1),
                        settle_frames=args.settle_frames,
                        min_post_screenshot_gap_ms=args.min_post_screenshot_gap_ms,
                        warmup_keys=args.warmup_keys,
                        burst_interval_ms=args.burst_interval_ms,
                    )
                    evidence.append(tiny_proof)
                except (probe.NoEvidence, OSError, ValueError, KeyError) as error:
                    errors["tiny"] = f"round {rnd}: {error}"
                else:
                    if "typing" not in errors:
                        try:
                            phase_split = typing_phases.phases(
                                tiny_proof["edited"], tiny_proof["sent_ns"]
                            )
                            typing_sample = phase_split["typing_ms"]
                        except (probe.NoEvidence, ValueError, KeyError, TypeError) as error:
                            errors["typing"] = f"round {rnd}: {error}"
            if "large" not in errors:
                try:
                    big, big_proof = run_once_wayland(
                        session,
                        binary,
                        out / "ten-mib" / f"round{rnd}",
                        notes.LARGE,
                        rnd,
                        deadline,
                        source=files[notes.LARGE],
                        open_only=True,
                        open_limit=LARGE_OPEN_LIMIT_SECONDS,
                    )
                    evidence.append(big_proof)
                except (probe.NoEvidence, OSError, ValueError, KeyError) as error:
                    errors["large"] = f"round {rnd}: {error}"
            print(
                f"round {rnd}{' warmup' if rnd == 0 else ''}: "
                f"cold={tiny['open_first_ms'] if tiny else None} "
                f"typing={typing_sample} "
                f"in_app={tiny['in_app_ms'] if tiny else None} "
                f"ten-mib={big['open_first_ms'] if big else None} "
                f"delta={(big['open_first_ms'] - tiny['open_first_ms']) if (tiny and big) else None}",
                flush=True,
            )
            if rnd == 0:
                continue
            if tiny:
                raw["cold_start_ms"].append(tiny["open_first_ms"])
                if typing_sample is not None:
                    raw["typing_ms"].append(typing_sample)
                    raw["typing_in_app_ms"].append(tiny["in_app_ms"])
                    raw["typing_post_frame_ms"].append(tiny["input_frame_ms"])
                    phase_rows.append(phase_split)
                    gap_rows.append(tiny_proof["post_screenshot_gap_ms"])
            if tiny and big:
                raw["open_10mib_absolute_ms"].append(big["open_first_ms"])
                raw["open_10mib_ms"].append(big["open_first_ms"] - tiny["open_first_ms"])

        reasons = {
            "cold_start_ms": errors.get("tiny"),
            "typing_ms": errors.get("tiny") or errors.get("typing"),
            "open_10mib_ms": errors.get("tiny") or errors.get("large"),
        }
        for name in APP_METRICS:
            if reasons[name] or len(raw[name]) != args.measured_rounds:
                summary["metrics"][name] = {
                    "status": "no_evidence",
                    "reason": reasons[name] or "missing rounds",
                }
            else:
                summary["metrics"][name] = dict(stats(raw[name]), status="measured")
        if summary["metrics"]["typing_ms"]["status"] == "measured":
            summary["metrics"]["typing_ms"]["in_app"] = stats(raw["typing_in_app_ms"])
            summary["metrics"]["typing_ms"]["post_frame"] = stats(raw["typing_post_frame_ms"])
            summary["metrics"]["typing_ms"]["phases"] = {
                "median_ms": {
                    p: round(statistics.median(r[p] for r in phase_rows), 3)
                    for p in typing_phases.PHASES
                },
                "rounds": phase_rows,
            }
            summary["metrics"]["typing_ms"]["harness_isolation"] = {
                "min_post_screenshot_gap_ms": args.min_post_screenshot_gap_ms,
                "observed_min_gap_ms": round(min(gap_rows), 3),
                "observed_max_gap_ms": round(max(gap_rows), 3),
                "settle_frames": args.settle_frames,
                "warmup_keys": args.warmup_keys,
                "burst_interval_ms": args.burst_interval_ms,
                "all_rounds_isolated": True,
            }
        if summary["metrics"]["open_10mib_ms"]["status"] == "measured":
            summary["metrics"]["open_10mib_ms"]["absolute"] = stats(
                raw["open_10mib_absolute_ms"]
            )
        summary["evidence"] = evidence
        summary["errors"] = errors
        if args.search_report and args.search_report.exists():
            try:
                summary["metrics"]["search_10k_ms"] = dict(
                    search_metric(json.loads(args.search_report.read_text())), status="measured"
                )
            except (OSError, ValueError, KeyError, TypeError) as error:
                summary["metrics"]["search_10k_ms"] = {
                    "status": "no_evidence",
                    "reason": str(error),
                }
        else:
            summary["metrics"]["search_10k_ms"] = {
                "status": "no_evidence",
                "reason": "not yet attached",
            }
    finally:
        summary["telemetry_after"] = host_telemetry()
        summary["duration_seconds"] = round(time.monotonic() - started, 3)
        (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(
        json.dumps(
            {
                k: {f: v.get(f) for f in ("status", "median_ms", "p90_ms")}
                for k, v in summary["metrics"].items()
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
