#!/usr/bin/env python3
"""IndianaDell wizard -> CP437 half-block text art (16 CGA colours).

Each text cell shows two square "pixels" with the half-block characters (upper half
0xDF, lower half 0xDC, full block 0xDB, space): foreground = one pixel, background = the other.
Text-mode backgrounds only have the 8 dark colours, so the bright one always goes in the
foreground.

THE EYE FIX: at these sizes the box filter turns the wizard's eyes into teal/brown mush
(and in the source art the pupils look off to the side). After downscaling we overwrite the
eye cells from EYE_FIX below, a hand-made per-cell table for each size: white sclera
(colour 0Fh), a dark pupil in the middle of each eye (looking at the viewer), and a dark
brow/outline cell above. The two eyes are mirror images, so they stay symmetric. Edit the
table, not the bitmap, if the eyes ever need retouching again.

Outputs (per variant): docs/logo-<name>.png preview, plus
  * cli   -> dosrun/src/logo.txt  (banner lines, cells as \\x02AACC = attr, char)
  * rom-* -> rom/logo-<name>.inc  (NASM: width, height, RLE data)

usage: mklogo.py [--all | --variant NAME]
"""
import argparse, os, sys
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
SRC = os.path.join(ROOT, "art", "indianadell-wizard.png")

# CGA palette
PAL = [(0, 0, 0), (0, 0, 170), (0, 170, 0), (0, 170, 170), (170, 0, 0), (170, 0, 170), (170, 85, 0), (170, 170, 170),
       (85, 85, 85), (85, 85, 255), (85, 255, 85), (85, 255, 255), (255, 85, 85), (255, 85, 255), (255, 255, 85), (255, 255, 255)]

# name: columns. Rows follow from the art's aspect ratio (two square pixels per cell).
VARIANTS = {"rom-small": 20, "rom": 30, "cli": 36}

# ---- EYE FIX -------------------------------------------------------------------------
# (column, row) -> (char, attr) for each variant, applied after downscaling (row numbers are
# before blank rows are trimmed; `mklogo.py --raw` previews that grid).
# attr = bg<<4 | fg. Each eye is one cell: char 08h (inverse bullet) in bright white on
# black = white sclera with a round black pupil dead centre, so he looks at the viewer.
# The cell above is a brow: upper half skin (light red 0Ch), lower half black (char DFh,
# attr 0Ch). Eyes sit symmetrically about the nose column.
EYE, BROW = (0x08, 0x0F), (0xDF, 0x0C)
EYE_FIX = {
    "rom-small": {(8, 4): EYE, (10, 4): EYE, (8, 3): BROW, (10, 3): BROW},   # nose col 9
    "rom":       {(12, 6): EYE, (15, 6): EYE, (12, 5): BROW, (15, 5): BROW},  # nose 13.5
    "cli":       {(14, 8): EYE, (18, 8): EYE, (14, 7): BROW, (18, 7): BROW},  # nose col 16
}
# ---------------------------------------------------------------------------------------


def nearest(rgb):
    r, g, b = rgb
    # hand-picked tones: plain RGB distance turns skin grey and hair pink
    if r > 190 and 140 <= g <= 230 and 100 <= b <= 210 and r - b > 40:
        return 12  # skin -> light red
    if r > 170 and g < 150 and b < 100 and r - g > 60:
        return 6   # orange hair -> brown
    best, bd = 0, 1 << 30
    for i, (pr, pg, pb) in enumerate(PAL):
        d = (r - pr) ** 2 * 3 + (g - pg) ** 2 * 4 + (b - pb) ** 2 * 2
        if d < bd:
            best, bd = i, d
    return best


def pixels(cols):
    im = Image.open(SRC).convert("RGBA")
    # white background -> transparent, then crop to the art
    px = im.load()
    for y in range(im.height):
        for x in range(im.width):
            r, g, b, a = px[x, y]
            if a < 100 or (r > 225 and g > 225 and b > 225):
                px[x, y] = (0, 0, 0, 0)
    im = im.crop(im.getbbox())
    rows2 = round(cols * im.height / im.width)
    rows2 += rows2 & 1
    small = im.resize((cols, rows2), Image.BOX)
    out = []
    for y in range(rows2):
        line = []
        for x in range(cols):
            r, g, b, a = small.getpixel((x, y))
            line.append(0 if a < 140 else nearest((r, g, b)))
        out.append(line)
    return out


def cells(pix):
    rows = []
    for y in range(0, len(pix), 2):
        row = []
        for t, b in zip(pix[y], pix[y + 1]):
            if t == b:
                row.append((0x20, t << 4) if t < 8 else (0xDB, t))
            elif b < 8:
                row.append((0xDF, b << 4 | t))
            elif t < 8:
                row.append((0xDC, t << 4 | b))
            else:
                row.append((0xDF, (b & 7) << 4 | t))
        rows.append(row)
    return rows


