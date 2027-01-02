// Standalone three-CPU 32X diagnostic for the browser and native checks.
// B or Start changes the planet's colour and doubles the PWM test frequency.
export function mars(): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(0x14000);
  const view = new DataView(rom.buffer);
  const long = (offset: number, n: number) => view.setUint32(offset, n);
  const words = (offset: number, values: number[]) =>
    values.forEach((v, i) => view.setUint16(offset + 2 * i, v));
  const text = (offset: number, value: string) => rom.set(new TextEncoder().encode(value), offset);
  long(0, 0x01000000);
  long(4, 0x00880800);
  text(0x100, 'SEGA 32X        ');
  text(0x150, 'SOL 32X PAD AND PWM');
  text(0x1f0, 'U');
  text(0x3c0, 'MARS PAD TEST');
  words(0x200, [0x4ef9, 0x0088, 0x0800]);
  [0x1000, 0, rom.length - 0x1000, 0x06000000, 0x06000100, 0x06000200, 0x06000400]
    .forEach((n, i) => long(0x3d4 + 4 * i, n));

  // 68000. Give the SH-2s the VDP, enable TH and publish both pad phases.
  const md = [0x33fc, 0x8003, 0x00a1, 0x5100, 0x13fc, 0x40, 0x00a1, 9];
  const poll = md.length;
  md.push(
    0x13fc, 0x40, 0x00a1, 3, 0x1039, 0x00a1, 3, 0x0200, 0x10, // B
    0x13fc, 0, 0x00a1, 3, 0x1239, 0x00a1, 3, 0x0201, 0x20,    // Start
    0x8001, 0x0c00, 0x30, 0x57c0, 0x13c0, 0x00a1, 0x5129,    // SEQ -> COMM4 low
  );
  md.push(0x6000 | ((poll - md.length - 1) * 2 & 255));
  words(0x800, md);

  // MOV.L @(disp,PC),Rn. The literal pool is 128 bytes after each entry.
  function sh(offset: number, literals: number[], code: number[]) {
    const loads = literals.map((v, i) => {
      long(offset + 128 + i * 4, v);
      return 0xd000 | ((i + 1) << 8) | (31 + i - (i >> 1));
    });
    words(offset, [...loads, ...code]);
  }
  sh(0x1000, [
    0x24000000, 0x06001000, (512 + 320 * 224) / 4, // draw buffer, source, long count
    0x2000410a, 0x20004100, 0x20004200, 0x06000800,
    0x20004029, 0x20004202, 0x29bf, 0x73c7, 0x2000,
  ], [
    0x6026, 0x2102, 0x7104, 0x4310, 0x8bfa, // copy line table and packed pixels
    0xe310, 0x6075, 0x2601, 0x7602, 0x4310, 0x8bfa, // 16 palette entries
    0xe001, 0x2401, 0x2501, // display bank 1, packed pixel mode
    0x6041, 0x20c8, 0x89fc, // poll palette access
    0x6080, 0x2008, 0x8902, 0x60a3, 0xa001, 0x0009, 0x60b3, // select colour
    0x2901, 0xaff3, 0x0009, // write palette[1], repeat
  ]);
  sh(0x1100, [
    0x20004038, 0x20004030, 0x00050201, 0x20004029, 0x8000, 241, 511,
  ], [
    0x2232, 0xeb40, // left/right PWM, period 512 SH clocks
    0x6011, 0x2058, 0x8bfc, // wait for room in the mono FIFO
    0x2161, 0x4b10, 0x8bf9, // hold a pulse for R11 samples
    0x267a, 0x6040, 0x2008, 0xeb40, 0x8bf4, 0xaff3, 0xeb20, // alternate duty cycle
  ]);

  // Original indexed artwork. The 32X line table addresses words, not bytes.
  words(0x1800, [0x1841, 0x29bf, 0x3126, 0x418b, 0x7ffb, 0x522f, 0x14ef, 0x32ff]);
  for (let y = 0; y < 224; y++) {
    view.setUint16(0x2000 + 2 * y, 256 + y * 160);
    for (let x = 0; x < 320; x++) {
      const dx = x - 160, dy = y - 93;
      const d = dx * dx + dy * dy;
      const ring = dx * dx + (dy * 6 + dx) ** 2;
      let c = (x * 313 + y * 149 + x * y * 73) % 593 === 0 ? 4 : 0;
      if (d < 69 ** 2) c = 2;
      if (d < 62 ** 2) c = 3;
      if (d < 56 ** 2) c = dx + dy > 42 ? 6 : (dy + 57) % 13 < 2 ? 7 : 1;
      if (ring > 88 ** 2 && ring < 100 ** 2 && (d >= 56 ** 2 || dy * 6 + dx >= 0)) c = 4;
      rom[0x2200 + y * 320 + x] = c;
    }
  }
  const glyphs: Record<string, number[]> = {
    '3': [30, 1, 1, 14, 1, 1, 30], '2': [30, 1, 1, 14, 16, 16, 31],
    X: [17, 17, 10, 4, 10, 17, 17], B: [30, 17, 17, 30, 17, 17, 30],
    '/': [1, 1, 2, 4, 8, 16, 16], S: [15, 16, 16, 14, 1, 1, 30],
    T: [31, 4, 4, 4, 4, 4, 4], A: [14, 17, 17, 31, 17, 17, 17],
    R: [30, 17, 17, 30, 20, 18, 17],
  };
  const caption = '32X  B / START';
  for (let i = 0; i < caption.length; i++) {
    glyphs[caption[i]!]?.forEach((row, y) => {
      for (let x = 0; x < 5; x++) {
        if (row & (16 >> x)) {
          const at = 0x2200 + (184 + 2 * y) * 320 + 77 + 12 * i + 2 * x;
          rom[at] = rom[at + 1] = rom[at + 320] = rom[at + 321] = i < 3 ? 1 : 4;
        }
      }
    });
  }
  return rom;
}
