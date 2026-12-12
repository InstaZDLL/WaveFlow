#!/usr/bin/env python3
"""Print a layout recorded by `capture.ts` as a tree a person can read.

    python3 layout.py <layout.json> [--within X,Y,W,H] [--depth N]
        [--tags div,button,svg,span] [--styles] [--classes N]

An element is one line: its box, what names it (the `data-*` marks, the
class), its own text, then what its box is drawn with — layout, box, paint,
type — and only what is not the initial value. Colours come as sRGB hex:
the page computes Tailwind's in OKLCH, and a GPU draws bytes.

`--within` keeps what lies whole in a region of the page (the sidebar, the
top bar); `--styles` prints every recorded property of each element.
"""

import argparse
import json
import math
import re
import sys


def linear_to_srgb(value):
    value = max(0.0, min(1.0, value))
    if value <= 0.0031308:
        return 12.92 * value
    return 1.055 * value ** (1 / 2.4) - 0.055


def oklch_to_rgb(lightness, chroma, hue):
    """OKLCH to sRGB, as the CSS Color 4 spec writes it (then clipped)."""
    a = chroma * math.cos(math.radians(hue))
    b = chroma * math.sin(math.radians(hue))
    root = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3
    middle = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3
    bottom = (lightness - 0.0894841775 * a - 1.2914855480 * b) ** 3
    return (
        linear_to_srgb(+4.0767416621 * root - 3.3077115913 * middle + 0.2309699292 * bottom),
        linear_to_srgb(-1.2684380046 * root + 2.6097574011 * middle - 0.3413193965 * bottom),
        linear_to_srgb(-0.0041960863 * root - 0.7034186147 * middle + 1.7076147010 * bottom),
    )


def oklab_to_rgb(lightness, a, b):
    """OKLab to sRGB, as the CSS Color 4 spec writes it (then clipped)."""
    root = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3
    middle = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3
    bottom = (lightness - 0.0894841775 * a - 1.2914855480 * b) ** 3
    return (
        linear_to_srgb(+4.0767416621 * root - 3.3077115913 * middle + 0.2309699292 * bottom),
        linear_to_srgb(-1.2684380046 * root + 2.6097574011 * middle - 0.3413193965 * bottom),
        linear_to_srgb(-0.0041960863 * root - 0.7034186147 * middle + 1.7076147010 * bottom),
    )


def color(value):
    """A computed colour as `#rrggbb`, `#rrggbbNN` when it is not opaque.

    A page computes a colour in the space it was written in: OKLCH for a
    palette stop, `color(srgb …)` for a mix in sRGB, `oklab(…)` for a mix in
    oklab. Each is read back to the bytes a GPU draws."""
    if not isinstance(value, str):
        return value
    alpha = 1.0
    match = re.fullmatch(
        r"oklch\(([\d.]+)(?:%)? ([\d.]+) ([\d.]+)(?: / ([\d.]+))?\)", value
    )
    if match:
        lightness = float(match[1]) / (100 if "%" in value else 1)
        rgb = oklch_to_rgb(lightness, float(match[2]), float(match[3]))
        alpha = float(match[4]) if match[4] else 1.0
    elif match := re.fullmatch(
        r"oklab\(([\d.]+)(?:%)? ([-\d.]+) ([-\d.]+)(?: / ([\d.]+))?\)", value
    ):
        lightness = float(match[1]) / (100 if "%" in value else 1)
        rgb = oklab_to_rgb(lightness, float(match[2]), float(match[3]))
        alpha = float(match[4]) if match[4] else 1.0
    elif match := re.fullmatch(
        r"color\(srgb ([\d.]+) ([\d.]+) ([\d.]+)(?: / ([\d.]+))?\)", value
    ):
        rgb = [float(part) for part in match.groups()[:3]]
        alpha = float(match[4]) if match[4] else 1.0
    elif match := re.fullmatch(r"rgba?\(([^)]+)\)", value):
        parts = [float(part) for part in match[1].split(",")]
        rgb = [part / 255 for part in parts[:3]]
        alpha = parts[3] if len(parts) > 3 else 1.0
    else:
        return value
    text = "#" + "".join(f"{round(c * 255):02x}" for c in rgb)
    if alpha < 0.999:
        text += f"{round(alpha * 255):02x}"
    return text


