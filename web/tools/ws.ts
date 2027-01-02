// A 128 KiB monochrome WonderSwan cartridge. Hold A or Start for night mode.
export function ws(): Uint8Array<ArrayBuffer> {
  const image = new Uint8Array(0x20000);
  const scene = new Uint8Array(224 * 144);
  const span = (x: number, y: number, w: number, shade: number) => {
    if (y < 0 || y >= 144 || x >= 224 || x + w <= 0) return;
    scene.fill(shade, y * 224 + Math.max(x, 0), y * 224 + Math.min(x + w, 224));
  };
  // Mountain ranges, a setting sun, and reflections on the water.
  for (let y = -17; y <= 17; y++) {
    const r = Math.floor(Math.sqrt(17 * 17 - y * y));
    span(157 - r, 44 + y, 2 * r + 1, 1);
  }
  for (const [x, y] of [[18, 30], [63, 18], [151, 42], [170, 35]] as const) {
    span(x, y, 30, 0);
    span(x + 13, y + 3, 10, 0);
    span(x, y + 4, 25, 1);
    span(x + 6, y + 2, 9, 1);
  }
  for (const [cx, peak, shade] of [[18, 49, 1], [184, 56, 1], [58, 64, 1], [211, 59, 2], [4, 64, 2]] as const) {
    for (let y = peak; y < 84; y++) {
      const r = 2 * (y - peak);
      span(cx - r, y, 2 * r + 1, shade);
      span(cx, y, r, shade + 1);
    }
  }
  for (let y = 84; y < 144; y++) {
    span(0, y, 224, 1);
    span(149 - (y % 7), y, 9 + (y * 13) % 17, 0);
    if (y % 3 === 1) span((y * 47) % 209, y, 5 + y % 13, 2);
    if (y % 3 === 0) span((y * 13) % 193, y, 12 + y % 20, 0);
  }
  // Each source pixel is a 3x3 square. Zero is white, three is black.
  const swan = [
    '................33333',
    '...............3000003',
    '..............300003033',
    '..............30000032233',
    '..............300033.3333',
    '..............30003',
    '...............30003',
    '...............30003',
    '33.............30003',
    '30333333......300003',
    '30000000333333000003',
    '.300011000000300003',
    '..30000110000300003',
    '...310000000300003',
    '....3111111300003',
    '.....30000000003',
    '......333333333',
  ];
  for (const [y, row] of swan.entries()) {
    for (const [x, pen] of [...row].entries()) {
      if (pen === '.') continue;
      for (let i = 0; i < 3; i++) span(72 + x * 3, 48 + y * 3 + i, 3, Number(pen));
      if (y > 8) span(72 + x * 3 + y % 4, 99 + (16 - y) * 2, 3, 2);
    }
  }
  span(63, 99, 85, 3);
  span(75, 102, 59, 0);
  span(55, 102, 9, 3);

  // Deduplicate planar 2bpp tiles. Hardware screens have a 32-tile stride.
  const ids = new Map<string, number>();
  for (let ty = 0; ty < 18; ty++) {
    for (let tx = 0; tx < 28; tx++) {
      const tile = new Uint8Array(16);
      for (let y = 0; y < 8; y++) {
        let low = 0, high = 0;
        for (let x = 0; x < 8; x++) {
          const pen = scene[(ty * 8 + y) * 224 + tx * 8 + x]!;
          low |= (pen & 1) << (7 - x);
          high |= (pen >> 1) << (7 - x);
        }
        tile.set([low, high], 2 * y);
      }
      const key = tile.join(',');
      if (!ids.has(key)) {
        image.set(tile, 0x12000 + ids.size * 16);
        ids.set(key, ids.size);
      }
      const id = ids.get(key)!;
      image.set([id & 255, id >> 8], 0x10800 + 2 * (ty * 32 + tx));
    }
  }
  image.set([0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe,
    0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01], 0x10400);

  const word = (n: number) => [n & 255, n >> 8];
  const out = (port: number, value: number) => [0xb0, value, 0xe6, port];
  const outw = (port: number, value: number) => [0xb8, ...word(value), 0xe7, port];
  const copy = (addr: number, count: number) => [
    0xbe, ...word(addr), 0x89, 0xf7, 0xb9, ...word(count), 0xf3, 0xa5,
  ];
  const code = [
    0xfa, 0xfc, 0x31, 0xc0, 0x8e, 0xd0, 0xbc, 0, 6, // CLI, CLD, SS:SP = 0:0600
    0x8e, 0xc0, 0x0e, 0x1f,                       // ES = 0, DS = CS
    ...out(0, 0),
    ...copy(0x400, 8), ...copy(0x800, 32 * 18), ...copy(0x2000, ids.size * 8),
    ...out(7, 1), ...outw(0x20, 0x3210), ...out(0x14, 1), ...out(0, 1),
    ...out(0x8f, 0x10), ...out(0x88, 0x66), ...out(0x91, 0x0f), ...out(0x90, 1),
    ...out(0xb5, 0x40),
  ];
  const poll = code.length;
  code.push(
    0xe4, 0xb5, 0xa8, 6, 0x75, 12, // IN, TEST A or Start, JNZ night
    ...outw(0x1c, 0xfa50), ...outw(0x80, 1757), 0xeb, 10,
    ...outw(0x1c, 0x05af), ...outw(0x80, 1830),
  );
  code.push(0xeb, (poll - code.length - 2) & 255);
  image.set(code, 0x10000);
  image.set([0xea, 0, 0, 0, 0xf0, 0, 0, 0, 0, 0, 0, 0, 4, 0], 0x1fff0);
  image.set(word(image.reduce((sum, n) => sum + n, 0)), 0x1fffe);
  return image;
}
