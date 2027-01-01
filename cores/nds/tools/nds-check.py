#!/usr/bin/env python3
"""Read-only Nintendo DS ROM smoke checks; startup does not verify gameplay.

Examples:
  python3 cores/nds/tools/nds-check.py /Volumes/media/roms/nds --frames 300
  python3 cores/nds/tools/nds-check.py game.nds other.nds --out /tmp/nds-check
  python3 cores/nds/tools/nds-check.py games/ --runner target/release/examples/run-nds --wav

Only uncompressed .nds/.srl files are discovered in directories. Explicit
files are passed unchanged to the runner. No BIOS or ROM is bundled/copied.
"""

import argparse
from array import array
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import wave


ROOT = Path(__file__).resolve().parents[3]
SCRIPT = Path(__file__).resolve()


def bounded(command, timeout, **kwargs):
    """Bound a process and its runner child, including blocked NAS reads."""
    process = subprocess.Popen(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        errors="replace",
        start_new_session=os.name == "posix",
        **kwargs,
    )
    try:
        stdout, stderr = process.communicate(timeout=timeout)
        return process.returncode, stdout, stderr, False
    except subprocess.TimeoutExpired:
        if os.name == "posix":
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        else:
            process.kill()
        try:
            stdout, stderr = process.communicate(timeout=2)
        except subprocess.TimeoutExpired as error:
            # A kernel NAS read can remain uninterruptible even after SIGKILL.
            # Do not wait indefinitely for it to release inherited pipes.
            stdout, stderr = error.stdout or "", error.stderr or ""
            stdout = stdout.decode(errors="replace") if isinstance(stdout, bytes) else stdout
            stderr = stderr.decode(errors="replace") if isinstance(stderr, bytes) else stderr
            for stream in (process.stdout, process.stderr):
                if stream:
                    stream.close()
        return process.returncode, stdout, stderr, True


def worker_call(config, timeout):
    return bounded([sys.executable, str(SCRIPT), "--_worker", json.dumps(config)], timeout)


def discover(config):
    images = set()
    roots = set()
    for value in config["inputs"]:
        source = Path(value).expanduser().resolve()
        if source.is_dir():
            roots.add(source)
            candidates = source.rglob("*") if config["recursive"] else source.glob("*")
            images.update(
                path.resolve() for path in candidates
                if path.suffix.lower() in {".nds", ".srl"} and path.is_file()
            )
        elif source.is_file():
            roots.add(source.parent)
            images.add(source)
        else:
            raise ValueError(f"input does not exist: {source}")
    output = Path(config["out"]).expanduser().resolve()
    if any(output.is_relative_to(root) for root in roots):
        raise ValueError("--out must be outside every input ROM directory")
    if not images:
        raise ValueError("no uncompressed Nintendo DS images found")
    return {"images": list(map(str, sorted(images))), "out": str(output)}


def inspect_header(path, hash_rom):
    with path.open("rb") as source:
        stat = os.fstat(source.fileno())
        header = source.read(0x200)
        digest = None
        if hash_rom:
            sha = hashlib.sha256(header)
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                sha.update(chunk)
            digest = sha.hexdigest()
    record = {
        "bytes": stat.st_size,
        "input_mtime_ns": stat.st_mtime_ns,
        "rom_sha256": digest,
        "header_complete": len(header) == 0x200,
    }
    if len(header) < 0x200:
        return record
    record.update({
        "title": header[:12].rstrip(b"\0").decode("ascii", errors="replace"),
        "game_code": header[12:16].decode("ascii", errors="replace"),
        "maker_code": header[16:18].decode("ascii", errors="replace"),
        "unit_code": header[0x12],
        "capacity": header[0x14],
    })
    for core, offset in [("arm9", 0x20), ("arm7", 0x30)]:
        record[core] = {
            name: int.from_bytes(header[offset + at:offset + at + 4], "little")
            for name, at in [("rom_offset", 0), ("entry_address", 4), ("ram_address", 8), ("size", 12)]
        }
    return record


