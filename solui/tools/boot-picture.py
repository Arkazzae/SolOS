#!/usr/bin/env python3
"""The handheld's first picture, cut from solui's own Boot screen.

sold splash shows it from the moment init runs until the frontend's first frame, filling its bar
(docs/ui.md). The logo and the bar's place, size and colours come from here, so when the Boot
screen changes this picture has to be made again:

  tools/boot-picture.py SOLUI [ASSETS]

SOLUI is a solui built for this machine, ASSETS its --assets directory. Writes the picture into the
handheld's root file system, with the bar at its start. The picture is cut around the middle of the
screen, as wide and high as the Boot screen's content needs, because sold puts it in the middle on
the colour of its corner.
"""
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / 'external/board/tsp/rootfs-overlay/usr/share/sol/boot.ppm'
MARGIN = 8


def read_ppm(path):
    data = path.read_bytes()
    parts = data.split(maxsplit=4)
    assert parts[0] == b'P6' and parts[3] == b'255', path
    w, h = int(parts[1]), int(parts[2])
    return w, h, data[len(data) - w * h * 3:]


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    args = [sys.argv[1], 'ui', '--state', 'screen=boot', '--frames', '1', '--shot-frame', '0']
    if len(sys.argv) == 3:
        args += ['--assets', sys.argv[2]]
    with tempfile.TemporaryDirectory() as tmp:
        shot = Path(tmp) / 'boot.ppm'
        # An off-screen display, not --headless: that draws the 1600x900 view, the handheld 1280x720.
        env = dict(os.environ, SOLUI_DEVICE='tsp', SOL_DISPLAY='offscreen')
        subprocess.run([*args, '--data', tmp, '--shot', shot], env=env, check=True, stdout=subprocess.DEVNULL)
        w, h, pixels = read_ppm(shot)

    back = pixels[:3]
    rows = [pixels[y * w * 3:(y + 1) * w * 3] for y in range(h)]
    used = [(x, y) for y, row in enumerate(rows) if row != back * w
            for x in range(w) if row[x * 3:x * 3 + 3] != back]
    if not used:
        sys.exit('boot-picture: the Boot screen came out empty')
    half_w = max(abs(x * 2 + 1 - w) for x, _ in used) // 2 + 1 + MARGIN
    half_h = max(abs(y * 2 + 1 - h) for _, y in used) // 2 + 1 + MARGIN
    x0, y0 = w // 2 - half_w, h // 2 - half_h
    cut = b''.join(rows[y][x0 * 3:(x0 + half_w * 2) * 3] for y in range(y0, y0 + half_h * 2))
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_bytes(b'P6\n%d %d\n255\n' % (half_w * 2, half_h * 2) + cut)
    print(f'{OUT.relative_to(ROOT)}: {half_w * 2}x{half_h * 2} of {w}x{h}, on #{back.hex()}')


if __name__ == '__main__':
    main()
