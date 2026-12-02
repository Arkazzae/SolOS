#!/bin/sh
# Public instruction vectors, pinned to a revision; no Nintendo ROMs.
set -eu
cd "$(dirname "$0")"
python3 fetch-vectors.py "$@"
python3 fetch-spc-vectors.py
exec python3 fetch-cpu-roms.py