def shorthand(style, prefix, sides=("Top", "Right", "Bottom", "Left")):
    """`pad:12` when the four sides agree, `pad:12/8/12/8` otherwise."""
    values = [style.get(f"{prefix}{side}") for side in sides]
    if any(v is None for v in values) or all(v == "0px" for v in values):
        return None
    numbers = [float(v.rstrip("px")) if v.endswith("px") else v for v in values]
    if len(set(numbers)) == 1:
        return f"{numbers[0]:g}"
    return "/".join(f"{n:g}" if isinstance(n, float) else n for n in numbers)


def describe_style(style, everything):
    """The properties a box is drawn with, the initial ones left out."""
    out = []
    if everything:
        for name, value in style.items():
            if name.endswith(("Color",)) or name in ("color", "backgroundColor"):
                value = color(value)
            if value in ("none", "normal", "0px", "auto", "visible", "start", "0", "1"):
                continue
            out.append(f"{name}:{value}")
        return " ".join(out)

    # Layout.
    display = style.get("display")
    if display == "flex":
        out.append("flex")
    elif display and display not in ("block",):
        out.append(display)
    if style.get("flexDirection") == "column":
        out.append("col")
    if style.get("flexWrap") == "wrap":
        out.append("wrap")
    if style.get("flexGrow") not in (None, "0"):
        out.append(f"grow:{style['flexGrow']}")
    if style.get("flexShrink") == "0":
        out.append("noshrink")
    basis = style.get("flexBasis")
    if basis not in (None, "auto", "0px"):
        out.append(f"basis:{basis}")
    for name, short in (("alignItems", "align"), ("alignSelf", "self"), ("justifyContent", "justify")):
        value = style.get(name)
        if value and value not in ("normal", "flex-start", "start"):
            out.append(f"{short}:{value}")
    for name in ("rowGap", "columnGap"):
        value = style.get(name)
        if value and value not in ("normal", "0px"):
            out.append(f"{name}:{value}")
    if style.get("position") not in (None, "static"):
        out.append(f"position:{style['position']}")
    for name in ("width", "height", "minWidth", "minHeight", "maxWidth", "maxHeight"):
        pass  # the box itself is printed; these matter where they differ
    for axis in ("X", "Y"):
        value = style.get(f"overflow{axis}")
        if value and value not in ("visible",):
            out.append(f"overflow{axis}:{value}")

    # Box.
    for prefix, label in (("padding", "pad"), ("margin", "margin")):
        value = shorthand(style, prefix)
        if value:
            out.append(f"{label}:{value}")

    # Paint.
    background = style.get("backgroundColor")
    if background and background not in ("rgba(0,0,0,0)", "transparent"):
        out.append(f"bg:{color(background)}")
    image = style.get("backgroundImage")
    if image and image != "none":
        out.append(f"bg-image:{image[:60]}")
    edges = []
    for side in ("Top", "Right", "Bottom", "Left"):
        width = style.get(f"border{side}Width")
        if width and width != "0px":
            edges.append(f"{side[0].lower()}:{width} {color(style.get(f'border{side}Color'))}")
    if edges:
        out.append("border[" + " ".join(edges) + "]")
    radius = [style.get(f"border{corner}Radius") for corner in
              ("TopLeft", "TopRight", "BottomRight", "BottomLeft")]
    if radius and any(r and r != "0px" for r in radius):
        out.append("r:" + "/".join(r if r else "?" for r in radius))
    shadow = style.get("boxShadow")
    if shadow and shadow != "none":
        out.append(f"shadow:{shadow}")
    text_color = style.get("color")
    if text_color:
        out.append(f"ink:{color(text_color)}")
    if style.get("opacity") not in (None, "1"):
        out.append(f"opacity:{style['opacity']}")
    if style.get("textTransform") == "uppercase":
        out.append("uppercase")

    # Type.
    size = style.get("fontSize")
    weight = style.get("fontWeight")
    line = style.get("lineHeight")
    tracking = style.get("letterSpacing")
    family = style.get("fontFamily")
    type_out = []
    if size:
        type_out.append(size.replace(".00px", "px"))
    if weight and weight not in ("400", "normal"):
        type_out.append(weight)
    if line and line != "normal":
        type_out.append(f"/{line}")
    if tracking and tracking not in ("normal", "0px"):
        type_out.append(f"ls:{tracking}")
    if family and not family.startswith('"Inter"'):
        type_out.append(family[:40])
    if style.get("fontStyle") not in (None, "normal"):
        type_out.append(style["fontStyle"])
    if type_out:
        out.append("type:" + " ".join(type_out))
    if style.get("textAlign") not in (None, "start", "left"):
        out.append(f"text:{style['textAlign']}")
    return " ".join(out)


