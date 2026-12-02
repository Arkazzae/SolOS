#!/usr/bin/env python3
"""Fetch SingleStepTests/65816 and pack a dependency-free Rust test fixture.

Usage: ./fetch.sh [cases-per-opcode-and-mode], default 1000, maximum 10000.
Streaming stops after that many cases instead of downloading the entire
3 GB corpus. MVN/MVP have only 100 cases per mode upstream.
Source/license: https://github.com/SingleStepTests/65816 (MIT).
"""

import concurrent.futures
import json
import pathlib
import struct
import sys
import time
import urllib.request

REVISION = "307c63f5673c8c6b861c52f71ddb89212a227480"
BASE = f"https://raw.githubusercontent.com/SingleStepTests/65816/{REVISION}/v1"
LIMIT = int(sys.argv[1]) if len(sys.argv) > 1 else 1000
if not 1 <= LIMIT <= 10000:
    sys.exit("case count must be 1..10000")


def state(s):
    out = struct.pack("<6H4B", *(s[k] for k in ("a", "x", "y", "s", "d", "pc", "dbr", "pbr", "p", "e")))
    out += struct.pack("<I", len(s["ram"]))
    for addr, value in s["ram"]:
        out += struct.pack("<IB", addr, value)
    return out


def cases(response):
    decoder = json.JSONDecoder()
    buf = ""
    while True:
        chunk = response.read(65536).decode("utf-8")
        buf += chunk
        while True:
            buf = buf.lstrip(" \r\n\t,[")
            if not buf or buf.startswith("]"):
                break
            try:
                case, end = decoder.raw_decode(buf)
            except json.JSONDecodeError:
                break
            yield case
            buf = buf[end:]
        if not chunk:
            if buf.strip() not in ("", "]"):
                raise ValueError("truncated JSON from upstream")
            return


def fetch(name):
    for attempt in range(4):
        try:
            out = bytearray()
            count = 0
            with urllib.request.urlopen(f"{BASE}/{name}.json", timeout=60) as response:
                for case in cases(response):
                    label = case["name"].encode()
                    out += struct.pack("<B", len(label)) + label
                    out += state(case["initial"]) + state(case["final"])
                    # WAI/STP append a high-impedance marker, not a cycle.
                    out += struct.pack("<I", sum(a is not None for a, _, _ in case["cycles"]))
                    writes = [(a, v) for a, v, flags in case["cycles"]
                              if flags[3] == "w" and flags[:3] != "---"]
                    out += struct.pack("<I", len(writes))
                    for addr, value in writes:
                        out += struct.pack("<IB", addr, value)
                    count += 1
                    if count >= LIMIT:
                        break
            return name, count, out
        except Exception:
            if attempt == 3:
                raise
            time.sleep(attempt + 1)


def main():
    names = [f"{opcode:02x}.{mode}" for opcode in range(256) for mode in ("e", "n")]
    output = pathlib.Path(__file__).with_name("65816.bin")
    total = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        # map preserves opcode order, making the fixture reproducible.
        with output.with_suffix(".tmp").open("wb") as f:
            f.write(b"SOL816\x01")
            for index, (name, count, data) in enumerate(pool.map(fetch, names), 1):
                f.write(data)
                total += count
                if index % 32 == 0:
                    print(f"{index}/512 files, {total} cases", flush=True)
    output.with_suffix(".tmp").replace(output)
    print(f"{output}: {total} cases, {output.stat().st_size} bytes; upstream {REVISION}")


if __name__ == "__main__":
    main()
