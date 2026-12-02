#!/usr/bin/env python3
"""Reads a solui --trace: the frames that came late (a flip more than one
refresh after the one before, for a frame drawn in motion, not after a rest)
and the slowest frames to build, each with the press before it and its
screen; the slowest presses to take and pictures to put in the atlas; the
CPU's time for a frame over the run; the memory in use and the files open
from the start to the end, which grow when something leaks; the games run.

  tools/trace.py TRACE [--ms N]

--ms is the CPU time a frame is listed from (10 ms)."""

import argparse
import statistics

REFRESH = 1000 / 60


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('trace')
    parser.add_argument('--ms', type=float, default=10.0)
    opts = parser.parse_args()

    frames, late, memory, plays, presses, pictures = [], [], [], [], [], []
    press, screen, rested = None, '-', True
    for line in open(opts.trace):
        parts = line.split()
        if len(parts) < 2:
            continue
        t, kind, rest = float(parts[0]), parts[1], parts[2:]
        if kind == 'press':
            press = (t, rest[0])
            if len(rest) > 1:
                presses.append((t, float(rest[1]), rest[0], screen, ' '.join(rest[2:])))
        elif kind == 'pictures':
            pictures.append((t, float(rest[0]), screen))
        elif kind == 'frame':
            cpu, render, screen = float(rest[1]), float(rest[3]), rest[4]
            rested = 'after-rest' in rest
            frames.append((t, cpu, render, screen, press))
        elif kind == 'flip' and rest[0] != '-':
            # The flip of the frame before it: late if that one was drawn in
            # motion and a refresh or more went by.
            gap = float(rest[0])
            if not rested and gap > 1.5 * REFRESH:
                late.append((t, gap, screen, press))
        elif kind == 'memory':
            memory.append((t, int(rest[0]), int(rest[3])))
        elif kind in ('play', 'back'):
            plays.append((t, kind, ' '.join(rest)))
            rested = True

    def before(p, t):
        return f'{p[1]} {t - p[0]:.0f} ms before' if p else '-'

    if frames:
        cpus = sorted(f[1] for f in frames)
        renders = sorted(f[2] for f in frames)
        print(f'{len(frames)} frames over {(frames[-1][0] - frames[0][0]) / 1000:.0f} s')
        print(f'  CPU a frame: median {statistics.median(cpus):.2f} ms, 95% {cpus[int(len(cpus) * 0.95)]:.2f}, '
              f'max {cpus[-1]:.2f}; with handing it to the GPU, max {renders[-1]:.2f}')
    print(f'{len(late)} late flips (a refresh or more missed):')
    for t, gap, scr, p in sorted(late, key=lambda x: -x[1])[:15]:
        print(f'  {t / 1000:8.2f} s  {gap:6.1f} ms  {scr:<12} after {before(p, t)}')
    slow = [f for f in frames if f[1] >= opts.ms]
    print(f'{len(slow)} frames of {opts.ms:g} ms or more of CPU:')
    for t, cpu, render, scr, p in sorted(slow, key=lambda x: -x[1])[:15]:
        print(f'  {t / 1000:8.2f} s  {cpu:6.2f} ms  {scr:<12} after {before(p, t)}')
    print(f'{len(presses)} presses; the slowest to take (the screen built and laid out again):')
    for t, ms, action, scr, parts in sorted(presses, key=lambda x: -x[1])[:8]:
        print(f'  {t / 1000:8.2f} s  {ms:6.2f} ms  {action:<10} on {scr:<10} {parts}')
    if pictures:
        print(f'pictures put in the atlas {len(pictures)} times, at most {max(p[1] for p in pictures):.2f} ms:')
        for t, ms, scr in sorted(pictures, key=lambda x: -x[1])[:5]:
            print(f'  {t / 1000:8.2f} s  {ms:6.2f} ms  {scr}')
    if memory:
        kb = [m[1] for m in memory]
        files = [m[2] for m in memory]
        print(f'memory: {kb[0]} KB at first, {kb[-1]} KB at the end, {max(kb)} KB at most; '
              f'files open: {files[0]}, {files[-1]}, at most {max(files)}')
    if plays:
        backs = [p for p in plays if p[1] == 'back']
        print(f'games run: {len(backs)}, failed: {sum(1 for p in backs if p[2] != "ok")}')


if __name__ == '__main__':
    main()
