# Authored MPEG test vectors

Two Annex B access units from an original synthetic five-frame H264 testsrc2
sequence generated locally using FFmpeg/libx264. Visible size66×50, coded
size80×64, with B-frame reordering. These contain no PSP game/firmware content.

The first AU includes SPS/PPS/AUD and the initial IDR; the second is the next
decode-order picture. Tests use the exact bytes for PES/NAL split coverage,
header parsing and crop dimensions; no decoder output is faked.

- au-0.bin: 2488 bytes; SHA256 `1ab14ae717bf857bd96d762804e0fe005af608a86f5102da7076ccf04df82177`.
- au-1.bin: 99 bytes; SHA256 `677c869fc87b876904f23c0d73795c9c3838123dd5e74242f005ec800dc0ab8d`.