def describe(node, args):
    style = node.get("style") or {}
    attrs = node.get("attrs") or {}
    x, y, w, h = node["rect"]
    marks = "".join(f"[{k[5:]}{'=' + v if v else ''}]" for k, v in attrs.items()
                    if k.startswith("data-"))
    if attrs.get("aria-label"):
        marks += f"({attrs['aria-label']})"
    words = (node.get("cls") or "").split()
    classes = "." + " ".join(words[: args.classes]) + (
        f" +{len(words) - args.classes}" if len(words) > args.classes else "")
    text = f" «{node['text']}»" if node.get("text") else ""
    box = f"{x:>5.0f},{y:>5.0f} {w:>6.1f}×{h:<5.1f}"
    if "svg" in node:
        paths = len(re.findall(r"<(path|circle|rect|line|polyline|polygon|ellipse)", node["svg"]))
        body = node["svg"]
        viewbox = re.search(r'viewBox="([^"]+)"', body)
        stroke = re.search(r'stroke-width="([^"]+)"', body)
        node_tag = f"svg[{paths}p {viewbox.group(1) if viewbox else ''} sw:{stroke.group(1) if stroke else ''}]"
    else:
        node_tag = node["tag"]
    line = f"{node_tag:<12} {box} {marks}{classes}{text}"
    body = describe_style(style, args.styles)
    print("  " * node.get("_depth", 0) + line + (f"   | {body}" if body else ""))


def inside(node, region):
    x, y, w, h = node["rect"]
    rx, ry, rw, rh = region
    return x >= rx - 0.5 and y >= ry - 0.5 and x + w <= rx + rw + 0.5 and y + h <= ry + rh + 0.5


def overlaps(node, region):
    x, y, w, h = node["rect"]
    rx, ry, rw, rh = region
    return x < rx + rw and x + w > rx and y < ry + rh and y + h > ry


def walk(node, depth, args, region):
    tags = args.tags.split(",") if args.tags else None
    show = node["tag"] != "html"
    if tags and node["tag"] not in tags:
        show = False
    if args.within:
        show = show and inside(node, region)
    elif args.over:
        show = show and overlaps(node, region)
    if show and depth <= args.depth:
        node["_depth"] = depth
        describe(node, args)
    if depth >= args.depth:
        return
    for child in node.get("children", []):
        walk(child, depth + 1, args, region)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("layout")
    parser.add_argument("--within", default=None, help="X,Y,W,H: what lies whole in it")
    parser.add_argument("--over", default=None, help="X,Y,W,H: what touches it")
    parser.add_argument("--depth", type=int, default=80)
    parser.add_argument("--tags", default=None)
    parser.add_argument("--styles", action="store_true", help="every property")
    parser.add_argument("--classes", type=int, default=4, help="class words per element")
    args = parser.parse_args()

    with open(args.layout) as handle:
        recorded = json.load(handle)
    meta = recorded["meta"]
    print(f"page {meta['vw']}×{meta['vh']} @ {meta['dpr']}")
    region = None
    for name in ("within", "over"):
        raw = getattr(args, name)
        if raw:
            region = tuple(float(v) for v in raw.split(","))
            if len(region) != 4:
                sys.exit(f"--{name}: X,Y,W,H")
    walk(recorded["tree"], 0, args, region)


if __name__ == "__main__":
    main()
