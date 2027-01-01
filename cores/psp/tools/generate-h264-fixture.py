#!/usr/bin/env python3
"""CC0-1.0: small synthetic H.264 streams for the decoder's tests (src/h264), and their expected pictures.

No recorded video is used: the pictures are made up here (a moving checkerboard, a gradient, a bouncing disc
and noise, fading in and out) and encoded by x264 through ffmpeg with the tools the PSP's movies use: Main
profile, CABAC, progressive, I and P slices only, one reference picture, all P partitions:

- deblocked.264: 96x64, 40 pictures, the deblocking filter with alpha and beta offsets, explicit weighted
  prediction over the fades, two IDR pictures;
- sliced.264: 88x56 (coded 96x64 and cropped), 30 pictures, two slices a picture, no deblocking;
- bframes.264: 96x64, 40 pictures with B-frames as Patapon 2's movies have them and more: three of them
  between P pictures in a pyramid (reference B pictures, so a reorder depth of 2), spatial direct
  prediction, three reference pictures with weights on P slices, and the deblocking filter;
- cavlc.264: 32x32, 4 pictures in CAVLC, which the decoder does not decode (for its stand-in pictures).

The expected pictures are FFmpeg's decoding of each stream, kept as one 64-bit FNV-1a hash of each cropped
yuv420p picture (`<name>.fnv`, one hexadecimal hash a line), the reference the decoder is checked against.

Usage: python3 cores/psp/tools/generate-h264-fixture.py   (needs ffmpeg with libx264)
"""

import math
import random
import subprocess
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "tests/fixtures/h264"


def pictures(width, height, count):
    rng = random.Random(7)
    noise = [rng.randrange(-12, 13) for _ in range(width * height)]
    frames = bytearray()
    for n in range(count):
        fade = min(1.0, n / 8, (count - 1 - n) / 8) if count > 16 else 1.0
        cx = width / 2 + width / 3 * math.sin(n / 5)
        cy = height / 2 + height / 3 * math.cos(n / 7)
        luma = bytearray(width * height)
        for y in range(height):
            for x in range(width):
                checker = 60 if ((x + 2 * n) // 8 + (y + n) // 8) % 2 else 0
                value = 40 + x * 100 // width + checker + noise[y * width + x]
                if (x - cx) ** 2 + (y - cy) ** 2 < (height / 5) ** 2:
                    value = 220 - (x + y) % 16
                luma[y * width + x] = max(16, min(235, int(16 + (value - 16) * fade)))
        cb = bytearray(max(16, min(240, 128 + int((x - width // 4) * fade) + (y + n) % 8))
                       for y in range(height // 2) for x in range(width // 2))
        cr = bytearray(max(16, min(240, 128 + int((y * 3 - height // 2) * fade) - x % 8))
                       for y in range(height // 2) for x in range(width // 2))
        frames += luma + cb + cr
    return bytes(frames)


def fnv1a(data):
    value = 0xCBF29CE484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def encode(name, width, height, count, x264, extra, bframes=0):
    stream = OUT / f"{name}.264"
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{width}x{height}",
         "-r", "30", "-i", "-", "-c:v", "libx264", "-profile:v", "main", "-bf", str(bframes),
         "-refs", "3" if bframes else "1",
         "-x264-params", x264, *extra, "-f", "h264", str(stream)],
        input=pictures(width, height, count), check=True,
    )
    decoded = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(stream), "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"],
        check=True, capture_output=True,
    ).stdout
    size = width * height * 3 // 2
    hashes = [fnv1a(decoded[i:i + size]) for i in range(0, len(decoded), size)]
    assert len(hashes) == count, (len(hashes), count)
    (OUT / f"{name}.fnv").write_text("".join(f"{h:016x}\n" for h in hashes))
    print(f"{stream}: {stream.stat().st_size} bytes, {count} pictures")


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    common = "cabac=1:8x8dct=0:partitions=all:scenecut=0:aq-mode=1"
    encode("deblocked", 96, 64, 40, common + ":weightp=2:keyint=20:min-keyint=20:deblock=-1,2", ["-crf", "26"])
    encode("sliced", 88, 56, 30, common + ":weightp=0:keyint=30:slices=2:no-deblock=1", ["-qp", "30"])
    encode("bframes", 96, 64, 40, common + ":weightp=2:weightb=0:direct=spatial:b-pyramid=normal:b-adapt=0:keyint=40"
           ":deblock=1,-1", ["-crf", "24"], bframes=3)
    encode("cavlc", 32, 32, 4, "cabac=0:8x8dct=0:scenecut=0", ["-qp", "30"])
    (OUT / "LICENSE").write_text(
        "The .264 streams were encoded by x264 from pictures cores/psp/tools/generate-h264-fixture.py makes up, with\n"
        "no recorded video: CC0-1.0. Each .fnv file holds FNV-1a hashes of FFmpeg's decoding of the stream.\n"
    )


if __name__ == "__main__":
    main()
