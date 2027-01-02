// One MODE1/2048 data track. The IPL loads a HuC6280 program from sector 2.
// It uses CD_READ for sector 3 and the CD unit's backup RAM for persistence.
export function pcecd(): Uint8Array<ArrayBuffer> {
  const sector = 2048;
  const disc = new Uint8Array(4 * sector);
  disc.set([
    0, 0, 2, 1, 0, 0x40, 0, 0x40,   // one sector to $4000, start at $4000
    0x80, 0x81, 0xf7, 0x83, 0x84,   // MPR2..6, backup RAM at $8000
  ], sector);
  disc.set(new TextEncoder().encode('PC Engine CD-ROM SYSTEM'), sector + 32);
  const code = [
    0xa9, 1, 0x85, 0xf8, 0x85, 0xff,       // AL = 1, DH = logical address
    0x64, 0xfa, 0xa9, 0x60, 0x85, 0xfb,    // BX = $6000
    0x64, 0xfc, 0x64, 0xfd, 0xa9, 3, 0x85, 0xfe,
    0x20, 9, 0xe0, 0xd0, 0xfe,              // CD_READ, stop on error
    0xa9, 0x80, 0x8d, 7, 0x18,              // unlock backup RAM
    0xee, 0, 0x80,                          // count cold boots
    0xad, 0, 0x60, 0x8d, 2, 0x80,           // marker from sector 3
    0xa9, 0xff, 0x8d, 1, 8, 0x8d, 5, 8,     // PSG stereo balance
    0xa9, 0xdf, 0x8d, 4, 8,                 // channel 0, direct D/A
  ];
  const loop = code.length;
  code.push(
    0xa9, 3, 0x8d, 0, 0x10, 0x9c, 0, 0x10, // reset multitap
    0xad, 0, 0x10, 0x29, 8, 0x8d, 1, 0x80, // save active-low Run bit
    0x8d, 6, 8,                             // change D/A output
    0x9c, 2, 4, 0xa9, 1, 0x8d, 3, 4,       // backdrop colour $100
    0xa2, 1, 0xad, 1, 0x80, 0xf0, 1, 0xe8, // red for Run, otherwise blue
    0xbd, 0, 0x60, 0x8d, 4, 4, 0x9c, 5, 4,
    0x4c, loop, 0x40,
  );
  disc.set(code, 2 * sector);
  disc.set([0x42, 0x38, 7], 3 * sector);
  return disc;
}
