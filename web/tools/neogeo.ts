// An original, self-contained .neo cartridge. Move the sun with the D-pad.
// A or Start on either controller changes the sky and raises the test tone.
export function neogeo(): Uint8Array<ArrayBuffer> {
  const p = 4096, s = p + 65536, m = s + 8192, c = m + 32768;
  const image = new Uint8Array(c + 65536);
  const view = new DataView(image.buffer);
  image.set([78, 69, 79, 1]);
  [s - p, m - s, c - m, 0, 0, image.length - c].forEach((size, i) =>
    view.setUint32(4 + 4 * i, size, true));
  const long = (offset: number, x: number) => view.setUint32(p + offset, x);
  const words = (offset: number, data: number[]) =>
    data.forEach((value, i) => view.setUint16(p + offset + i * 2, value));
  long(0, 0x10f300);
  long(4, 0xc00402);
  long(0x64, 0x180);
  image.set(new TextEncoder().encode('NEO-GEO'), p + 0x100);
  words(0x108, [0x2026, 1, 0]);
  image[p + 0x114] = 2;
  words(0x122, [0x4ef9, 0, 0x200]);
  words(0x180, [0x33fc, 4, 0x3c, 12, 0x4e73]); // VBlank acknowledge and RTE

  // 68000 setup. Count boots on the 8-bit memory card, then lock it again.
  const write = (address: number, value: number) => [0x33fc, value, address >> 16, address & 65535];
  const code = [
    0x13c0, 0x3a, 5, 0x13c0, 0x3a, 0x17, 0x3039, 0x80, 0,
    0x0c00, 0xff, 0x6602, 0x7000, 0x5200, 0x33c0, 0x80, 0,
    0x13c0, 0x3a, 0x15, 0x13c0, 0x3a, 7,
    ...write(0x3c0004, 1), 0x227c, 0x3c, 2, // modulo and VRAM data port
  ];
  const palette = [
    0, 0x0124, 0x0236, 0x0448, 0x0759, 0x0b69, 0x0f87, 0x0fd8,
    0x0fff, 0x0fb5, 0x0f74, 0x0235, 0x0123, 0x0368, 0x08bd, 0x0fee,
  ];
  palette.forEach((colour, i) => code.push(...write(0x400000 + 2 * i, colour)));
  let table = 0x4000;
  function upload(address: number, data: number[]) {
    words(table, data);
    // MOVE.W (A0)+,(A1) / DBRA D0
    code.push(...write(0x3c0000, address), 0x207c, 0, table, 0x303c, data.length - 1,
      0x3298, 0x51c8, 0xfffc);
    table += 2 * data.length;
  }

  // A 16-pixel strip per sprite, with the remaining strips chained to it.
  let sprite = 1, tile = 1;
  function layer(width: number, height: number, x0: number, y0: number,
                 paint: (x: number, y: number) => number) {
    for (let col = 0; col < width; col++, sprite++) {
      const strip = [];
      for (let row = 0; row < height; row++, tile++) {
        strip.push(tile, 0);
        for (let y = 0; y < 16; y++) {
          for (let x = 0; x < 16; x++) {
            const pen = paint(col * 16 + x, row * 16 + y);
            const address = c + 128 * tile + (x < 8 ? 64 : 0) + 4 * y;
            for (let bit = 0; bit < 4; bit++) {
              const offset = address + [0, 2, 1, 3][bit]!;
              image[offset] = image[offset]! | ((pen >> bit & 1) << (x & 7));
            }
          }
        }
      }
      upload(64 * sprite, strip);
      upload(0x8000 + sprite, [0xfff]);
      upload(0x8200 + sprite, [col ? 64 : (496 - y0) * 128 + height]);
      if (!col) upload(0x8400 + sprite, [128 * x0]);
    }
  }

  // Dusk over a bay. One full-width layer, then a smaller moving group.
  layer(20, 14, 0, 0, (x, y) => {
    const d = Math.abs(x - 160);
    const ripple = (x + 29 * y) % 23;
    const speck = (59 * x + 191 * y + x * y) % 487;
    if (y >= 158) {
      if (y > 203) return 12;
      if (y % 4 === 1 && d + ripple < 18 + (y - 158) * 0.9) return y < 180 ? 9 : 10;
      return y % 6 === 2 && ripple < 12 ? 13 : y < 180 ? 2 : 11;
    }
    const ridge = d * 0.32 + Math.sin(x / 12) * 10 + Math.sin(x / 4) * 2;
    if (y > 170 - ridge) return 12;
    if (y > 150 - d * 0.36 + Math.sin(x / 18) * 8) return 11;
    if (y < 79 && speck === 0) return 8;
    const stripe = Math.floor((y + (x % 2 === y % 2 ? 2 : 0)) / 22);
    return Math.min(7, 1 + stripe);
  });
  const sun = sprite;
  layer(5, 5, 120, 72, (x, y) => {
    if ((x - 39.5) ** 2 + (y - 39.5) ** 2 > 39 ** 2) return 0;
    if (y > 48 && y % 6 < (y - 48) / 8) return 0;
    return y < 21 ? 7 : y < 49 ? 9 : 10;
  });

  // Fix characters. Tile numbers are ASCII, with low nibbles on the left.
  const font: Record<string, number[]> = {
    A: [14, 17, 17, 31, 17, 17, 17], D: [30, 17, 17, 17, 17, 17, 30],
    E: [31, 16, 16, 30, 16, 16, 31], G: [15, 16, 16, 23, 17, 17, 15],
    N: [17, 25, 21, 21, 19, 17, 17], O: [14, 17, 17, 17, 17, 17, 14],
    P: [30, 17, 17, 30, 16, 16, 16], R: [30, 17, 17, 30, 20, 18, 17],
    S: [15, 16, 16, 14, 1, 1, 30], T: [31, 4, 4, 4, 4, 4, 4],
    '/': [1, 1, 2, 4, 8, 16, 16],
  };
  for (const [letter, rows] of Object.entries(font)) {
    rows.forEach((bits, y) => {
      for (let x = 0; x < 5; x++) {
        const at = s + letter.charCodeAt(0) * 32 + ((x >> 1) ^ 2) * 8 + y;
        if (bits & (16 >> x)) image[at] = image[at]! | (15 << ((x & 1) * 4));
      }
    });
  }
  code.push(...write(0x3c0004, 32));
  upload(0x7000 + 16 * 32 + 5, Array.from('NEO  GEO', ch => ch.charCodeAt(0)));
  upload(0x7000 + 12 * 32 + 28, Array.from('PAD    A / START', ch => ch.charCodeAt(0)));

  // Keep the sun's position in D2/D3 in SCB4/SCB3 units. Both players
  // steer it and either A button or Start sends the high tone command.
  code.push(0x343c, 120 * 128, 0x363c, (496 - 72) * 128 + 5);
  const loop = code.length;
  code.push(
    0x1039, 0x30, 0, 0x1239, 0x34, 0, 0xc001, // AND.B D1,D0
    0x0800, 0, 0x6604, 0x0643, 256, 0x0800, 1, 0x6604, 0x0443, 256,
    0x0800, 2, 0x6604, 0x0442, 256, 0x0800, 3, 0x6604, 0x0642, 256,
    ...write(0x3c0000, 0x8400 + sun), 0x3282,
    ...write(0x3c0000, 0x8200 + sun), 0x3283,
    0x0800, 4, 0x6718, 0x1239, 0x38, 0, 0x0201, 5, 0x0c01, 5, 0x6608,
    0x383c, 0x0fb5, 0x7a02, 0x6006,
    0x383c, 0x03fa, 0x7a01,
    0x33c4, 0x40, 18, 0x13c5, 0x32, 0,
    0x4e72, 0x2000, // sleep until next VBlank
  );
  code.push(0x6000, 2 * (loop - code.length - 1));
  words(0x200, code);

  // The M1 driver writes YM2610 SSG registers and then waits for NMIs.
  const ym = (reg: number, value: number) => [0x3e, reg, 0xd3, 4, 0x3e, value, 0xd3, 5];
  image.set([0xf3, 0x31, 0xfe, 0xff, ...ym(7, 62), ...ym(0, 72), ...ym(1, 2), ...ym(8, 10),
    0xd3, 8, 0x76, 0x18, 0xfd], m);
  image.set([0xdb, 0, 0xd3, 12, 0x47, 0x3e, 1, 0xd3, 4, 0x78, 0xd3, 5, 0xed, 0x45], m + 0x66);
  for (let at = p; at < s; at += 2) view.setUint16(at, view.getUint16(at), true);
  return image;
}
