#!/usr/bin/env python3
"""Floating launcher button on Hyprland workspace 9 for #3563 click measurements.

Writes a one-line JSON request per click to REQUEST_PATH, then exits when
STOP_PATH exists. The parent harness reads click_wall_ms and spawns Okilum.
"""
import json
import os
import time
import tkinter as tk
from pathlib import Path

def launch(_event=None):
    request = Path(os.environ["OKILUM_3563_LAUNCH_REQUEST"])
    request.parent.mkdir(parents=True, exist_ok=True)
    request.write_text(json.dumps({"click_wall_ms": round(time.time() * 1000, 3)}) + "\n")


def poll_stop(root: tk.Tk, stop: Path):
    if stop.exists():
        root.destroy()
        return
    root.after(50, lambda: poll_stop(root, stop))


def main():
    stop = Path(os.environ.get("OKILUM_3563_LAUNCH_STOP", ""))
    root = tk.Tk()
    root.title("okilum-3563-launcher")
    root.geometry("220x48+80+80")
    root.attributes("-topmost", True)
    btn = tk.Button(root, text="Open Okilum", command=launch, font=("Sans", 14))
    btn.pack(expand=True, fill="both")
    if stop:
        poll_stop(root, stop)
    root.mainloop()


if __name__ == "__main__":
    from pathlib import Path

    main()