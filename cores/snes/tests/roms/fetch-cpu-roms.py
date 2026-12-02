#!/usr/bin/env python3
"""gilyon/snes-tests v1.4, MIT: CPU/SPC700 ROMs, no commercial software."""
import hashlib
import io
import pathlib
import urllib.request
import zipfile

URL = "https://github.com/gilyon/snes-tests/releases/download/v1.4/snes-tests.zip"
SHA256 = "c3a39e15a9f3789fe143e54dfa035c988204576eafacf97df8ff3546a917c5e9"


def main():
    with urllib.request.urlopen(URL, timeout=60) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != SHA256:
        raise ValueError("snes-tests v1.4 archive checksum mismatch")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        for source in ("cputest/cputest-basic.sfc", "cputest/cputest-full.sfc", "spctest/spctest.sfc"):
            path = pathlib.Path(__file__).with_name(pathlib.PurePosixPath(source).name)
            path.write_bytes(archive.read(source))
            print(path)


if __name__ == "__main__":
    main()
