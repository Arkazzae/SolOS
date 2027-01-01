#!/usr/bin/env python3
"""Renders the glyphs of the PSP's system fonts for the font library HLE (src/font.rs) into src/font/latin.bin.

The PSP keeps its fonts in flash0, which is Sony's; this core draws its own from Figtree (SIL Open Font
License 1.1, docs/brand/fonts), the sans-serif of the Sol brand. Eight faces: the system fonts' two sizes,
10.125 and 7 points at 128 dpi (18 and 12.44 pixels to the em), each regular, italic (Figtree slanted
12 degrees), bold and bold italic. Every glyph keeps 16 levels of coverage, as the PSP's 4-bit fonts do.

Run from the repository root: python3 cores/psp/tools/generate-font.py (needs Pillow and fontTools).

Layout, little-endian:
  "SOLF", u16 version 1, u16 face count
  per face: f32 pixels to the em, u8 style (0 regular, 1 italic, 2 bold, 3 bold italic), u8 0,
            u16 glyph count, u32 glyph table offset, u32 bitmap offset
  per glyph, by code: u16 code, u8 width, u8 height, i8 left, i8 top (pixels above the baseline),
            u16 advance (26.6 fixed point), u32 bitmap offset (from the face's)
  bitmaps: width x height nibbles, row by row, two to a byte, the first in the low nibble
"""

import math
import struct
import sys
from pathlib import Path

from fontTools.ttLib import TTFont
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[3]
SOURCE = ROOT / "docs/brand/fonts/Figtree[wght].ttf"
OUTPUT = ROOT / "cores/psp/src/font/latin.bin"
# The system fonts' sizes: 0x288 and 0x1c0 sixty-fourths of a point at 0x2000 sixty-fourths of a dpi.
PIXELS = [10.125 * 128 / 72, 7 * 128 / 72]
# Regular, italic, bold, bold italic: (weight, slant).
STYLES = [(400, False), (400, True), (700, False), (700, True)]
SLANT = math.tan(math.radians(12))
WANTED = (
    list(range(0x20, 0x7F))
    + list(range(0xA0, 0x100))
    + [0x152, 0x153, 0x160, 0x161, 0x178, 0x17D, 0x17E, 0x2C6, 0x2DC, 0x2013, 0x2014, 0x2018, 0x2019, 0x201A,
       0x201C, 0x201D, 0x201E, 0x2020, 0x2021, 0x2022, 0x2026, 0x2039, 0x203A, 0x20AC, 0x2122, 0x2190, 0x2191,
       0x2192, 0x2193]
)


def glyph(font, code, pixels, slant):
    """One glyph: (width, height, left, top, advance in 26.6, nibbles)."""
    advance = round(font.getlength(chr(code)) * 64)
    size = int(pixels * 3) + 8
    baseline = int(pixels * 2)
    canvas = Image.new("L", (size, size), 0)
    ImageDraw.Draw(canvas).text((size // 4, baseline), chr(code), font=font, fill=255, anchor="ls")
    if slant:
        # Lean the glyph right about its baseline: a row h pixels above it moves h * tan(12) to the right.
        coefficients = (1, SLANT, -SLANT * baseline, 0, 1, 0)
        canvas = canvas.transform(canvas.size, Image.AFFINE, coefficients, resample=Image.BICUBIC)
    levels = canvas.point(lambda v: (v * 15 + 127) // 255)
    box = levels.getbbox()
    if box is None:
        return 0, 0, 0, 0, advance, []
    x0, y0, x1, y1 = box
    crop = levels.crop(box)
    return x1 - x0, y1 - y0, x0 - size // 4, baseline - y0, advance, list(crop.tobytes())


def main():
    cmap = TTFont(SOURCE).getBestCmap()
    codes = [c for c in WANTED if c in cmap]
    faces = []
    for pixels in PIXELS:
        for style, (weight, slant) in enumerate(STYLES):
            font = ImageFont.truetype(str(SOURCE), size=pixels)
            font.set_variation_by_axes([weight])
            faces.append((pixels, style, [(code, glyph(font, code, pixels, slant)) for code in codes]))

    header = bytearray(b"SOLF" + struct.pack("<HH", 1, len(faces)))
    face_size = 16
    tables, bitmaps = [], []
    for pixels, style, glyphs in faces:
        table, bitmap = bytearray(), bytearray()
        for code, (width, height, left, top, advance, nibbles) in glyphs:
            table += struct.pack("<HBBbbHI", code, width, height, left, top, advance, len(bitmap))
            padded = nibbles + [0] * (len(nibbles) & 1)
            bitmap += bytes(padded[i] | padded[i + 1] << 4 for i in range(0, len(padded), 2))
        tables.append(table)
        bitmaps.append(bitmap)
    offset = len(header) + face_size * len(faces)
    body = bytearray()
    for (pixels, style, glyphs), table, bitmap in zip(faces, tables, bitmaps):
        table_offset = offset + len(body)
        body += table
        bitmap_offset = offset + len(body)
        body += bitmap
        header += struct.pack("<fBBHII", pixels, style, 0, len(glyphs), table_offset, bitmap_offset)
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_bytes(bytes(header + body))
    print(f"{OUTPUT.relative_to(ROOT)}: {len(faces)} faces of {len(codes)} glyphs, {len(header) + len(body)} bytes")


if __name__ == "__main__":
    sys.exit(main())
