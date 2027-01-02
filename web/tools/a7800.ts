// NTSC linear cartridge. Two sticks move the markers below the digits.
// P1's left fire turns the background green and sounds a TIA tone.
// Right fire changes its pitch. The graphics come from MARIA display lists.
export function a7800(): Uint8Array<ArrayBuffer> {
  const image = new Uint8Array(128 + 0x4000);
  const text = new TextEncoder();
  image[0] = 4;
  image.set(text.encode('ATARI7800'), 1);
  image.set(text.encode('Sol OS 7800 pad test'), 17);
  new DataView(image.buffer).setUint32(49, 0x4000);
  image.set([1, 1], 55);
  image.set(text.encode('ACTUAL CART DATA STARTS HERE'), 100);
  const rom = image.subarray(128); // $c000–$ffff

  // Sixteen zones in $1800, followed by their object lists. MARIA
  // decrements the graphics page once per line in each 16-line zone.
  const table = rom.subarray(0x100, 0x170);
  for (let zone = 0; zone < 16; zone++) {
    let list = 0x40; // empty
    if (zone >= 5 && zone < 9) {
      list = 0x44 + (zone - 5) * 7;
      table.set([(zone - 5) * 32, 0x40, 0xd0, 0, 16], list); // width 32
    }
    if (zone === 10) list = 0x60;
    table.set([zone === 15 ? 2 : 15, 0x18, list], zone * 3);
  }
  table.set([0x80, 0x40, 0xd0, 0x1c, 40, 0x80, 0x3c, 0xd0, 104], 0x60);

  const digits = [
    [31, 1, 2, 4, 8, 8, 8],
    [14, 17, 17, 14, 17, 17, 14],
    [14, 17, 17, 17, 17, 17, 14],
    [14, 17, 17, 17, 17, 17, 14],
  ];
  for (let y = 0; y < 64; y++) {
    const row = 0x1000 + (15 - (y % 16)) * 256 + Math.floor(y / 16) * 32;
    for (let x = 0; x < 128; x++) {
      const col = Math.floor((x % 32 - 3) / 5);
      const bits = digits[x >> 5]![y >> 3] ?? 0;
      if (col >= 0 && col < 5 && (bits & (16 >> col))) {
        const color = y % 8 === 7 ? 1 : y < 28 ? 3 : 2;
        const dest = row + (x >> 2);
        rom[dest] = rom[dest]! | (color << (6 - 2 * (x % 4)));
      }
    }
  }
  for (let y = 0; y < 16; y++) {
    for (let x = 0; x < 16; x++) {
      const radius = Math.abs(2 * x - 15) + Math.abs(2 * y - 15);
      const color = radius > 16 ? 0 : radius > 12 ? 1 : radius > 6 ? 2 : 3;
      const dest = 0x1080 + (15 - y) * 256 + (x >> 2);
      rom[dest] = rom[dest]! | (color << (6 - 2 * (x % 4)));
    }
  }

  const store = (address: number, value: number) => [0xa9, value, 0x85, address];
  const program = [
    0x78, 0xd8, 0xa2, 0xff, 0x9a, // SEI, CLD, LDX #$ff, TXS
    ...store(1, 7), ...store(0x3c, 0x60),
    0xa2, table.length - 1, // copy DLL and object lists to system RAM
    0xbd, 0, 0xc1, 0x9d, 0, 0x18, 0xca, 0x10, 0xf7,
    ...store(0x2c, 0x18), ...store(0x30, 0),
    ...store(0x21, 0x62), ...store(0x22, 0x1a), ...store(0x23, 0x0f),
    ...store(0x25, 0x82), ...store(0x26, 0x9a), ...store(0x27, 0x0f),
    0xa9, 0x14, 0x8d, 0x83, 2, 0xa9, 0, 0x8d, 0x82, 2, // dual fire
    ...store(0x15, 12), ...store(0x3c, 0x40),
  ];
  const loop = program.length;
  program.push(
    0xa9, 0x32, 0x24, 9, 0x10, 2, 0xa9, 0xb3, 0x85, 0x20, // INPT1 -> BACKGRND
    0xa9, 0, 0x24, 9, 0x10, 2, 0xa9, 6, 0x85, 0x19, // INPT1 -> AUDV0
    0xa9, 14, 0x24, 8, 0x10, 2, 0xa9, 9, 0x85, 0x17, // INPT0 -> AUDF0
  );
  for (const [mask, pos] of [[0x40, 0x64], [4, 0x68]] as const) {
    program.push(
      0xad, 0x80, 2, 0x29, mask, 0xd0, 3, 0xce, pos, 0x18,
      0xad, 0x80, 2, 0x29, mask * 2, 0xd0, 3, 0xee, pos, 0x18,
    );
  }
  program.push(
    0x24, 0x28, 0x30, 0xfc, 0x24, 0x28, 0x10, 0xfc, // wait for next VBLANK
    0x85, 0x24, 0x85, 0x24, 0x85, 0x24, 0x85, 0x24, // WSYNC to line zero
    0x4c, loop, 0xc0,
  );
  rom.set(program);
  rom[0xf0] = 0x40; // RTI
  rom.set([0xf0, 0xc0, 0, 0xc0, 0xf0, 0xc0], 0x3ffa);
  return image;
}