def inspect_picture(path):
    data = path.read_bytes()
    # P6 permits comments between header tokens. Stop immediately after the
    # max-value delimiter: the first binary pixel may itself be whitespace.
    tokens = []
    at = 0
    while len(tokens) < 4:
        while at < len(data) and data[at] in b" \t\r\n":
            at += 1
        if at < len(data) and data[at] == ord("#"):
            newline = data.find(b"\n", at)
            if newline < 0:
                raise ValueError("unterminated PPM header comment")
            at = newline + 1
            continue
        end = at
        while end < len(data) and data[end] not in b" \t\r\n":
            end += 1
        if end == at:
            raise ValueError("incomplete PPM header")
        tokens.append(data[at:end])
        at = end
    if tokens[0] != b"P6" or tokens[3] != b"255":
        raise ValueError("runner picture must be an 8-bit binary PPM")
    width, height = int(tokens[1]), int(tokens[2])
    if (width, height) != (256, 384):
        raise ValueError(f"unexpected frame dimensions: {width}x{height}")
    if at >= len(data) or data[at] not in b" \t\r\n":
        raise ValueError("missing PPM pixel delimiter")
    at += 2 if data[at:at + 2] == b"\r\n" else 1
    pixels = data[at:]
    if len(pixels) != width * height * 3:
        raise ValueError("PPM pixel data is truncated or has trailing bytes")
    colors = lambda payload: len({payload[i:i + 3] for i in range(0, len(payload), 3)})
    half = width * (height // 2) * 3
    distinct = colors(pixels)
    return {
        "width": width, "height": height,
        "distinct_colors": distinct,
        "top_distinct_colors": colors(pixels[:half]),
        "bottom_distinct_colors": colors(pixels[half:]),
        "sha256_rgb": hashlib.sha256(pixels).hexdigest(),
        "sha256_ppm": hashlib.sha256(data).hexdigest(),
        "image_nonuniform": distinct > 1,
    }


def inspect_audio(path):
    with wave.open(str(path), "rb") as sound:
        if sound.getsampwidth() != 2 or sound.getnchannels() != 2 or sound.getcomptype() != "NONE":
            raise ValueError("runner WAV must contain signed stereo 16-bit PCM")
        rate, frames = sound.getframerate(), sound.getnframes()
        samples = array("h", sound.readframes(frames))
    if sys.byteorder != "little":
        samples.byteswap()
    return {"sample_hz": rate, "stereo_frames": frames,
            "peak": max(map(abs, samples), default=0),
            "nonzero_samples": sum(sample != 0 for sample in samples)}


def check_one(config):
    image = Path(config["image"])
    output = Path(config["out"])
    output.mkdir(parents=True, exist_ok=True)
    picture = output / "frame.ppm"
    sound = output / "audio.wav"
    # Do not mistake a previous run's artifact for this attempt's output.
    for artifact in [picture, sound]:
        artifact.unlink(missing_ok=True)
    record = {
        "file": image.name, "path": str(image),
        "frames_requested": config["frames"], "frames_completed": None,
        "exit_code": None, "successful_guest_execution": False,
        "image_nonuniform": False, "gameplay_verified": False,
        "timed_out": False, "picture": None, "audio": None,
    }
    record.update(inspect_header(image, config["hash_rom"]))
    command = [config["runner"], str(image), str(config["frames"]), str(picture)]
    if config["wav"]:
        command += ["--wav", str(sound)]
    record["command"] = command
    started = time.monotonic()
    # This child inherits the worker's process group. The parent supervises
    # the whole worker, including header hashing and runner ROM I/O.
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, errors="replace", check=False)
    record["seconds"] = round(time.monotonic() - started, 6)
    record["exit_code"] = result.returncode
    record["successful_guest_execution"] = result.returncode == 0
    record["status"] = "executed" if result.returncode == 0 else (
        "guest_fault" if "guest stopped:" in result.stderr else "runner_error"
    )
    record["stdout"] = result.stdout
    record["stderr"] = result.stderr
    match = re.search(r"(?m)^(\d+) frames in ", result.stderr)
    if match:
        record["frames_completed"] = int(match.group(1))
    if "guest stopped:" in result.stderr:
        record["guest_fault"] = next(line for line in result.stderr.splitlines() if "guest stopped:" in line)
    record["artifact_errors"] = []
    if picture.exists():
        try:
            record["picture"] = inspect_picture(picture)
            record["image_nonuniform"] = record["picture"]["image_nonuniform"]
        except (OSError, ValueError) as error:
            record["artifact_errors"].append(str(error))
    elif result.returncode == 0:
        record["artifact_errors"].append("successful runner did not produce a picture")
    if config["wav"] and sound.exists():
        try:
            record["audio"] = inspect_audio(sound)
        except (OSError, ValueError, wave.Error) as error:
            record["artifact_errors"].append(str(error))
    elif config["wav"] and result.returncode == 0:
        record["artifact_errors"].append("successful runner did not produce a WAV")
    stat = image.stat()
    record["input_metadata_changed"] = (record["bytes"], record["input_mtime_ns"]) != (stat.st_size, stat.st_mtime_ns)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("roms", nargs="+", help="ROM file(s) or directory of .nds/.srl files")
    parser.add_argument("--frames", type=int, default=300)
    parser.add_argument("--out", type=Path, default=ROOT / "target/nds-check", help="artifacts and JSON, outside input directories")
    parser.add_argument("--runner", type=Path, help="existing run-nds executable; skips cargo build")
    parser.add_argument("--timeout", type=float, default=180, help="seconds per ROM, discovery and build (default 180)")
    parser.add_argument("--recursive", action="store_true", help="also scan nested ROM directories")
    parser.add_argument("--hash-rom", action="store_true", help="also SHA-256 each whole ROM (extra NAS read)")
    parser.add_argument("--wav", action="store_true", help="keep stereo WAV and report audible peak")
    args = parser.parse_args()
    if not 0 < args.frames <= 0xffff_ffff:
        parser.error("--frames must be in 1..4294967295")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be a positive finite number")
    discovery = {"operation": "discover", "inputs": args.roms, "out": str(args.out), "recursive": args.recursive}
    code, stdout, stderr, timed_out = worker_call(discovery, args.timeout)
    if timed_out:
        parser.error(f"ROM discovery exceeded {args.timeout:g} seconds")
    if code:
        parser.error(stderr.strip() or "ROM discovery failed")
    found = json.loads(stdout)
    if "error" in found:
        parser.error(found["error"])
    output = Path(found["out"])
    if args.runner:
        runner = args.runner.expanduser().resolve()
        if not runner.is_file() or not os.access(runner, os.X_OK):
            parser.error(f"--runner is not executable: {runner}")
    else:
        command = ["cargo", "build", "-p", "nds", "--example", "run-nds", "--release"]
        print("Building the Nintendo DS runner...", flush=True)
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(ROOT / "target")
        code, stdout, stderr, timed_out = bounded(command, args.timeout, cwd=ROOT, env=env)
        if code or timed_out:
            print(stderr, file=sys.stderr, end="")
            parser.error("runner build timed out" if timed_out else "runner build failed")
        runner = ROOT / "target/release/examples/run-nds"
    output.mkdir(parents=True, exist_ok=True)
    records = []
    for image in found["images"]:
        path = Path(image)
        stem = re.sub(r"[^a-zA-Z0-9._-]+", "_", path.stem).strip("._")[:64] or "rom"
        key = f"{stem}-{hashlib.sha256(image.encode()).hexdigest()[:10]}"
        destination = output / key
        config = {"operation": "check", "image": image, "out": str(destination),
                  "runner": str(runner), "frames": args.frames, "hash_rom": args.hash_rom, "wav": args.wav}
        started = time.monotonic()
        code, stdout, stderr, timed_out = worker_call(config, args.timeout)
        if not timed_out and code == 0:
            record = json.loads(stdout)
        else:
            record = {"error": stderr.strip() or "worker did not complete"}
        if timed_out or code or "error" in record:
            record.update({"file": path.name, "path": image, "frames_requested": args.frames,
                           "frames_completed": None, "exit_code": None,
                           "status": "timeout" if timed_out else "worker_error",
                           "successful_guest_execution": False, "image_nonuniform": False,
                           "gameplay_verified": False, "timed_out": timed_out,
                           "seconds": round(time.monotonic() - started, 6)})
        destination.mkdir(parents=True, exist_ok=True)
        record["artifact_directory"] = str(destination)
        (destination / "report.json").write_text(json.dumps(record, ensure_ascii=False, indent=2) + "\n")
        (destination / "run.log").write_text(record.get("stdout", "") + record.get("stderr", "") + record.get("error", ""))
        records.append(record)
        print(f"{path.name}: {record['status']}; guest_execution={record['successful_guest_execution']}; "
              f"nonuniform_image={record['image_nonuniform']}", flush=True)
    report = {
        "schema_version": 1,
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "runner": str(runner), "frames_requested": args.frames, "timeout_seconds": args.timeout,
        "gameplay_verified": False,
        "interpretation": "Return code0 means guest execution finished within this budget. A nonuniform image only means pixels differ; neither proves gameplay.",
        "rom_count": len(records),
        "successful_guest_execution_count": sum(r["successful_guest_execution"] for r in records),
        "nonuniform_image_count": sum(r["image_nonuniform"] for r in records),
        "timeout_count": sum(r["timed_out"] for r in records),
        "records": records,
    }
    report_path = output / "results.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    print(f"Saved {len(records)} smoke results to {report_path}")
    return int(any(not r["successful_guest_execution"] or r.get("artifact_errors") or r.get("input_metadata_changed") for r in records))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--_worker":
        try:
            configuration = json.loads(sys.argv[2])
            result = discover(configuration) if configuration["operation"] == "discover" else check_one(configuration)
        except Exception as error:
            result = {"error": f"{type(error).__name__}: {error}"}
        print(json.dumps(result, ensure_ascii=False))
    else:
        raise SystemExit(main())
