#!/usr/bin/env python3
"""The two pieces of the TrimUI Smart Pro's card that Sol makes itself, for post-image.sh:

    tsp-image.py bootimg KERNEL CMDLINE OUT    an Android boot image (header version 0), as the
                                               stock U-Boot loads from the partition named boot
    tsp-image.py env ENV.TXT OUT               U-Boot's environment, redundant form (CRC, flag)

The boot image holds the stock kernel, an empty initramfs (no /init in it: the kernel goes on to
mount root= itself) and the command line, at the addresses Knulli's boot image for the handheld uses
(base 0x40078000, kernel +0x8000, ramdisk +0x01f88000, tags +0xfff88100, pages of 2048, name
sun50i_arm64). The environment is a CRC-32 of its data, the flag byte 1 and its key=value lines,
NUL apart, padded with zeros to 128 KiB: the stock env.img's form (checked 2026-11-02).
"""

import gzip
import hashlib
import struct
import sys
import zlib

BASE = 0x40078000
KERNEL_OFFSET = 0x00008000
RAMDISK_OFFSET = 0x01F88000
SECOND_OFFSET = 0x00F00000
TAGS_OFFSET = 0xFFF88100
PAGE = 2048
NAME = b'sun50i_arm64'
ENV_SIZE = 0x20000


def empty_initramfs():
    """A gzip'd newc cpio holding only its trailer."""
    name = b'TRAILER!!!\0'
    fields = [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(name), 0]
    header = b'070701' + b''.join(b'%08X' % f for f in fields)
    entry = header + name
    entry += b'\0' * (-len(entry) % 4)
    entry += b'\0' * (-len(entry) % 512)
    return gzip.compress(entry, mtime=0)


def pad(data):
    return data + b'\0' * (-len(data) % PAGE)


def bootimg(kernel, cmdline):
    ramdisk = empty_initramfs()
    second = b''
    if len(cmdline) > 511:
        raise SystemExit(f'command line too long ({len(cmdline)} > 511)')
    sha = hashlib.sha1()
    for part in (kernel, ramdisk, second):
        sha.update(part)
        sha.update(struct.pack('<I', len(part)))
    at = lambda offset: (BASE + offset) & 0xFFFFFFFF
    header = struct.pack(
        '<8s10I16s512s32s1024s',
        b'ANDROID!',
        len(kernel), at(KERNEL_OFFSET),
        len(ramdisk), at(RAMDISK_OFFSET),
        len(second), at(SECOND_OFFSET),
        at(TAGS_OFFSET), PAGE,
        0,  # header version 0
        0,  # os version
        NAME,
        cmdline.encode(),
        sha.digest(),
        b'',
    )
    return pad(header) + pad(kernel) + pad(ramdisk)


def env(text):
    lines = [l.strip() for l in text.splitlines()]
    pairs = [l for l in lines if l and not l.startswith('#')]
    for p in pairs:
        if '=' not in p:
            raise SystemExit(f'not key=value: {p}')
    data = b'\0'.join(p.encode() for p in pairs) + b'\0\0'
    room = ENV_SIZE - 5
    if len(data) > room:
        raise SystemExit(f'environment too large ({len(data)} > {room})')
    data += b'\0' * (room - len(data))
    return struct.pack('<IB', zlib.crc32(data) & 0xFFFFFFFF, 1) + data


def main():
    match sys.argv[1:]:
        case ['bootimg', kernel, cmdline, out]:
            with open(kernel, 'rb') as f:
                image = bootimg(f.read(), cmdline)
        case ['env', source, out]:
            with open(source) as f:
                image = env(f.read())
        case _:
            raise SystemExit(__doc__)
    with open(out, 'wb') as f:
        f.write(image)


if __name__ == '__main__':
    main()
