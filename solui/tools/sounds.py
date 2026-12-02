#!/usr/bin/env python3
"""Writes solui's sounds (sounds/NAME.wav) from what the generator made (sounds/src/), as
sounds/sounds.txt says: each source's channels mixed to mono, high-passed at 80 Hz (a second
order Butterworth, run over the whole source so the cut does not start it from rest), cut from
`from` to `to`, faded in over a millisecond (no click at the cut) and out from `fade` to `to`
(a raised cosine), then scaled to its peak. 48 kHz sources only: the HDMI output's rate."""

import math
import wave
from pathlib import Path

import numpy as np

SOLUI = Path(__file__).resolve().parent.parent
SOUNDS = SOLUI / 'sounds'
RATE = 48000
HIGH_PASS = 80.0


def read(path):
    with wave.open(str(path)) as w:
        assert w.getframerate() == RATE and w.getsampwidth() == 2, f'{path}: not 48 kHz 16-bit'
        data = np.frombuffer(w.readframes(w.getnframes()), dtype='<i2').astype(np.float64) / 32768
        return data.reshape(-1, w.getnchannels()).mean(axis=1)


def high_pass(x):
    # The RBJ cookbook's high-pass, Q 1/sqrt(2).
    w0 = 2 * math.pi * HIGH_PASS / RATE
    alpha = math.sin(w0) / math.sqrt(2)
    cos = math.cos(w0)
    a0 = 1 + alpha
    b = [(1 + cos) / 2 / a0, -(1 + cos) / a0, (1 + cos) / 2 / a0]
    a = [-2 * cos / a0, (1 - alpha) / a0]
    y = np.zeros_like(x)
    x1 = x2 = y1 = y2 = 0.0
    for i, v in enumerate(x):
        out = b[0] * v + b[1] * x1 + b[2] * x2 - a[0] * y1 - a[1] * y2
        x2, x1, y2, y1 = x1, v, y1, out
        y[i] = out
    return y


def ramp(n):
    return 0.5 - 0.5 * np.cos(np.linspace(0, math.pi, n))


def cut(src, start, fade, end, peak):
    x = high_pass(read(SOUNDS / 'src' / src))
    ms = RATE // 1000
    x = x[start * ms:end * ms].copy()
    x[:ms] *= ramp(ms)
    x[(fade - start) * ms:] *= ramp((end - fade) * ms)[::-1]
    return x * (10 ** (peak / 20) / np.abs(x).max())


def write(path, x):
    with wave.open(str(path), 'wb') as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(np.round(x * 32767).astype('<i2').tobytes())


def main():
    for line in (SOUNDS / 'sounds.txt').read_text().splitlines():
        if not line.strip() or line.startswith('#'):
            continue
        name, src, start, fade, end, peak = line.split()
        x = cut(src, int(start), int(fade), int(end), float(peak))
        write(SOUNDS / f'{name}.wav', x)
        print(f'{name}.wav  {len(x) * 1000 // RATE} ms  peak {peak} dBFS')


if __name__ == '__main__':
    main()
