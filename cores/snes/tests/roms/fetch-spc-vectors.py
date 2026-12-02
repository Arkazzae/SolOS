#!/usr/bin/env python3
"""SingleStepTests/spc700 v1 (MIT), pinned, all 256000 instruction vectors."""
import concurrent.futures
import json
import pathlib
import struct
import time
import urllib.request

REVISION = "67d15f492b2740964abd4efd1229e0ec9c342228"
BASE = f"https://raw.githubusercontent.com/SingleStepTests/spc700/{REVISION}/v1"


def memory(entries):
    return struct.pack("<I", len(entries)) + b"".join(struct.pack("<HB", a, v) for a, v in entries)


def state(s):
    return struct.pack("<H5B", *(s[k] for k in ("pc", "a", "x", "y", "sp", "psw"))) + memory(s["ram"])


def fetch(opcode):
    for attempt in range(4):
        try:
            with urllib.request.urlopen(f"{BASE}/{opcode:02x}.json", timeout=60) as response:
                cases = json.load(response)
            out = bytearray()
            for case in cases:
                label = case["name"].encode()
                out += struct.pack("<B", len(label)) + label
                out += state(case["initial"]) + state(case["final"])
                out += struct.pack("<I", len(case["cycles"]))
                out += memory([(a, v) for a, v, kind in case["cycles"] if kind == "write"])
            return len(cases), out
        except Exception:
            if attempt == 3:
                raise
            time.sleep(attempt + 1)


def main():
    output = pathlib.Path(__file__).with_name("spc700.bin")
    total = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        with output.with_suffix(".tmp").open("wb") as f:
            f.write(b"SOLSPC\x01")
            for index, (count, data) in enumerate(pool.map(fetch, range(256)), 1):
                f.write(data)
                total += count
                if index % 32 == 0:
                    print(f"{index}/256 files, {total} cases", flush=True)
    output.with_suffix(".tmp").replace(output)
    print(f"{output}: {total} cases; upstream {REVISION}")


if __name__ == "__main__":
    main()
