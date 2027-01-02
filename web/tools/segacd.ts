// Homebrew Mega-CD data track. Move the ship with the D-pad. Hold B for
// the amber palette and a faster engine. Both CPUs execute 68000 code.
export function segacd(): Uint8Array<ArrayBuffer> {
  const disc = new Uint8Array(17 * 2048);
  const view = new DataView(disc.buffer);
  const ascii = (at: number, s: string) => disc.set(new TextEncoder().encode(s), at);
  const words = (at: number, code: number[]) =>
    code.forEach((v, i) => view.setUint16(at + i * 2, v));
  const byte = (addr: number, v: number) => [0x13fc, v, addr >>> 16, addr & 65535];
  const wait = (addr: number, bit: number, high = true) =>
    [0x0839, bit, addr >>> 16, addr & 65535, high ? 0x67f6 : 0x66f6];
  ascii(0, 'SEGADISCSYSTEM  ');
  ascii(0x10, 'SOL ORBIT  ');
  words(0x1a, [0x100, 1, 1]);
  words(0x30, [0, 0x200, 0, 0x600]);
  words(0x40, [0, 0x800, 0, 0x800]);
  ascii(0x100, 'SEGA MEGA DRIVE ');
  ascii(0x120, 'SOL ORBIT');
  ascii(0x1f0, 'U');

  // SP. The init callback counts cold boots. Main waits for Word RAM,
  // then reads sector 16 into it using the CD-BIOS and the CDC.
  ascii(0x800, 'MAIN    SYS');
  words(0x80c, [0x100, 0, 0, 0, 0, 0x800, 0, 0x20]);
  words(0x820, [8, 0x20, 0x0e, 0, 0x5239, 0xfe, 1, 0x4e75]);
  words(0x830, [0, 16, 0, 1]);
  const call = (op: number) => [0x303c, op, 0x4eb8, 0x5f22];
  const sub = [
    ...wait(0xff8003, 1), ...byte(0xff8004, 7), 0x41f8, 0x6030,
    ...call(0x20), ...call(0x8a), 0x65f6, ...call(0x8b),
    ...wait(0xff8004, 7), ...call(0x8d),
    ...byte(0xff8003, 1), ...byte(0xff8021, 1),
  ];
  // One short PCM loop in wave bank zero. The main CPU sends the pad
  // pins to the sub CPU through command word zero.
  [0x00, 0xa0, 0xc0, 0xe0, 0xc0, 0xa0, 0x00, 0x20, 0x40, 0x60, 0x40, 0x20, 0xff]
    .forEach((v, i) => sub.push(...byte(0xff2001 + 2 * i, v)));
  sub.push(...byte(0xff000f, 0xc0), ...byte(0xff0001, 0x28), ...byte(0xff0003, 0x8f),
    ...byte(0xff0011, 0xfe),
    0x0839, 4, 0xff, 0x8011, 0x6704, 0x7030, 0x6002, 0x7060,
    0x13c0, 0xff, 5, 0x60e8);
  words(0x840, sub);

  // The IP transfers four ship tiles and one star tile from Word RAM
  // into VRAM. A0 and A1 point at the VDP control and data ports.
  const ip = [
    ...byte(0xa12003, 2), 0x41f9, 0xc0, 4, 0x43f9, 0xc0, 0,
    0x30bc, 0x8114, 0x30bc, 0x8230, 0x30bc, 0x8407, 0x30bc, 0x8568,
    0x30bc, 0x8c81, 0x30bc, 0x8d3c, 0x30bc, 0x8f02, 0x30bc, 0x9001,
    ...wait(0xa12021, 0),
    0x30bc, 0x9350, 0x30bc, 0x9400, 0x30bc, 0x9500, 0x30bc, 0x9600,
    0x30bc, 0x9710, 0x20bc, 0x4020, 0x0080,
    0x20bc, 0xc000, 0, 0x32bc, 0x0200, 0x32bc, 0x0eee, 0x32bc, 0x0ea0, 0x32bc, 0x0ace,
  ];
  for (let i = 0; i < 48; i++) {
    const cell = ((i * 73 + i * i * 17) % 1792);
    ip.push(0x20bc, 0x4000 + 2 * cell, 3, 0x32bc, 5);
  }
  ip.push(0x323c, 280, 0x343c, 232, 0x7600, 0x30bc, 0x8154);
  const loop = ip.length;
  ip.push(...wait(0xc00005, 3, false), ...wait(0xc00005, 3),
    0x1039, 0xa1, 3, 0x13c0, 0xa1, 0x2011,
    0x0800, 0, 0x6602, 0x5542, 0x0800, 1, 0x6602, 0x5442,
    0x0800, 2, 0x6602, 0x5541, 0x0800, 3, 0x6602, 0x5441,
    0x0c41, 128, 0x6404, 0x323c, 128, 0x0c41, 432, 0x6304, 0x323c, 432,
    0x0c42, 128, 0x6404, 0x343c, 128, 0x0c42, 336, 0x6304, 0x343c, 336,
    0x20bc, 0x5000, 3, 0x3282, 0x32bc, 0x0500, 0x32bc, 0x8001, 0x3281,
    0x20bc, 0x7000, 3, 0x5343, 0x3283, // scrolling stars
    0x20bc, 0xc004, 0, 0x0800, 4, 0x6706, 0x32bc, 0x0ea0, 0x6004, 0x32bc, 0x006e);
  ip.push(0x6000, 2 * (loop - ip.length - 1));
  words(0x200, ip);

  // A 2x2 sprite is stored in column order. Each nibble names a colour.
  const ship = [
    '0002000000000000', '0002200000000000', '0002220000000000', '0002122000000000',
    '0002112200000000', '0022111221100000', '0021111133311000', '3322111111111110',
    '3322111111111110', '0021111133311000', '0022111221100000', '0002112200000000',
    '0002122000000000', '0002220000000000', '0002200000000000', '0002000000000000',
  ];
  ship.forEach((row, i) => {
    view.setUint32(0x8000 + i * 4, parseInt(row.slice(0, 8), 16));
    view.setUint32(0x8040 + i * 4, parseInt(row.slice(8), 16));
  });
  view.setUint32(0x808c, 0x00010000);
  return disc;
}
