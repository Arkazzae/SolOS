#!/usr/bin/env python3
"""Writes the EDID the kernel is given for a TV that gives none (the Zero 2 W
reads none through its mini-HDMI: board.env's KERNEL_ARGS): 1920x1080 at
60 Hz, and a CTA-861 block that says HDMI (its vendor block) with stereo
LPCM at 32, 44.1 and 48 kHz. With no EDID the kernel takes the sink for a
DVI monitor: no HDMI packets, so no sound, and the sound card refuses to
open. The file is in the root file system:

  external/board/common/edid-1080p.py > \\
      external/board/common/rootfs-overlay/lib/firmware/edid/sol-1080p.bin

edid-decode reads it back."""

import sys


def checksum(block):
    block[127] = -sum(block[:127]) & 0xff
    return block


base = bytearray(128)
base[0:8] = bytes([0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0])
maker = (ord('S') - 64) << 10 | (ord('O') - 64) << 5 | (ord('L') - 64)
base[8:10] = maker.to_bytes(2, 'big')
base[10:12] = (1).to_bytes(2, 'little')          # product 1, no serial
base[16], base[17] = 1, 2026 - 1990              # week 1 of 2026
base[18], base[19] = 1, 3                        # EDID 1.3
base[20] = 0x80                                  # digital
base[21], base[22], base[23], base[24] = 160, 90, 0x78, 0x0a  # 160 x 90 cm, gamma 2.2, RGB, preferred timing
base[25:35] = bytes.fromhex('0dc9a05747982712484c')         # sRGB-like primaries
base[38:54] = bytes([1, 1] * 8)                  # no standard timings
# CEA 1080p60: 148.5 MHz, 1920 + 280, 1080 + 45, sync +88/44, +4/5, positive.
base[54:72] = bytes.fromhex('023a801871382d40582c450040846300001e')
base[72:90] = bytes([0, 0, 0, 0xfc, 0]) + b'Sol TV\n'.ljust(13, b' ')
base[90:108] = bytes([0, 0, 0, 0xfd, 0, 23, 61, 15, 68, 15, 0, 0x0a]) + b' ' * 6
base[108:126] = bytes([0, 0, 0, 0x10, 0]) + bytes(13)
base[126] = 1                                    # one extension
checksum(base)

blocks = bytes([
    0x43, 0x90, 0x04, 0x03,                      # video: 1080p60 (native), 720p60, 480p60
    0x23, 0x09, 0x07, 0x07,                      # audio: LPCM, 2 channels, 32/44.1/48 kHz, 16/20/24 bit
    0x83, 0x01, 0x00, 0x00,                      # speakers: front left and right
    0x65, 0x03, 0x0c, 0x00, 0x10, 0x00,          # HDMI vendor block (OUI 00-0C-03), address 1.0.0.0
])
ext = bytearray(128)
ext[0:4] = bytes([0x02, 0x03, 4 + len(blocks), 0x40])  # CTA-861 rev 3, basic audio
ext[4:4 + len(blocks)] = blocks
checksum(ext)

sys.stdout.buffer.write(bytes(base + ext))
