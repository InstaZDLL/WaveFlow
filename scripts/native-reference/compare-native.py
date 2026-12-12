#!/usr/bin/env python3
"""Capture the GPUI experiment at known Studio states and compare it to Tauri.

Requires python-xlib, Pillow, ImageMagick, and an X server (Xvfb works).
For non-default scales the script checks the physical size and captures the
result, but only makes a pixel comparison when reference dimensions match.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import time

from PIL import Image, ImageChops, ImageOps, ImageStat
from Xlib import display

import runpy

FIND = runpy.run_path(str(Path(__file__).with_name("shot-x11.py")))["find"]
STATES = (
    "idle-home", "idle-albums", "home", "home-scroll", "albums", "tracks",
    "artists", "genres", "years", "folders", "liked", "album", "albums-queue",
    "home-lyrics", "light-home", "light-albums", "light-tracks",
)

EXTRA_STATES = ("settings", "immersive", "immersive-queue", "mini-player", "web-radio", "release-radar", "extensions", "playlist")

def capture(args, state, output):
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("WAYLAND_SOCKET", None)
    env["GPUI_X11_SCALE_FACTOR"] = str(args.scale)
    with output.with_suffix(".log").open("w") as log:
        app = subprocess.Popen(
            [args.bin.resolve(), "--library", args.library.resolve(), "--reference", state],
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        try:
            server = display.Display()
            deadline = time.monotonic() + 20
            window = None
            mini = state == "mini-player"
            window_class = "waveflow-native-mini" if mini else "waveflow-native"
            title = "WaveFlow Mini Player" if mini else "WaveFlow"
            while time.monotonic() < deadline and app.poll() is None:
                window = FIND(server, window_class, title, pid=app.pid)
                if window:
                    break
                time.sleep(0.1)
            if not window:
                raise RuntimeError(f"no WaveFlow window for {state}; see {log.name}")
            logical_size = (280, 380) if mini else (1440, 900)
            want = tuple(round(dimension * args.scale) for dimension in logical_size)
            window.configure(width=want[0], height=want[1])
            server.sync()
            root = server.screen().root
            pointer = root.query_pointer()
            root.warp_pointer(0, 0)
            server.sync()
            ready = f"reference-ready {state}"
            needs_art = mini or state.startswith("immersive")
            deadline = time.monotonic() + 40
            while time.monotonic() < deadline and app.poll() is None:
                log_text = output.with_suffix(".log").read_text(errors="replace")
                if ready in log_text and (not needs_art or "reference-art-ready" in log_text):
                    break
                time.sleep(0.1)
            else:
                raise RuntimeError(f"WaveFlow did not reach {state}; see {log.name}")
            time.sleep(args.settle)
            if app.poll() is not None:
                raise RuntimeError(f"WaveFlow exited in {state}; see {log.name}")
            geometry = window.get_geometry()
            actual = (geometry.width, geometry.height)
            if actual != want:
                raise RuntimeError(f"{state}: {actual}, expected {want}")
            subprocess.run(["import", "-window", hex(window.id), output], check=True)
            root.warp_pointer(pointer.root_x, pointer.root_y)
            server.sync()
            server.close()
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    app.kill()
                    app.wait()


def distance(diff):
    # Use the largest channel delta per pixel to avoid grayscale conversion
    # hiding a meaningful change in a single channel.
    max_delta = ImageChops.lighter(diff.getchannel(0), ImageChops.lighter(diff.getchannel(1), diff.getchannel(2)))
    return {
        "mean_rgb_error": round(sum(ImageStat.Stat(diff).mean) / 3.0, 3),
        "exact_percent": round(100 * max_delta.histogram()[0] / (diff.width * diff.height), 2),
        "over_16_percent": round(100 * sum(max_delta.histogram()[17:]) / (diff.width * diff.height), 2),
    }


def compare(expected, captured, diff_path, has_panel, state):
    ref = Image.open(expected).convert("RGB")
    actual = Image.open(captured).convert("RGB")
    if ref.size != actual.size:
        return {"reference_size": ref.size, "actual_size": actual.size}
    diff = ImageChops.difference(ref, actual)
    diff = diff.convert("RGB")
    ImageOps.autocontrast(diff).save(diff_path)
    if state.startswith("immersive") or state == "mini-player":
        return {"whole": distance(diff)}
    width, height = ref.size
    content_end = width - (320 if has_panel else 0)
    parts = {"topbar": (256, 0, content_end, 56), "sidebar": (0, 0, 256, height - 121),
             "page": (256, 56, content_end, height - 121), "player": (0, height - 121, width, height)}
    if has_panel:
        parts["panel"] = (content_end, 0, width, height - 121)
    return {"whole": distance(diff), **{name: distance(diff.crop(rect)) for name, rect in parts.items()}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=Path("src-tauri/target/debug/waveflow-native"))
    parser.add_argument("--library", type=Path, default=Path.home() / ".wf-bench/library")
    parser.add_argument("--reference", type=Path, default=Path.home() / ".wf-native/reference/current")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--scale", type=float, choices=(1, 1.25, 1.5, 2), default=1)
    parser.add_argument("--settle", type=float, default=1.8)
    parser.add_argument("--only", help="Comma-separated reference state names")
    parser.add_argument("--extras", action="store_true", help="Capture additional native interfaces")
    args = parser.parse_args()
    if not args.bin.is_file() or not args.library.is_dir():
        parser.error("build --bin and generate --library before comparing")
    states = args.only.split(",") if args.only else (EXTRA_STATES if args.extras else STATES)
    valid = set(STATES + EXTRA_STATES)
    if any(state not in valid for state in states):
        parser.error(f"--only must be selected from {', '.join(STATES + EXTRA_STATES)}")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {}
    for state in states:
        output = args.out / f"{state}.png"
        capture(args, state, output)
        ref = args.reference / "shots" / f"{state}.png"
        if ref.is_file():
            report[state] = compare(ref, output, args.out / f"{state}-diff.png",
                                    state in {"albums-queue", "home-lyrics"} or state.startswith("light-"), state)
        else:
            report[state] = {"reference": "unavailable"}
        print(state, report[state].get("whole", report[state]), flush=True)
        (args.out / "report.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
