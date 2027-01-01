#!/usr/bin/env python3
"""CC0-1.0: synthetic ATRAC3 test bitstreams authored for this stage.

No recorded/game audio is used. Bit-field facts are cross-checked against
PSP hardware test descriptions and the official FFmpeg ATRAC3 decoder.
The encoder deliberately covers only one no-gain/no-tone constant-coded band.
It is a fixture writer, not a general ATRAC encoder or a decoder port.
"""
from pathlib import Path
import argparse
import json
import struct
import subprocess

BLOCK = 384
FRAMES = 32
RATE = 44100
CHANNELS = 2
FRAME_SAMPLES = 1024
DELAY = 69


def unit(frame, channel):
    fields = [(0x28, 6), (0, 2), (0, 3), (0, 5), (0, 5), (1, 1),
              (7, 3), (40, 6)]
    # Different deterministic channel spectra and successive frames.
    for index in range(8):
        coefficient = ((frame * 3 + channel * 11 + index * 7) % 31) - 15
        fields.append((coefficient & 63, 6))
    bits = ''.join(f'{value:0{width}b}' for value, width in fields)
    bits += '0' * (192 * 8 - len(bits))
    return int(bits, 2).to_bytes(192, 'big')


def chunk(tag, data):
    return tag + struct.pack('<I', len(data)) + data + bytes(len(data) & 1)


def wave_file(data, with_fact):
    extra = struct.pack('<HIHHHH', 1, 0x1000, 0, 0, 1, 0)
    fmt = struct.pack('<HHIIHHH', 0x270, CHANNELS, RATE,
                      (BLOCK * RATE + 512) // FRAME_SAMPLES, BLOCK, 0, len(extra)) + extra
    body = b'WAVE' + chunk(b'fmt ', fmt)
    if with_fact:
        valid = FRAMES * FRAME_SAMPLES - FRAME_SAMPLES - DELAY
        body += chunk(b'fact', struct.pack('<II', valid, FRAME_SAMPLES))
    body += chunk(b'data', data)
    return b'RIFF' + struct.pack('<I', len(body)) + body


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path, help='output directory; use a temporary directory')
    parser.add_argument('--ffmpeg', help='optional independent FFmpeg CLI for PCM oracle generation')
    args = parser.parse_args()
    ROOT = args.output
    ROOT.mkdir(parents=True, exist_ok=True)
    data = b''.join(unit(frame, 0) + unit(frame, 1) for frame in range(FRAMES))
    (ROOT / 'own-at3.at3').write_bytes(wave_file(data, True))
    (ROOT / 'own-at3-raw.wav').write_bytes(wave_file(data, False))
    (ROOT / 'own-at3-blocks.bin').write_bytes(data)
    command = [args.ffmpeg or 'ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', '-i',
               str(ROOT / 'own-at3-raw.wav'), '-c:a', 'pcm_s16le', '-f', 's16le',
               str(ROOT / 'own-at3-full.pcm')]
    if args.ffmpeg:
        subprocess.run(command, check=True, timeout=30)
        pcm = (ROOT / 'own-at3-full.pcm').read_bytes()
        assert len(pcm) == FRAMES * FRAME_SAMPLES * CHANNELS * 2, len(pcm)
        assert any(pcm), 'Fixture must exercise real nonzero samples'
        (ROOT / 'own-at3-guest.pcm').write_bytes(pcm[(FRAME_SAMPLES + DELAY) * CHANNELS * 2:])
    (ROOT / 'own-at3.json').write_text(json.dumps({
        'license': 'CC0-1.0', 'codec': 'atrac3', 'channels': CHANNELS,
        'sample_rate': RATE, 'block_align': BLOCK, 'frames': FRAMES,
        'samples_per_frame': FRAME_SAMPLES, 'priming_samples': FRAME_SAMPLES + DELAY,
        'guest_samples': FRAMES * FRAME_SAMPLES - FRAME_SAMPLES - DELAY,
        'oracle_command': command,
    }, indent=2) + '\n')
    print('Own synthetic nonzero ATRAC3 fixture:', ROOT / 'own-at3.at3')
