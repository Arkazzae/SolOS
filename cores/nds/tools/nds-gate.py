#!/usr/bin/env python3
"""Byte-for-byte picture gate for the Nintendo DS core.

Runs the two commercial images the project has with fixed button and touch
scripts, snapshots a picture every 250 frames and compares the MD5 of each
picture with a stored baseline. A speed change must leave every picture
identical; a change that is meant to alter pictures updates the baseline
(--update) after the new pictures have been looked at.

  python3 cores/nds/tools/nds-gate.py /path/to/roms/nds [--runner PATH] [--out DIR]
                            [--baseline FILE] [--update] [--runner-arg ARG]...
  python3 cores/nds/tools/nds-gate.py /games/nds-test --ssh root@BOARD --runner PATH
  python3 cores/nds/tools/nds-gate.py /path/to/roms/nds --gameplay --realtime

--gameplay runs a longer local check with a fresh cartridge save and a
second cold boot for each game. It uses its own picture baseline.

--realtime runs the games serially, requires at least 60 fps per run and
allows up to 1% of frames above 16.7 ms. Use native hardware for timings.

The images are found by name (Scribblenauts or scribble, Pokemon - Black
Version 2 or pokemon-b2) in the folder; a missing one is skipped. With --ssh
the folder is on that host: the runner (built for it) is copied to --remote-dir
there, both games run there and only the pictures' hashes come back. The hashes
are of pictures only: no game data is stored.
"""
import argparse
import hashlib
import re
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]

GAMES = {
    "scribble": {
        "match": ("Scribblenauts", "scribble"),
        "frames": 4000,
        "args": [
            "--press", "start@600:6", "--press", "a@700:6",
            "--touch", "128,50@900:6", "--touch", "128,50@1000:6", "--touch", "128,50@1100:6",
            "--touch", "128,50@1800:6", "--touch", "128,50@2100:6", "--touch", "128,50@2400:6",
            "--press", "a@2600:6", "--press", "a@2900:6", "--press", "a@3200:6",
            "--press", "start@3500:6", "--touch", "128,96@3700:6",
        ],
    },
    "b2": {
        "match": ("Pokemon - Black Version 2", "pokemon-b2"),
        "frames": 3000,
        "args": [
            "--press", "start@1000:6", "--press", "a@1300:6", "--press", "a@1500:6",
            "--press", "start@1700:6", "--press", "a@1900:6", "--press", "a@2100:6",
            "--press", "a@2300:6", "--press", "a@2500:6", "--press", "a@2700:6",
        ],
    },
}


def presses(button, first, last):
    return [arg for frame in range(first, last + 1, 30) for arg in ("--press", f"{button}@{frame}")]


def touches(*points):
    return [arg for x, y, frame in points for arg in ("--touch", f"{x},{y}@{frame}")]


SELECT_SCRIBBLE = ["--press", "start@600", "--press", "a@700",
                   *touches((128, 50, 900), (128, 50, 1000), (128, 50, 1100), (128, 183, 2700))]

# (save bytes, frames to play, input, frames after reboot, input after reboot)
PLAY = {
    # Create a profile, enter University 0-1 and follow the camera tutorial.
    # After restart, show the named slot on the profile screen.
    "scribble": (256 << 10, 5000, [
        *SELECT_SCRIBBLE,
        *touches((61, 91, 2800), (68, 98, 3010), (204, 64, 3050), (218, 98, 3090),
                 (242, 178, 3150), (60, 85, 3360), (128, 174, 3810), (128, 154, 4210),
                 (128, 96, 4440), (128, 96, 4515), (128, 96, 4600)),
        "--touch", "212,136@4715:70", "--touch", "128,95@4890",
    ], 2800, SELECT_SCRIBBLE),
    # Start a new game, walk across the room, open the menu
    # and save. Continue from the cartridge in a new process.
    "b2": (512 << 10, 13420, [
        *presses("a", 1000, 12000), "--press", "down@12020:80", "--press", "left@12150:45",
        "--press", "x@12340", "--touch", "60,85@12450", "--press", "a@12590", "--press", "a@12840",
    ], 3200, presses("a", 1000, 1800)),
}


