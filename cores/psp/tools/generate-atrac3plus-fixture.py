#!/usr/bin/env python3
"""CC0-1.0: a synthetic ATRAC3plus test stream written for the decoder's tests, and its expected samples.

No recorded or game audio is used: the frames are made up here, mono channel units whose word lengths,
scale factors and code tables are coded directly and whose spectrum is Huffman-coded with the format's
codebooks (read from src/atrac3plus/tables.rs), with power compensation and window shapes changing from
frame to frame. It is a fixture writer, not an ATRAC3plus encoder.

The expected samples are FFmpeg's decoding of the stream (`ffmpeg -i fixture.at3 -f s16le`), the reference
the decoder is checked against.

Usage: python3 cores/psp/tools/generate-atrac3plus-fixture.py   (needs ffmpeg)
"""

import re
import struct
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TABLES = ROOT / "src/atrac3plus/tables.rs"
OUT = ROOT / "tests/fixtures/atrac3plus"
FRAMES = 12
BLOCK = 0x118
RATE = 44100


def table(source, name):
    match = re.search(r"const " + name + r":[^=]*= \[(.*?)\];\n", source, re.S)
    return [int(x) for x in re.findall(r"-?\d+", match.group(1))]


def rows(values, width):
    return [values[i:i + width] for i in range(0, len(values), width)]


class Writer:
    def __init__(self):
        self.bits = []

    def put(self, value, count):
        for i in reversed(range(count)):
            self.bits.append(value >> i & 1)

    def code(self, entry):
        code, length = entry
        self.put(code, length)

    def bytes(self, size):
        assert len(self.bits) <= size * 8, (len(self.bits), size)
        padded = self.bits + [0] * (size * 8 - len(self.bits))
        return bytes(int("".join(map(str, padded[i:i + 8])), 2) for i in range(0, size * 8, 8))


def codebook(counts, symbols):
    """Symbol -> (code, length), codes assigned canonically as the decoder reads them."""
    lengths = [length + 1 for length, n in enumerate(counts) for _ in range(n)]
    book, code, previous = {}, 0, lengths[0]
    for length, symbol in zip(lengths, symbols):
        code <<= length - previous
        previous = length
        book.setdefault(symbol, (code, length))
        code += 1
    return book


def main():
    source = TABLES.read_text()
    cbs = rows(table(source, "SPECTRA_CBS"), 12)
    xlats = table(source, "SPECTRA_XLATS")
    tabs = rows(table(source, "SPECTRA_TABS"), 4)
    spec_pos = table(source, "QU_TO_SPEC_POS")
    qu_to_subband = table(source, "QU_TO_SUBBAND")
    powgrps = table(source, "SUBBAND_TO_NUM_POWGRPS")
    # The codebooks in order, a negative first count reusing another's.
    books, built = [], 0
    for counts in cbs:
        if counts[0] < 0:
            books.append(books[-counts[0]])
        else:
            n = sum(counts)
            books.append(codebook(counts, xlats[built:built + n]))
            built += n
    # Table set A (type 0), code table 0, word length 4: one 3-bit magnitude a code, a sign bit after it.
    wordlen, code_table = 4, 0
    index = (0 * 8 + code_table) * 7 + wordlen - 1
    group, per_code, width, signed = tabs[index]
    assert (group, per_code, width, signed) == (1, 1, 3, 0), tabs[index]
    book = books[index]
    quant_units = 12
    frames = []
    for frame in range(FRAMES):
        w = Writer()
        w.put(0, 1)  # frame header
        w.put(0, 2)  # mono unit
        w.put(quant_units - 1, 5)
        w.put(0, 1)  # not muted
        w.put(0, 2)  # word lengths coded directly
        used = [1 if (qu + frame) % 5 else 0 for qu in range(quant_units)]
        used[0] = 1
        for qu in range(quant_units):
            w.put(wordlen if used[qu] else 0, 3)
        used_quant_units = max(i for i in range(quant_units) if used[i]) + 1
        coded_subbands = qu_to_subband[used_quant_units - 1] + 1
        w.put(0, 2)  # scale factors coded directly
        for qu in range(used_quant_units):
            w.put(28 + (qu * 3 + frame) % 12, 6)
        w.put(1, 1)  # the full code table list
        w.put(0, 1)  # table type 0
        w.put(0, 2)  # code tables coded directly
        w.put(0, 1)  # one for each used quant unit
        for qu in range(used_quant_units):
            if used[qu]:
                w.put(code_table, 3)
        for qu in range(used_quant_units):
            if not used[qu]:
                continue
            for i in range(spec_pos[qu], spec_pos[qu + 1]):
                magnitude = (i * 7 + frame * 3 + qu) % 9
                magnitude = magnitude if magnitude < 8 and magnitude in book and (i + frame) % 3 == 0 else 0
                w.code(book[magnitude])
                if magnitude:
                    w.put((i + frame) & 1, 1)  # sign
        if used_quant_units > 2:
            for group_index in range(powgrps[coded_subbands - 1]):
                w.put(15 if frame % 3 == 0 else 6 + group_index, 4)
        # Window shapes: none steep, all steep, or alternating.
        if frame % 3 == 0:
            w.put(0, 1)
        elif frame % 3 == 1:
            w.put(1, 1)
            w.put(0, 1)
        else:
            w.put(1, 1)
            w.put(1, 1)
            for sb in range(qu_to_subband[quant_units - 1] + 1):
                w.put(sb & 1, 1)
        w.put(0, 1)  # no gain control
        w.put(0, 1)  # no tones
        w.put(0, 1)  # no noise
        w.put(3, 2)  # end of the units
        frames.append(w.bytes(BLOCK))
    data = b"".join(frames)
    guid = bytes.fromhex("bfaa23e958cb7144a119fffa01e4ce62")
    fmt = struct.pack("<HHIIHHHHI", 0xFFFE, 1, RATE, BLOCK * RATE // 2048, BLOCK, 0, 34, 2048, 4) + guid
    fmt += bytes(12)
    body = b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(data)) + data
    OUT.mkdir(parents=True, exist_ok=True)
    stream = OUT / "synthetic.at3"
    stream.write_bytes(b"RIFF" + struct.pack("<I", len(body)) + body)
    expected = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(stream), "-f", "s16le", "-"], check=True, capture_output=True
    ).stdout
    (OUT / "synthetic.s16").write_bytes(expected)
    (OUT / "LICENSE").write_text(
        "synthetic.at3 and synthetic.s16 were written by cores/psp/tools/generate-atrac3plus-fixture.py, with\n"
        "no recorded audio: CC0-1.0. synthetic.s16 is FFmpeg's decoding of synthetic.at3.\n"
    )
    print(f"{stream}: {FRAMES} frames of {BLOCK} bytes; expected {len(expected) // 2} samples")


if __name__ == "__main__":
    main()
