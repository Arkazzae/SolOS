// A small HuC6280 diagnostic shared by the Chromium and native/Wasm checks.
// RAM counts cold boots. The backdrop and D/A output follow the Run button.
export function huCard(sgx = false): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(0x2000);
  const program = [
    0x78, 0xd4,                         // SEI, CSH
    0xa9, 0xff, 0x53, 1,               // I/O at $0000
    0xa9, 0x40, 0x53, 4,               // battery RAM at $4000
    0xee, 0, 0x40,                     // INC $4000
    0xa9, 0xff, 0x8d, 1, 8,            // PSG balance
    0x8d, 5, 8, 0xa9, 0xdf, 0x8d, 4, 8, // channel 0, direct D/A
  ];
  if (sgx) {
    // The F8 and F9 RAM pages alias on a standard PC Engine. The distinct
    // value read back from F8 proves the SuperGrafx memory map was used.
    program.push(
      0xa9, 0xf8, 0x53, 2, 0xa9, 0xf9, 0x53, 8,
      0xa9, 0x42, 0x8d, 0, 0x20, 0x9c, 0, 0x60,
      0xad, 0, 0x20, 0x8d, 2, 0x40,
      0xa9, 0x22, 0x8d, 9, 0, // route the second VDC through the VPC
    );
  }
  const loop = program.length;
  program.push(
    0xa9, 3, 0x8d, 0, 0x10, 0x9c, 0, 0x10, // reset multitap, read buttons
    0xad, 0, 0x10, 0x29, 8, 0x8d, 1, 0x40, // save the active-low Run bit
    0x8d, 6, 8,                              // D/A sample
    0x9c, 2, 4, 0xa9, 1, 0x8d, 3, 4,        // VCE colour $100
    0xad, 1, 0x40, 0xf0, 4, 0xa9, 7, 0x80, 2, 0xa9, 0x38, // blue or red
    0x8d, 4, 4, 0x9c, 5, 4,
    0x4c, loop, 0xe0,
  );
  rom.set(program);
  rom.set(new TextEncoder().encode('POPULOUS'), 0x1f26); // board with 32 KiB of RAM
  rom.set([0, 0xe0], 0x1ffe);
  return rom;
}