def check_speed(args, name, log, frames):
    if not args.realtime:
        return
    speed = re.search(r"^(\d+) frames in [\d.]+ s \(([\d.]+) fps\)", log, re.M)
    times = re.search(r"^frame times ms: .*over 16\.7 ms: (\d+), .* of (\d+)$", log, re.M)
    if not speed or not times or int(speed[1]) != frames or int(times[2]) != frames:
        print(f"{name}: incomplete timing data")
        args.slow.append(name)
        return
    print(f"{name}: {speed[2]} fps, {times[0]}", flush=True)
    if float(speed[2]) < 60 or 100 * int(times[1]) > frames:
        args.slow.append(name)


def run_gameplay(args, runner):
    args.out.mkdir(parents=True, exist_ok=True)
    hashes = {}
    for tag, (size, frames, inputs, reboot, resume) in PLAY.items():
        found = sorted(p for p in args.roms.glob("*.nds") if matches(GAMES[tag], p.name))
        if not found:
            print(f"{tag}: no image in {args.roms}; skipped")
            continue
        # Never pass the runner a user's existing save, even on a repeated run.
        with tempfile.TemporaryDirectory(dir=args.out) as temp:
            save = Path(temp) / "card.sav"
            for stage, count, events in [("play", frames, inputs), ("reload", reboot, resume)]:
                picture = args.out / f"{tag}-{stage}.ppm"
                cmd = [runner, found[0], str(count), picture, *args.runner_arg, "--save", save, *events]
                with picture.with_suffix(".log").open("w") as log:
                    result = subprocess.run(cmd, stderr=log)
                if result.returncode or not save.exists() or save.stat().st_size != size:
                    print(f"{tag} {stage}: failed run or wrong save size; see {log.name}")
                    return None
                check_speed(args, f"{tag}-{stage}", picture.with_suffix(".log").read_text(), count)
                hashes[picture.name] = hashlib.md5(picture.read_bytes()).hexdigest()
                print(f"{tag} {stage}: {count} frames, {size} save bytes", flush=True)
    return hashes


def matches(game, name):
    return name.endswith(".nds") and any(m in name for m in game["match"])


def run_local(args, runner):
    args.out.mkdir(parents=True, exist_ok=True)
    jobs = []
    for tag, game in GAMES.items():
        found = sorted(p for p in args.roms.glob("*.nds") if matches(game, p.name))
        if not found:
            print(f"{tag}: no image matching {game['match']!r} in {args.roms}; skipped")
            continue
        for old in args.out.glob(f"{tag}-0*.ppm"):
            old.unlink()
        log = open(args.out / f"{tag}.log", "w")
        cmd = [str(runner), str(found[0]), str(game["frames"]), str(args.out / f"{tag}.ppm"), "250",
               *args.runner_arg, *game["args"]]
        proc = subprocess.Popen(cmd, stderr=log, stdout=subprocess.DEVNULL)
        if args.realtime:
            proc.wait()
        jobs.append((tag, proc, log))
    hashes = {}
    for tag, proc, log in jobs:
        proc.wait()
        log.close()
        if proc.returncode != 0:
            print(f"{tag}: runner exited {proc.returncode}; see {args.out / (tag + '.log')}")
            return None
        for ppm in [*sorted(args.out.glob(f"{tag}-0*.ppm")), args.out / f"{tag}.ppm"]:
            hashes[ppm.name] = hashlib.md5(ppm.read_bytes()).hexdigest()
        report = (args.out / f"{tag}.log").read_text()
        check_speed(args, tag, report, GAMES[tag]["frames"])
        speed = [line for line in report.splitlines() if " frames in " in line]
        print(f"{tag}: {len(hashes)} pictures so far; {speed[-1] if speed else ''}")
    return hashes


