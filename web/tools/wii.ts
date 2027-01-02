// Wii PowerPC homebrew. The wired controller interrupt switches the VI
// framebuffer and the next DSP audio buffer. Hold A or Start for dawn.
export function wii(): Uint8Array<ArrayBuffer> {
  const width = 320, height = 240;
  const frame = width * height * 2;
  const tone = 96 * 4;
  const data = 0x200;
  const image = new Uint8Array(data + 2 * frame + 2 * tone);
  const bytes = new DataView(image.buffer);
  const put = (at: number, word: number) => bytes.setUint32(at, word);
  const mem2 = 0x10010000;
  const pcm = mem2 + 2 * frame;
  const load = (r: number, value: number) => [
    0x3c000000 | (r << 21) | (value >>> 16),              // lis
    0x60000000 | (r << 21) | (r << 16) | (value & 65535), // ori
  ];
  const section = (i: number, offset: number, address: number, size: number) => {
    put(i * 4, offset);
    put(0x48 + i * 4, address);
    put(0x90 + i * 4, size);
  };
  const code = [
    0x3c60cc00, 0x3c80cd00,                          // VI/DSP base, SI base
    ...load(5, 0x0f000005), 0x90a32000,              // 240 lines, progressive
    0x3ca01414, 0x90a32048,                          // 20 words, stride 640
    ...load(5, pcm), 0x90a35030,                     // PCM address
    ...load(5, 0x800c), 0xb0a35036,                  // loop 12 DMA blocks
    0x38a00080, 0x90a46430,                          // poll wired port 1
    0x3ca00800, 0x90a46434,                          // enable read status IRQ
    0x38a00008, 0x90a33004,                          // unmask SI on PI
    0x7ca000a6, 0x60a58000, 0x7ca00124,              // set MSR.EE
    0x48000000,                                      // wait for external IRQ
  ];
  const scene = (dawn: number) => [
    ...load(7, 0x10000000 | ((mem2 + frame * dawn) >>> 5)),
    ...load(8, pcm + tone * dawn),
  ];
  const irq = [
    0x80c46404, 0x74c61100, 0x41820018,              // test A or Start, ack SI
    ...scene(1), 0x48000014,
    ...scene(0),
    0x90e3201c, 0x91035030, 0x4c000064,              // set XFB, PCM, rfi
  ];
  section(0, 0x100, 0x80004000, code.length * 4);
  section(1, 0x180, 0x80000500, irq.length * 4);
  section(7, data, mem2 + 0x80000000, image.length - data);
  put(0xe0, 0x80004000);
  code.forEach((op, i) => put(0x100 + i * 4, op));
  irq.forEach((op, i) => put(0x180 + i * 4, op));

  // Paint two YUYV images of a lighthouse at the edge of a rocky headland.
  for (const dawn of [0, 1]) {
    const pixels = new Uint32Array(width * height);
    const span = (x: number, y: number, n: number, color: number) => {
      if (y < 0 || y >= height || x >= width || x + n <= 0) return;
      pixels.fill(color, width * y + Math.max(x, 0), width * y + Math.min(width, x + n));
    };
    const rect = (x: number, y: number, w: number, h: number, color: number) => {
      for (let i = 0; i < h; i++) span(x, y + i, w, color);
    };
    const disc = (x: number, y: number, r: number, color: number) => {
      for (let dy = -r; dy <= r; dy++) {
        const dx = Math.floor(Math.sqrt(r * r - dy * dy));
        span(x - dx, y + dy, 2 * dx + 1, color);
      }
    };
    const sky = dawn
      ? [0x629bc5, 0x83c1da, 0xf3c2b9, 0xffc19b, 0xffd99b]
      : [0x0a1634, 0x10264a, 0x214468, 0x446489, 0x876b92];
    const sea = dawn ? 0x297e95 : 0x153557;
    const dark = dawn ? 0x21384b : 0x090f21;
    const light = dawn ? 0xffefb5 : 0xffcf68;
    const foam = dawn ? 0x86dad4 : 0x3983a1;
    sky.forEach((color, i) => rect(0, 30 * i, width, 30, color));
    if (!dawn) {
      for (let i = 0; i < 53; i++) {
        const x = (113 * i) % width, y = 4 + (41 * i * i) % 93;
        rect(x, y, 2, i % 4 === 0 ? 2 : 1, 0xabc7db);
      }
      disc(92, 26, 19, 0xe7fff1);
      for (let y = 6; y < 41; y++) {
        const r = Math.floor(Math.sqrt(17 * 17 - (y - 23) ** 2));
        span(85 - r, y, 2 * r + 1, sky[Math.floor(y / 30)]!);
      }
      for (let x = 0; x < 203; x += 2) {
        const dy = Math.floor((203 - x) / 8);
        const power = Math.floor(x / 8);
        const glow = 0x4c5860 + power * 0x050300;
        rect(x, 65 - dy, 2, 5 + 2 * dy, glow);
        rect(x, 66 - (dy >> 1), 2, 3 + dy, glow + 0x181208);
      }
    } else {
      disc(95, 119, 32, 0xfffcd3);
      for (const [x, y] of [[15, 44], [114, 84], [249, 21]] as const) {
        rect(x, y, 46, 4, 0xffefd7);
        rect(x + 13, y - 4, 22, 4, 0xffefd7);
      }
    }
    for (let x = 0; x < width; x += 2) {
      const h = Math.round(14 + 10 * Math.sin(x / 18) + 3 * Math.cos(x / 4));
      rect(x, 150 - h, 2, h, dawn ? 0x747698 : 0x24294b);
    }
    rect(0, 150, width, 90, sea);
    for (let y = 150; y < 240; y++) {
      if (y % 3 === 0) span(94 - y % 19, y, 20 + y % 27, dawn ? light : 0x5684a3);
      for (let i = 1; i < 5; i++) {
        span((67 * i + y * y) % width, y, 4 + (i * y) % 15, (y + i) % 4 ? sea : foam);
      }
    }
    for (let x = 140; x < width; x += 2) {
      const y = Math.floor(142 + (x < 187 ? (187 - x) / 1.4 : 0) + 4 * Math.sin(x / 9));
      const h = 183 + Math.floor(4 * Math.sin(x / 7)) - y;
      rect(x, y, 2, h, dark);
      rect(x, y, 2, 5, dawn ? 0x548278 : 0x243b52);
      span(x, y + h, 2, foam);
    }
    for (const x of [251, 265, 290, 309]) {
      const h = 34 + x % 21;
      for (let y = 0; y < h; y++) {
        const r = Math.floor(y / 5 + (y % 12) / 3);
        span(x - r, 146 - h + y, 2 * r + 1, dark);
      }
    }
    rect(214, 39, 2, 15, dark);
    for (let i = 0; i < 11; i++) span(215 - i, 45 + i, 1 + 2 * i, dark);
    rect(203, 55, 25, 21, dark);
    rect(206, 58, 18, 12, light);
    rect(214, 58, 2, 12, dark);
    for (let i = 0; i < 68; i++) {
      const r = Math.floor(11 + i / 9);
      span(215 - r, 76 + i, r * 2, (i >> 4) % 2 ? 0xb43b38 : 0xf3e6cf);
      span(219, 76 + i, r - 4, (i >> 4) % 2 ? 0x812d41 : 0x8895a4);
    }
    rect(197, 73, 37, 5, dark);
    rect(211, 127, 8, 17, dark);
    rect(211, 84, 5, 8, dark);
    rect(0, 0, 6, 6, dawn ? 0xffffff : 0);
    // Convert adjacent RGB pixels to limited-range BT.601 with shared chroma.
    for (let i = 0; i < pixels.length; i += 2) {
      const at = data + dawn * frame + 2 * i;
      let u = 0, v = 0;
      for (let j = 0; j < 2; j++) {
        const c = pixels[i + j]!;
        const r = c >> 16, g = (c >> 8) & 255, b = c & 255;
        image[at + 2 * j] = 16 + ((66 * r + 129 * g + 25 * b + 128) >> 8);
        u += -38 * r - 74 * g + 112 * b;
        v += 112 * r - 94 * g - 18 * b;
      }
      image[at + 1] = 128 + ((u + 256) >> 9);
      image[at + 3] = 128 + ((v + 256) >> 9);
    }
    // A repeating test signal, 500 Hz at night and 1 kHz at dawn.
    for (let i = 0; i < 96; i++) {
      const at = data + 2 * frame + dawn * tone + 4 * i;
      const sample = Math.round(1800 * Math.sin(Math.PI * i * (1 + dawn) / 48));
      bytes.setInt16(at, sample);
      bytes.setInt16(at + 2, sample);
    }
  }
  return image;
}