def apply_eye_fix(name, rows):
    for (c, r), v in EYE_FIX.get(name, {}).items():
        rows[r][c] = v
    return rows


def trim(rows):
    """Drop fully blank rows at top and bottom."""
    blank = lambda row: all(ch == 0x20 and a >> 4 == 0 for ch, a in row)
    while rows and blank(rows[0]):
        rows.pop(0)
    while rows and blank(rows[-1]):
        rows.pop()
    return rows


def preview(rows, path, scale=8):
    w, h = len(rows[0]), len(rows)
    im = Image.new("RGB", (w * scale, h * scale * 2))
    for y, row in enumerate(rows):
        for x, (ch, a) in enumerate(row):
            fg, bg = PAL[a & 15], PAL[a >> 4]
            top = fg if ch in (0xDF, 0xDB) else bg
            bot = fg if ch in (0xDC, 0xDB) else bg
            for yy in range(scale * 2):
                for xx in range(scale):
                    if ch == 0x08:  # inverse bullet: fg cell with a bg dot in the middle
                        cx, cy = xx - scale / 2 + 0.5, (yy - scale + 0.5) / 1.3
                        col = bg if cx * cx + cy * cy <= (scale * 0.32) ** 2 else fg
                    else:
                        col = top if yy < scale else bot
                    im.putpixel((x * scale + xx, y * scale * 2 + yy), col)
    im.save(path)


def rle(rows):
    """Cell stream as runs: byte0 = count<<3 | glyph (0=' ',1=DF,2=DC,3=DB,4=08), byte1 = attr."""
    code = {0x20: 0, 0xDF: 1, 0xDC: 2, 0xDB: 3, 0x08: 4}
    flat = [(code[ch], a) for row in rows for ch, a in row]
    out, i = [], 0
    while i < len(flat):
        j = i
        while j < len(flat) and flat[j] == flat[i] and j - i < 31:
            j += 1
        c, a = flat[i]
        out += [(j - i) << 3 | c, a]
        i = j
    return out


def write_inc(name, rows):
    data = rle(rows)
    path = os.path.join(ROOT, "rom", f"logo-{name}.inc")
    with open(path, "w") as f:
        f.write(f"; generated by tools/mklogo.py from art/indianadell-wizard.png (eye fix applied)\n")
        f.write(f"; {len(rows[0])}x{len(rows)} cells, {len(data)} bytes RLE: byte0 = count<<3 | glyph(0=' ',1=DF,2=DC,3=DB,4=08), byte1 = attr\n")
        f.write(f"LOGO_W equ {len(rows[0])}\nLOGO_H equ {len(rows)}\nlogo_data:\n")
        for k in range(0, len(data), 16):
            f.write("        db " + ",".join(f"0{b:02X}h" for b in data[k:k + 16]) + "\n")
        f.write("        db 0\n")
    return len(data) + 1


def write_cli(rows):
    path = os.path.join(ROOT, "dosrun", "src", "logo.txt")
    with open(path, "w") as f:
        f.write("# generated by tools/mklogo.py (IndianaDell wizard, eye fix applied); cells: \\x02 + attr + char hex\n")
        for row in rows:
            f.write("".join(f"\x02{a:02X}{ch:02X}" for ch, a in row) + "\n")


def build(name):
    rows = trim(apply_eye_fix(name, cells(pixels(VARIANTS[name]))))
    os.makedirs(os.path.join(ROOT, "docs"), exist_ok=True)
    png = os.path.join(ROOT, "docs", f"logo-{name}.png")
    preview(rows, png)
    extra = ""
    if name == "cli":
        write_cli(rows)
    else:
        extra = f", {write_inc(name, rows)} bytes RLE"
    print(f"{name}: {len(rows[0])}x{len(rows)} cells -> {os.path.relpath(png, ROOT)}{extra}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--all", action="store_true")
    ap.add_argument("--variant", choices=VARIANTS)
    ap.add_argument("--raw", action="store_true", help="preview without the eye fix (docs/logo-NAME-raw.png)")
    a = ap.parse_args()
    names = list(VARIANTS) if a.all or not a.variant else [a.variant]
    for n in names:
        if a.raw:
            rows = cells(pixels(VARIANTS[n]))
            preview(rows, os.path.join(ROOT, "docs", f"logo-{n}-raw.png"))
            print(f"{n}: raw {len(rows[0])}x{len(rows)} (untrimmed, row numbers match EYE_FIX)")
        else:
            build(n)


if __name__ == "__main__":
    main()
