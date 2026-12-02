#!/bin/sh
# Build the public Object dropout test (Zlib) from pinned, unmodified sources.
# Requires git, make, a C++ compiler, Python 3 and Pillow. No system install.
set -eu
destination=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
build_dir=$(mktemp -d "${TMPDIR:-/tmp}/sol-snes-ppu.XXXXXXXX")
trap 'rm -rf -- "$build_dir"' EXIT HUP INT TERM

git -C "$build_dir" init -q
git -C "$build_dir" remote add origin https://github.com/undisbeliever/snes-test-roms.git
git -C "$build_dir" fetch -q --depth 1 origin ac6ef8006809c0ff5dabc8ff137a4623967697fe
git -C "$build_dir" checkout -q --detach FETCH_HEAD
# The parent commit pins bass-untech to 9db6088a378061afc7b82f50997a5b9a1d951175.
git -C "$build_dir" submodule update --init --depth 1
make -C "$build_dir/bass-untech/bass"
cd "$build_dir"
mkdir -p gen/obj-tests gen/textbuffer
make gen/obj-tests/hex8-4bpp-tiles.tiles gen/textbuffer/font-1bpp-tiles.tiles
bass-untech/bass/out/bass-untech -strict -o object-dropout-test.sfc src/hardware-tests/object-dropout-test.asm
python3 tools/write-sfc-checksum.py --lorom object-dropout-test.sfc
python3 - "$destination" <<'PY'
import hashlib
import pathlib
import sys

data = pathlib.Path("object-dropout-test.sfc").read_bytes()
expected = "1c279577f4c393c7afe2166a87b2c56446e94701ea6420c9ab25ff60738fd606"
if hashlib.sha256(data).hexdigest() != expected:
    raise ValueError("Object dropout test v3 ROM checksum mismatch")
output = pathlib.Path(sys.argv[1]) / "object-dropout-test.sfc"
output.write_bytes(data)
print(output)
PY
