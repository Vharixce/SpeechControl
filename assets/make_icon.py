"""Draws the Voice Control icon (a microphone with a mouse cursor next to it).

python assets/make_icon.py   ->  assets/icon.ico (all sizes) and assets/logo.png (256 px)
"""
import struct
from io import BytesIO
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).parent
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
TOP, BOTTOM = (62, 132, 255), (92, 48, 214)  # background, blue to violet
WHITE, CURSOR, EDGE = (255, 255, 255), (255, 200, 60), (34, 22, 92)
# Classic arrow pointer, tip at (0, 0)
ARROW = [(0, 0), (0, 16.5), (3.9, 13), (6.6, 19), (9.5, 17.7), (6.9, 11.8), (12, 11.8)]


def shape(size):
    """Measures on a 256 grid; small sizes get thicker lines, less detail, and edges that fall on whole pixels."""
    if size <= 20:
        return dict(cx=88, w=48, top=32, bottom=128, arc=48, line=16, foot=0, stem=200, tip=(136, 104), k=7.4, edge=14)
    if size <= 24:
        return dict(cx=91, w=64, top=32, bottom=139, arc=53, line=17, foot=0, stem=208, tip=(141, 112), k=6.9, edge=13)
    return dict(cx=92, w=62, top=38, bottom=136, arc=51, line=14, foot=34, stem=204, tip=(145, 122), k=5.9, edge=11)


def draw(size):
    s = shape(size)
    n = max(size * 8, 512)
    u = n / 256
    p = lambda *v: [x * u for x in v]
    back = Image.new("RGB", (1, n))
    for y in range(n):
        t = y / (n - 1)
        back.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(TOP, BOTTOM)))
    img = back.resize((n, n)).convert("RGBA")
    d = ImageDraw.Draw(img)

    def line(points, width, color):
        pts = [tuple(p(*q)) for q in points]
        d.line(pts, fill=color, width=round(width * u))
        r = width * u / 2
        for x, y in pts:
            d.ellipse([x - r, y - r, x + r, y + r], fill=color)

    # Microphone: capsule, holder, stem and foot
    cx, half = s["cx"], s["w"] / 2
    d.rounded_rectangle(p(cx - half, s["top"], cx + half, s["bottom"]), radius=half * u, fill=WHITE)
    cy, r, w = s["bottom"] - half, s["arc"], s["line"]
    d.arc(p(cx - r - w / 2, cy - r - w / 2, cx + r + w / 2, cy + r + w / 2), 0, 180, fill=WHITE, width=round(w * u))
    for x in (cx - r, cx + r):
        line([(x, cy - 6), (x, cy)], w, WHITE)
    line([(cx, cy + r), (cx, s["stem"])], w, WHITE)
    if s["foot"]:
        line([(cx - s["foot"], s["stem"]), (cx + s["foot"], s["stem"])], w, WHITE)

    # Cursor, with an edge so that it stands out from the microphone
    pts = [(s["tip"][0] + x * s["k"], s["tip"][1] + y * s["k"]) for x, y in ARROW]
    line(pts + pts[:1], s["edge"] * 2, EDGE)
    d.polygon([tuple(p(*q)) for q in pts], fill=EDGE)
    d.polygon([tuple(p(*q)) for q in pts], fill=CURSOR)
    line(pts + pts[:1], 5, CURSOR)

    mask = Image.new("L", (n, n), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, n - 1, n - 1], radius=n * 0.22, fill=255)
    img.putalpha(mask)
    return img.resize((size, size), Image.LANCZOS)


def save_ico(path, images):
    """Own writer: Pillow would scale one picture instead of keeping the drawing made for each size."""
    blobs = []
    for im in images:
        b = BytesIO()
        im.save(b, "PNG", optimize=True)
        blobs.append(b.getvalue())
    out = struct.pack("<HHH", 0, 1, len(images))
    at = 6 + 16 * len(images)
    for im, b in zip(images, blobs):
        out += struct.pack("<BBBBHHII", im.width % 256, im.height % 256, 0, 0, 1, 32, len(b), at)
        at += len(b)
    path.write_bytes(out + b"".join(blobs))


if __name__ == "__main__":
    save_ico(HERE / "icon.ico", [draw(s) for s in SIZES])
    draw(256).save(HERE / "logo.png", optimize=True)
