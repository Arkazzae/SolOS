// A plain 3DSX. Its ARM11 program uploads two views of a planet and two
// radar sweeps via GX DMA. A/B/Start select dusk, touch lights the radar.
export function n3ds(): Uint8Array<ArrayBuffer> {
  const top = 400 * 240 * 2;
  const lower = 320 * 240 * 2;
  const size = 2 * (top + lower);
  const text = 32 + 3 * 8;
  const rodata = text + 4096;
  const image = new Uint8Array(rodata + size + 4);
  const view = new DataView(image.buffer);
  const put = (a: number, v: number) => view.setUint32(a, v, true);
  image.set([51, 68, 83, 88, 32, 0, 8, 0]); // 3DSX
  put(16, 4096);
  put(20, size);
  put(32, 1); // one absolute relocation in .text

  // RGB565, columns stored from bottom to top.
  const rgb = (r: number, g: number, b: number) =>
    (Math.min(31, r >> 3) << 11) | (Math.min(63, g >> 2) << 5) | Math.min(31, b >> 3);
  const pixel = (offset: number, x: number, y: number, color: number) =>
    view.setUint16(rodata + offset + 2 * (240 * x + 239 - y), color, true);
  for (const lit of [0, 1]) {
    const accent = lit ? 0xf800 : 0x001f;
    const beam = lit ? 0xffe0 : 0x07ff;
    for (let x = 0; x < 400; x++) {
      const ridge = 180 + Math.sin(x / 23) * 12 + Math.cos(x / 17) * 7 + Math.sin(x / 4) * 3;
      for (let y = 0; y < 240; y++) {
        const h = Math.floor(y / 10);
        let c = lit ? rgb(39 + 10 * h, 22 + 4 * h, 66 + 2 * h)
                    : rgb(8 + 3 * h, 16 + 5 * h, 50 + 6 * h);
        if ((x * 1147 + y * 97 + x * y) % 593 === 1) c = 0xffff;
        const u = x - 219;
        const v = y - 93;
        const ring = u * u + (v + u * 0.26) ** 2 * 17;
        const band = (ring > 9800 && ring < 14400) || (ring > 15300 && ring < 16100);
        const sphere = u * u + v * v <= 61 * 61;
        if (sphere) {
          const t = Math.floor((v + u * 0.26 + 80) / 7) % 4;
          c = (u + 30) ** 2 + (v + 22) ** 2 > 74 ** 2
            ? rgb(56, 32 + 8 * t, 82 + 10 * t) : rgb(255, 133 + 20 * t, 84 + 21 * t);
        }
        if (band && (!sphere || v + u * 0.26 > 0)) c = 0xff16;
        if (y >= ridge) c = 0x39cc;
        if (y >= 194 + Math.sin(x / 31) * 16 + Math.sin(x / 9) * 3) c = 0x2067;
        if (y >= 217 + Math.cos(x / 36) * 11) c = 0x0844;
        if (y < 5 || y >= 235) c = accent;
        pixel(lit * top, x, y, c);
        if (x >= 320) continue;
        const dx = x - 160, dy = y - 120;
        const radius = Math.hypot(dx, dy);
        const sweep = lit ? dx + dy * 2 : dx * 2 + dy;
        c = 0x0844;
        if (radius < 105) {
          c = lit ? 0x3183 : 0x0928;
          if (dx >= 0 && sweep >= 0 && sweep <= 50) c = lit ? 0x7384 : 0x028c;
          if (radius % 34 < 1.5 || dx === 0 || dy === 0) c = lit ? 0x9c44 : 0x0431;
          if (dx >= 0 && sweep <= 2 && sweep >= 0) c = beam;
          if ((dx - 33) ** 2 + (dy + 57) ** 2 <= 16 ||
              (dx + 54) ** 2 + (dy - 20) ** 2 <= 9) c = 0xffff;
        }
        if (y < 5 || y >= 235 || (Math.abs(dx) >= 122 && Math.abs(dx) < 144 &&
            Math.abs(dy) < 84 && y % 16 < 5)) c = beam;
        pixel(top * 2 + lit * lower, x, y, c);
      }
    }
  }

  // r10 = thread command buffer, r11 = srv:, r5/r6/r7 = HID/GSP/CSND,
  // r9 = linear heap returned by ControlMemory. r0..r4 are scratch.
  const code: number[] = [];
  const pool: [number, number][] = [];
  const emit = (...ops: number[]) => code.push(...ops);
  const load = (r: number, value: number, cond = 14) => {
    pool.push([code.length, value]);
    emit((cond << 28) | 0x059f0000 | (r << 12));
  };
  const write = (base: number, offset: number, value: number) => {
    load(0, value);
    emit(0xe5800000 | (base << 16) | offset);
  };
  const svc = (n: number) => emit(0xef000000 | n);
  const send = (r: number) => { emit(0xe1a00000 | r); svc(0x32); };
  const command = (...words: number[]) => words.forEach((v, i) => write(10, i * 4, v));
  const service = (name: string, r: number) => {
    const bytes = new DataView(new TextEncoder().encode(name).buffer);
    command(0x50100, bytes.getUint32(0, true), bytes.getUint32(4, true), 8, 0);
    send(11);
    emit(0xe59a000c | (r << 12));
  };
  const map = (word: number, addr: number, perm: number) => {
    emit(0xe59a0000 | (word * 4));
    load(1, addr);
    load(2, perm);
    load(3, 0x10000000);
    svc(0x1f);
  };

  emit(0xee1daf70, 0xe28aa080); // MRC p15,0,r10,c13,c0,3 and ADD #0x80
  load(1, 0x00100ff0);
  svc(0x2d);
  emit(0xe1a0b001);
  command(0x10002, 0x20, 0);
  send(11);
  service('hid:USER', 5);
  service('gsp::Gpu', 6);
  service('csnd:SND', 7);
  command(0xa0000);
  send(5);
  map(3, 0x10000000, 1);
  command(0x160042, 0, 0, 0xffff8001);
  send(6);
  emit(0xe3a01000);
  svc(0x17);
  emit(0xe58a100c);
  command(0x130042, 1, 0);
  send(6);
  map(4, 0x10001000, 3);

  load(0, 0x10003);
  emit(0xe3a01000, 0xe3a02000);
  load(3, Math.ceil(size / 4096) * 4096);
  emit(0xe3a04003);
  svc(1);
  emit(0xe1a09001);
  load(8, 0x10001800);
  write(8, 32, 0);
  const reloc = pool.length;
  write(8, 36, 4096); // rodata VA after relocation
  emit(0xe5889028);
  write(8, 44, size);
  write(8, 0, 0x100);
  command(0xc0000);
  send(6);

  // Queue a quiet 50% duty test tone on channel 8.
  command(0x10140, 0x3000, 0x2000, 0x2008, 0x2188, 0x2198);
  send(7);
  map(4, 0x10002000, 3);
  command(0x50000);
  send(7);
  load(8, 0x10002000);
  write(8, 0, 0x000fffff);
  write(8, 8, (19043 << 16) | 0x4008);
  write(8, 12, 0x08000800);
  write(8, 20, 3);
  command(0x30040, 0);
  send(7);

  const loop = code.length;
  load(8, 0x10000000);
  const swap = (screen: number, idle: number, active: number) => {
    load(1, idle);
    load(1, active, 1); // LDRNE
    emit(0xe0891001, 0xe58a100c); // address = linear + selected offset
    command(0x50200, screen, 0);
    [0, 480, 2, 0, 0].forEach((v, i) => write(10, 16 + i * 4, v));
    send(6);
  };
  emit(0xe598001c, 0xe310000b); // TST current buttons, #A|B|Start
  swap(0, 0, top);
  emit(0xe59800b8, 0xe0880180, 0xe59000cc, 0xe3100001); // latest touch valid
  swap(1, top * 2, top * 2 + lower);
  load(0, 16000000);
  emit(0xe3a01000);
  svc(10);
  emit(0xea000000 | ((loop - code.length - 2) & 0x00ffffff));

  for (const [i, [at, value]] of pool.entries()) {
    code[at] = code[at]! | ((code.length - at - 2) * 4);
    if (i === reloc) put(rodata + size, 0x10000 | code.length);
    code.push(value);
  }
  code.forEach((v, i) => put(text + i * 4, v));
  image.set(new TextEncoder().encode('srv:'), text + 0xff0);
  return image;
}