def run_remote(args, runner):
    ssh = ["ssh", "-o", "ConnectTimeout=20", args.ssh]
    remote = f"{args.remote_dir}/gate"
    names = subprocess.run([*ssh, f"ls -1 {shlex.quote(str(args.roms))}"], capture_output=True, text=True).stdout.splitlines()
    subprocess.run([*ssh, f"mkdir -p {remote} && cat > {remote}/run-nds && chmod +x {remote}/run-nds"],
                   stdin=open(runner, "rb"), check=True)
    jobs = []
    for tag, game in GAMES.items():
        found = sorted(n for n in names if matches(game, n))
        if not found:
            print(f"{tag}: no image matching {game['match']!r} in {args.ssh}:{args.roms}; skipped")
            continue
        cmd = [f"{remote}/run-nds", f"{args.roms}/{found[0]}", str(game["frames"]), f"{remote}/{tag}.ppm", "250",
               *args.runner_arg, *game["args"]]
        script = (f"cd {remote} && rm -f {tag}-0*.ppm {tag}.ppm && {' '.join(map(shlex.quote, cmd))} 2>{tag}.log"
                  f" && md5sum {tag}-0*.ppm {tag}.ppm && grep -h ' frames in \\|jit:\\|frame times ms:' {tag}.log")
        proc = subprocess.Popen([*ssh, script], stdout=subprocess.PIPE, text=True)
        jobs.append((tag, proc, proc.communicate()[0] if args.realtime else None))
    hashes = {}
    for tag, proc, out in jobs:
        if out is None:
            out, _ = proc.communicate()
        if proc.returncode != 0:
            print(f"{tag}: runner failed on {args.ssh}; see {remote}/{tag}.log there")
            return None
        check_speed(args, tag, out, GAMES[tag]["frames"])
        for line in out.splitlines():
            parts = line.split()
            if len(parts) == 2 and parts[1].endswith(".ppm"):
                hashes[parts[1]] = parts[0]
            elif line.strip() and not (args.realtime and line.startswith("frame times ms:")):
                print(f"{tag}: {line.strip()}")
    return hashes


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("roms", type=Path, help="folder with the .nds images (on --ssh's host with --ssh)")
    ap.add_argument("--runner", type=Path, help="built run-nds (default: build the release example)")
    ap.add_argument("--runner-arg", action="append", default=[], help="extra runner argument, e.g. --jit")
    ap.add_argument("--out", type=Path, default=ROOT / "target/nds-gate", help="pictures and logs, outside the ROM folder")
    ap.add_argument("--ssh", help="run on this host (user@address) instead of here")
    ap.add_argument("--remote-dir", default="/tmp/nds", help="working folder on --ssh's host")
    ap.add_argument("--gameplay", action="store_true", help="play, save and cold boot again (local runner only)")
    ap.add_argument("--realtime", action="store_true", help="run serially and require 60 fps and 99% of frames within 16.7 ms")
    ap.add_argument("--baseline", type=Path)
    ap.add_argument("--update", action="store_true", help="write the pictures' hashes as the new baseline")
    args = ap.parse_args()
    args.slow = []
    if args.realtime:
        if args.update:
            ap.error("--realtime checks the existing baseline and cannot update it")
        args.runner_arg.append("--frame-times")
    if args.gameplay and args.ssh:
        ap.error("--gameplay requires a local runner")
    if args.baseline is None:
        args.baseline = Path(__file__).resolve().parent / ("nds-gameplay.baseline" if args.gameplay else "nds-gate.baseline")

    runner = args.runner
    if runner is None:
        if args.ssh:
            print("--ssh needs --runner built for that host")
            return 2
        subprocess.run(["cargo", "build", "--release", "-p", "nds", "--example", "run-nds"], cwd=ROOT, check=True)
        runner = ROOT / "target/release/examples/run-nds"
    run = run_gameplay if args.gameplay else run_remote if args.ssh else run_local
    hashes = run(args, runner)
    if hashes is None:
        return 2
    if not hashes or (args.update and len({name.split("-")[0] for name in hashes if "-" in name}) != len(GAMES)):
        print("no games ran or an update was requested without both images")
        return 2

    text = "".join(f"{h}  {name}\n" for name, h in sorted(hashes.items()))
    if args.update:
        args.baseline.write_text(text)
        print(f"baseline written: {args.baseline} ({len(hashes)} pictures)")
        return 0
    if not args.baseline.exists():
        print(f"no baseline at {args.baseline}; run with --update to create it")
        return 2
    base = dict(line.split()[::-1] for line in args.baseline.read_text().splitlines() if line.strip())
    ran = {name.split("-")[0].removesuffix(".ppm") for name in hashes}
    base = {n: h for n, h in base.items() if n.split("-")[0].removesuffix(".ppm") in ran}
    changed = sorted(n for n in hashes if base.get(n) != hashes[n])
    missing = sorted(set(base) - set(hashes))
    if changed or missing:
        for n in changed:
            print(f"DIFFERENT {n}")
        for n in missing:
            print(f"MISSING   {n}")
        return 1
    print(f"all {len(hashes)} pictures identical to the baseline")
    if args.slow:
        print("real-time target missed: " + ", ".join(args.slow))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
