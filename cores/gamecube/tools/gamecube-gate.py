#!/usr/bin/env python3
"""Byte-for-byte picture gate for the GameCube core.

Runs seven scenes (two cold boots and five save states of games being played)
with a picture every 10 fields and compares the MD5 of each picture with a
stored baseline. A speed change must leave every picture identical; a change
that is meant to alter pictures updates the baseline (--update) after the new
pictures have been looked at.

  python3 cores/gamecube/tools/gamecube-gate.py DISCS STATES [--runner PATH] [--out DIR] [--jit]
                                 [--baseline FILE] [--update]

DISCS holds luigi.rvz, melee.rvz, mgolf.rvz and mp5.rvz; STATES the save states
sol-gc-*.state named below. Both are the user's own data and stay out of the
repository. The baseline contains only picture hashes.
"""
import argparse
import concurrent.futures
import hashlib
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]

# Name: disc, save state (None for a cold boot), instruction budget.
SCENES = {
    "golf": ("mgolf.rvz", "sol-gc-mgolf-hole.state", 400_000_000),
    "golf1700": ("mgolf.rvz", "sol-gc-mgolf-1700.state", 400_000_000),
    "mp5": ("mp5.rvz", "sol-gc-mp5-files.state", 400_000_000),
    "luigi": ("luigi.rvz", None, 600_000_000),
    "melee": ("melee.rvz", None, 700_000_000),
    "meleematch": ("melee.rvz", "sol-gc-melee-match.state", 150_000_000),
    "luigifoyer": ("luigi.rvz", "sol-gc-luigi-foyer.state", 150_000_000),
}


def run_scene(name, args, out):
    disc, state, budget = SCENES[name]
    folder = out / name
    folder.mkdir(parents=True, exist_ok=True)
    command = [str(args.runner), "--fill-threads", "2", "--frame-every", "10", "--frame", str(folder / "f.ppm")]
    if args.jit:
        command.append("--jit")
    if state:
        command += ["--load-state", str(args.states / state)]
    command += [str(args.discs / disc), str(budget)]
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return {f"{name}/{path.name}": hashlib.md5(path.read_bytes()).hexdigest() for path in sorted(folder.glob("*.ppm"))}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("discs", type=Path)
    parser.add_argument("states", type=Path)
    parser.add_argument("--runner", type=Path, default=ROOT / "target/release/examples/run-gamecube")
    parser.add_argument("--jit", action="store_true", help="use native blocks for the same reference frames")
    parser.add_argument("--out", type=Path, help="keep the pictures here (a temporary folder otherwise)")
    parser.add_argument("--baseline", type=Path, default=Path(__file__).with_suffix(".baseline"))
    parser.add_argument("--update", action="store_true", help="write the pictures' hashes as the new baseline")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory() as temporary:
        out = args.out or Path(temporary)
        with concurrent.futures.ThreadPoolExecutor(len(SCENES)) as pool:
            hashes = {}
            for result in pool.map(lambda name: run_scene(name, args, out), SCENES):
                hashes.update(result)

    if args.update:
        args.baseline.write_text("".join(f"{value}  {name}\n" for name, value in sorted(hashes.items())))
        print(f"{len(hashes)} pictures written to {args.baseline}")
        return 0

    baseline = dict(reversed(line.split()) for line in args.baseline.read_text().splitlines())
    differing = sorted(name for name in baseline.keys() | hashes.keys() if baseline.get(name) != hashes.get(name))
    for scene in SCENES:
        wrong = [name for name in differing if name.startswith(scene + "/")]
        total = sum(name.startswith(scene + "/") for name in baseline)
        print(f"{scene}: {'ok' if not wrong else f'{len(wrong)} of {total} pictures differ'}")
    print(f"{len(baseline) - len(differing)} of {len(baseline)} pictures match" if differing else f"all {len(baseline)} pictures match")
    return 1 if differing else 0


sys.exit(main())
