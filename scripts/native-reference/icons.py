#!/usr/bin/env python3
"""Writes the icons the reference uses as SVG files the GPUI port embeds.

    python3 icons.py <reference dir with layout/*.json> <output dir>

Every `<svg>` in the recorded layouts is taken once, by the name its
lucide class gives it (`lucide-house` → `house.svg`), as the page wrote its
markup: the same paths, stroke width, caps and joins. What only placed it
in the page goes — the class, the fixed width and height — so the port
scales each from its `viewBox` and paints it in the colour of its place.
The product's own marks are named by what they are (`waveflow-logo`, the
`bars` of the quality badge, the `x` of a close button), a first-steps
tile's illustration by its drawing.
"""

import hashlib
import json
import re
import sys
from pathlib import Path


def icon_name(node):
    """The file name of an icon: its lucide name, or — for the product's
    own marks — what it is, by the box it is drawn in. The logo and the
    bars animate, and a recording holds a frame of each; the first frame
    met is the one kept."""
    classes = (node.get("cls") or "").split()
    lucide = next((c[len("lucide-"):] for c in classes if c.startswith("lucide-")), None)
    if lucide:
        return lucide
    markup = node["svg"]
    box = re.search(r'viewBox="([^"]+)"', markup)
    box = box.group(1) if box else ""
    digest = hashlib.sha256(markup.encode()).hexdigest()[:8]
    known = {
        "0 0 256 256": "waveflow-logo",
        "0 0 54 16": "bars",
        "0 0 24 24": "x",
    }
    if box in known:
        return known[box]
    # A first-steps tile's illustration: told apart by its own drawing.
    return f"tile-{digest}"


def collect(node, found):
    if "svg" in node:
        found.setdefault(icon_name(node), node["svg"])
        return
    for child in node.get("children", []):
        collect(child, found)


def normalize(markup):
    """The page's svg element as a file: no class, no fixed size."""
    start, sep, rest = markup.partition(">")
    start = re.sub(r'\s(?:class|aria-hidden|data-[a-z-]+)="[^"]*"', "", start)
    start = re.sub(r'\s(?:width|height)="[\d.]+"', "", start)
    if 'xmlns=' not in start:
        start += ' xmlns="http://www.w3.org/2000/svg"'
    return (start + sep + rest).strip() + "\n"

def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.splitlines()[0])
    # The idle states first: the logo and the bars animate while a track
    # plays, and their frame at rest is the one to keep.
    layouts = sorted(
        (Path(sys.argv[1]) / "layout").glob("*.json"),
        key=lambda path: (not path.name.startswith("idle"), path.name),
    )
    if not layouts:
        sys.exit(f"no layouts in {sys.argv[1]}")
    out = Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    found = {}
    for path in layouts:
        collect(json.loads(path.read_text())["tree"], found)
    for name, markup in sorted(found.items()):
        (out / f"{name}.svg").write_text(normalize(markup))
    print(f"{len(found)} icons in {out}")


if __name__ == "__main__":
    main()
