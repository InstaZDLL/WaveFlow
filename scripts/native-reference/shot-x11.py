#!/usr/bin/env python3
"""Picture the window of a program of ours that runs as an X11 client.

The reference (`capture.ts`) is read through WebKit's inspector; this is
the other side, a GPUI window. GNOME's Wayland lets nothing screenshot a
native window without a consent dialog per picture, while XWayland windows
are read by their id. The program is started apart (an X11 client:
`WAYLAND_DISPLAY` unset), its window is found by class, and ImageMagick's
`import` writes it.

    python3 shot-x11.py --out shot.png [--class waveflow-native]
        [--name WaveFlow] [--size 1440x900] [--wait 2.5]
"""

import argparse
import re
import subprocess
import sys
import time

from Xlib import display, error, X


def property_of(connection, window, name):
    try:
        atom = connection.intern_atom(name, only_if_exists=True)
        if not atom:
            return None
        value = window.get_full_property(atom, X.AnyPropertyType)
    except error.XError:
        return None
    return value.value if value else None


def text_of(raw):
    if raw is None:
        return ""
    if isinstance(raw, bytes):
        return raw.decode("utf-8", "replace")
    return str(raw)


def find(connection, class_name, window_name, *, pid=None):
    """The top-level window whose class (or name) says it is the one."""
    root = connection.screen().root
    managed = property_of(connection, root, "_NET_CLIENT_LIST")
    windows = ([connection.create_resource_object("window", ident) for ident in managed]
               if managed is not None and len(managed) else root.query_tree().children)
    for window in windows:
        if pid is not None:
            owner = property_of(connection, window, "_NET_WM_PID")
            if owner is None or not len(owner) or owner[0] != pid:
                continue
        classes = text_of(property_of(connection, window, "WM_CLASS")).split("\0")
        name = text_of(property_of(connection, window, "_NET_WM_NAME")) or text_of(
            property_of(connection, window, "WM_NAME")
        )
        if class_name in classes or (window_name and name == window_name):
            return window
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--class", dest="class_name", default="waveflow-native")
    parser.add_argument("--name", default=None)
    parser.add_argument("--out", required=True)
    parser.add_argument("--size", default=None, help="WIDTHxHEIGHT in CSS px")
    parser.add_argument("--wait", type=float, default=2.5)
    args = parser.parse_args()

    connection = display.Display()
    window = None
    deadline = time.time() + 30
    while time.time() < deadline and window is None:
        try:
            window = find(connection, args.class_name, args.name)
        except error.XError:
            window = None
        if window is None:
            time.sleep(0.25)
    if window is None:
        sys.exit("no such window")

    if args.size:
        match = re.fullmatch(r"(\d+)x(\d+)", args.size)
        if not match:
            sys.exit(f"--size: WIDTHxHEIGHT, not {args.size}")
        window.configure(width=int(match[1]), height=int(match[2]))
        connection.flush()
    time.sleep(args.wait)

    geometry = window.get_geometry()
    subprocess.run(
        ["import", "-window", hex(window.id), args.out], check=True
    )
    print(
        f"{args.out}: {geometry.width}x{geometry.height} window {hex(window.id)}"
    )
    connection.close()


if __name__ == "__main__":
    main()
