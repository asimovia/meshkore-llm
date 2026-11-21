"""Draw the source icons for the tray app.

    python3 icon.py && npx tauri icon app-icon.png

app-icon.png is the 1024 px app icon that `tauri icon` turns into the
.icns, .ico and PNG sizes. tray.png is the macOS menu bar template (black on
transparent, the system tints it); tray-color.png is the Windows tray icon,
which is shown as drawn.
"""

import math

from PIL import Image, ImageDraw

AMBER = (245, 166, 35, 255)
INK = (24, 26, 33, 255)


def hexagon(cx, cy, r):
    return [(cx + r * math.cos(math.radians(60 * i - 30)), cy + r * math.sin(math.radians(60 * i - 30))) for i in range(6)]


def cells(draw, size, fill, scale=1.0):
    """Three hexagon cells, a small hive."""
    r = size * 0.19 * scale
    h = r * math.sqrt(3)
    cx, cy = size / 2, size / 2 + r * 0.15
    for dx, dy in ((-h / 2, r * 0.75), (h / 2, r * 0.75), (0, -r * 0.75)):
        draw.polygon(hexagon(cx + dx, cy + dy, r * 0.9), fill=fill)


def app_icon(path, size=1024):
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    pad = size * 0.09
    d.rounded_rectangle((pad, pad, size - pad, size - pad), radius=size * 0.2, fill=INK)
    cells(d, size, AMBER)
    img.save(path)


def tray_icon(path, fill, size=44):
    big = size * 8
    img = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    cells(ImageDraw.Draw(img), big, fill, scale=1.45)
    img.resize((size, size), Image.LANCZOS).save(path)


if __name__ == "__main__":
    app_icon("app-icon.png")
    tray_icon("src-tauri/icons/tray.png", (0, 0, 0, 255))
    tray_icon("src-tauri/icons/tray-color.png", AMBER, size=32)
