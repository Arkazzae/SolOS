#!/usr/bin/env python3
"""CC0-1.0: synthetic MP3 test streams for the decoder's tests (src/mp3dec), and their expected samples.

No recorded or game audio is used: the signal is made up here (tones, a chirp, bursts of noise and clicks
every tenth of a second, which make the encoder switch to short blocks), written as WAV and encoded with
LAME without its Info tag, so a decoder's first sample is the stream's first:

- stereo.mp3: MPEG-1, 44.1 kHz, 128 kbit/s, mid/side stereo in every frame, with CRCs;
- mono.mp3: MPEG-2, 22.05 kHz, 32 kbit/s, mono.

The expected samples are FFmpeg's decoding of each stream (`ffmpeg -c:a mp3float -i x.mp3 -f s16le`), the
reference the decoder is checked against.

Usage: python3 cores/psp/tools/generate-mp3-fixture.py   (needs lame and ffmpeg)
"""

import math
import subprocess
import tempfile
import wave
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "tests/fixtures/mp3"
SECONDS = 0.5


def signal(rate):
    seed = 7
    frames = bytearray()
    for n in range(int(rate * SECONDS)):
        t = n / rate
        seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
        noise = (seed / 0x3FFFFFFF - 1) * (0.15 if math.sin(2 * math.pi * 3 * t) > 0 else 0)
        click = n % (rate // 10)
        left = 0.3 * math.sin(2 * math.pi * 440 * t) + 0.2 * math.sin(2 * math.pi * (200 + 4000 * t) * t)
        right = 0.3 * math.sin(2 * math.pi * 660 * t + 1) + noise
        if click < 40:
            left += 0.8 * math.exp(-click / 8)
            right -= 0.6 * math.exp(-click / 6)
        for value in (left, right):
            frames += int(max(-1, min(1, value)) * 32767).to_bytes(2, "little", signed=True)
    return bytes(frames)


def encode(name, rate, lame_options):
    with tempfile.TemporaryDirectory() as scratch:
        source = Path(scratch) / "signal.wav"
        with wave.open(str(source), "wb") as out:
            out.setnchannels(2)
            out.setsampwidth(2)
            out.setframerate(rate)
            out.writeframes(signal(rate))
        stream = OUT / f"{name}.mp3"
        subprocess.run(["lame", "--quiet", "-t", *lame_options, str(source), str(stream)], check=True)
    expected = subprocess.run(
        ["ffmpeg", "-v", "error", "-c:a", "mp3float", "-i", str(stream), "-f", "s16le", "-"],
        check=True,
        capture_output=True,
    ).stdout
    (OUT / f"{name}.s16").write_bytes(expected)
    print(f"{stream}: {stream.stat().st_size} bytes; expected {len(expected) // 2} samples")


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    encode("stereo", 44100, ["-b", "128", "-m", "f", "-p"])
    encode("mono", 22050, ["-b", "32", "-m", "m"])
    (OUT / "LICENSE").write_text(
        "The .mp3 files were encoded by LAME from a signal cores/psp/tools/generate-mp3-fixture.py makes up, with\n"
        "no recorded audio: CC0-1.0. Each .s16 file is FFmpeg's decoding of the .mp3 file of the same name.\n"
    )


if __name__ == "__main__":
    main()
