// RAM-loadable BLL diagnostic. Suzy paints a rocket and stars into $8000.
// Press A or Pause to change the sky and the rate of Mikey's test tone.
export function lynx(): Uint8Array<ArrayBuffer> {
  const image = new Uint8Array(10 + 0x500);
  image.set([0x80, 8, 2, 0, image.length >> 8, image.length & 255, 66, 83, 57, 51]);
  const put = (address: number, data: number[]) => image.set(data, address - 0x200 + 10);
  const write = (address: number, value: number) =>
    [0xa9, value, 0x8d, address & 255, address >> 8];
  const code = [
    0x78, 0xd8, 0xa2, 0xff, 0x9a, // SEI, CLD, LDX #$ff, TXS
    ...write(0xfda1, 15), ...write(0xfdb1, 0xff), // white
    ...write(0xfda2, 3), ...write(0xfdb2, 0x4f),  // red
    ...write(0xfda3, 12), ...write(0xfdb3, 0x2f), // gold
    ...write(0xfda4, 13), ...write(0xfdb4, 0xf3), // cyan
    ...write(0xfda5, 1), ...write(0xfdb5, 0x51),  // midnight
    ...write(0xfda6, 11), ...write(0xfdb6, 0xf9), // ice
    ...write(0xfc92, 0x28), ...write(0xfc83, 0xf3), // no collisions, normal controls
    ...write(0xfc08, 0), ...write(0xfc09, 0x80),   // video buffer
    ...write(0xfc10, 0), ...write(0xfc11, 3),      // SCB pointer
    ...write(0xfc90, 1), ...write(0xfc91, 1),      // enable and start Suzy
    0x9c, 0x90, 0xfd, 0x9c, 0x91, 0xfd,            // acknowledge, sleep
    ...write(0xfd94, 0), ...write(0xfd95, 0x80), ...write(0xfd92, 0x0d),
    ...write(0xfd00, 158), ...write(0xfd08, 104),  // H and V timers
    ...write(0xfd09, 0x1f), ...write(0xfd01, 0x18),
    ...write(0xfd20, 32), ...write(0xfd21, 1), ...write(0xfd25, 0x1b),
  ];
  const poll = code.length;
  code.push(
    0xad, 0xb1, 0xfc, 0x29, 1, 0x0a, 0x85, 0,    // Pause << 1
    0xad, 0xb0, 0xfc, 0x29, 1, 0x05, 0, 0xaa,    // OR A, TAX
    0xbd, 0xe0, 2, 0x8d, 0xa0, 0xfd,             // green
    0xbd, 0xe4, 2, 0x8d, 0xb0, 0xfd,             // blue and red
    0xbd, 0xe8, 2, 0x8d, 0x24, 0xfd,             // period
    0x4c, poll, 2,
  );
  put(0x200, code);
  put(0x2e0, [0, 0, 15, 15, 0x40, 0x0f, 0, 0x0f, 159, 119, 79, 59]);

  // Linked control blocks, 4 bits per pixel, literal rows. Reuse the
  // rocket's pen mapping and the same small bitmap for all the stars.
  const word = (n: number) => [n & 255, n >> 8];
  for (let i = 0; i <= 24; ++i) {
    const next = i === 24 ? 0 : 0x320 + i * 16;
    const x = i === 0 ? 56 : (i % 2 === 0 ? 4 : 111) + (i * 13) % 40;
    const y = i === 0 ? 27 : 3 + (i * 37) % 91;
    const scale = i === 0 ? 3 : i % 5 === 0 ? 2 : 1;
    put(i === 0 ? 0x300 : 0x310 + i * 16, [
      0xc5, i === 0 ? 0x90 : 0x98, 0, ...word(next), ...word(i === 0 ? 0x500 : 0x600),
      ...word(x), ...word(y), 0, scale, 0, scale,
      ...(i === 0 ? [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef] : []),
    ]);
  }
  const bitmap = (rows: string[]) => rows.flatMap(row => [
    row.length / 2 + 1, ...row.match(/../g)!.map(pair => Number.parseInt(pair, 16)),
  ]).concat(0);
  put(0x500, bitmap([
    '0000000220000000',
    '0000002222000000',
    '0000002222000000',
    '0000011111600000',
    '0000011551600000',
    '0000154444560000',
    '0000154144560000',
    '0000115445160000',
    '0002111111162000',
    '0022111111162200',
    '0222111111162220',
    '0222111111662220',
    '0200555555550020',
    '0000023333200000',
    '0000003113000000',
    '0000000330000000',
  ]));
  put(0x600, bitmap(['0400', '4140', '0400']));
  return image;
}
