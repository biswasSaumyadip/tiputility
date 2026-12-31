"""Draw the DiskWise icon and write PNG plus multi-size ICO files."""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent
BLUE = (0, 95, 184, 255)
CYAN = (96, 205, 255, 255)
WHITE = (255, 255, 255, 255)
MASTER = 1024
SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)


def draw_master() -> Image.Image:
    scale = 4
    size = MASTER * scale
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    pad = 36 * scale
    radius = 220 * scale
    draw.rounded_rectangle((pad, pad, size - pad - 1, size - pad - 1), radius=radius, fill=BLUE)

    cx = cy = size // 2
    disk_r = 328 * scale
    hole_r = 86 * scale
    draw.ellipse((cx - disk_r, cy - disk_r, cx + disk_r, cy + disk_r), fill=WHITE)
    draw.ellipse((cx - hole_r, cy - hole_r, cx + hole_r, cy + hole_r), fill=BLUE)

    arc_r = 258 * scale
    arc_w = 70 * scale
    box = (cx - arc_r, cy - arc_r, cx + arc_r, cy + arc_r)
    start, end = 286, 34
    draw.arc(box, start=start, end=end, fill=CYAN, width=arc_w)

    cap_r = arc_w // 2
    for angle in (start, end):
        from math import cos, radians, sin

        rad = radians(angle)
        px = cx + int(round(arc_r * cos(rad)))
        py = cy + int(round(arc_r * sin(rad)))
        draw.ellipse((px - cap_r, py - cap_r, px + cap_r, py + cap_r), fill=CYAN)

    return img.resize((MASTER, MASTER), Image.Resampling.LANCZOS)


def main() -> None:
    master = draw_master()
    png = master.resize((256, 256), Image.Resampling.LANCZOS)
    png.save(ROOT / "diskwise.png")
    icons = [master.resize((side, side), Image.Resampling.LANCZOS) for side in SIZES]
    icons[-1].save(ROOT / "diskwise.ico", format="ICO", sizes=[(side, side) for side in SIZES], append_images=icons[:-1])


if __name__ == "__main__":
    main()
