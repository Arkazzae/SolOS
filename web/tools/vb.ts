// A 64 KiB Virtual Boy diagnostic cartridge. The V810 copies two separate
// 2bpp pictures to VIP memory and polls the hardware pad to change the light
// on the planet and the frequency of a VSU oscillator.
export function vb(): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(0x10000);
  const view = new DataView(rom.buffer);
  let pc = 0;
  function half(value: number) {
    view.setUint16(pc, value, true);
    pc += 2;
  }
  function op(code: number, src: number, dst: number, imm?: number) {
    half((code << 10) | (dst << 5) | src);
    if (imm !== undefined) half(imm);
  }
  function constant(reg: number, value: number) {
    if (value >>> 16) op(0x2f, 0, reg, value >>> 16); // movhi
    op(0x2c, value >>> 16 ? reg : 0, reg, value); // ori
  }
  function write(base: number, offset: number, value: number, wide = false) {
    constant(1, value);
    op(wide ? 0x35 : 0x34, base, 1, offset);
  }
  const branch = (cond: number, addr: number) => half(0x8000 | (cond << 9) | ((addr - pc) & 511));
  op(0x1c, 5, 0); // ldsr r0, psw
  constant(2, 0x5f800);
  constant(3, 0x01000000);
  constant(4, 0x02000000);
  write(2, 0x42, 1, true); // reset XP for direct writes
  write(2, 0x22, 1, true);
  write(2, 0x24, 20, true);
  write(2, 0x26, 40, true);
  write(2, 0x28, 20, true);
  write(3, 0x580, 1);
  for (let i = 0; i < 32; ++i) {
    write(3, i * 4, i < 16 ? 4 * i : 4 * (31 - i));
  }
  write(3, 0x404, 0x98); // volume
  write(3, 0x408, 0x60);
  write(3, 0x40c, 6);
  write(3, 0x410, 0xd0);
  write(3, 0x414, 0);
  write(3, 0x418, 0);
  write(3, 0x400, 0x80);
  for (let eye = 0; eye < 2; ++eye) {
    constant(30, 0x07001000 + eye * 0x6000);
    constant(29, eye * 0x10000);
    constant(28, 8 * 0x6000);
    constant(27, 0);
    constant(26, 0);
    op(0x1f, 11, 0); // movbsu
  }
  write(2, 0x22, 0x0302, true); // refresh, sync and display
  const poll = pc;
  write(4, 0x28, 0x84);
  const busy = pc;
  op(0x38, 4, 5, 0x28);
  op(0x2d, 5, 5, 2);
  branch(10, busy);
  op(0x38, 4, 5, 0x10);
  op(0x2d, 5, 5, 4); // A
  op(0x38, 4, 6, 0x14);
  op(0x2d, 6, 6, 16); // Start
  op(12, 6, 5);
  op(0x12, 10, 5); // setf nz
  constant(6, 42);
  op(8, 5, 6);
  op(0x28, 6, 6, 20);
  op(0x35, 2, 6, 0x24); // BRTA = 20 or 62
  op(0x28, 5, 6, 6);
  op(0x34, 3, 6, 0x40c); // change frequency high byte
  branch(5, poll);

  // The reset vector contains a 26-bit PC-relative jump to the program.
  rom.set(new TextEncoder().encode('ORBIT TEST          '), 0xfde0);
  rom.set(new TextEncoder().encode('00VORE'), 0xfdf9);
  pc = 0xfff0;
  const disp = -pc;
  half(0xa800 | ((disp >> 16) & 1023));
  half(disp);

  for (const eye of [0, 1]) {
    const base = 0x1000 + eye * 0x6000;
    const parallax = eye ? 1 : -1;
    const put = (x: number, y: number, color: number) => {
      if (x < 0 || x >= 384 || y < 0 || y >= 224) return;
      const addr = base + x * 64 + (y >> 2);
      const shift = (y & 3) * 2;
      rom[addr] = (rom[addr]! & ~(3 << shift)) | (color << shift);
    };
    for (let i = 1; i < 131; ++i) {
      const x = (113 * i + 13 * i * i) % 383;
      const y = (73 * i + 11 * i * i) % 177;
      put(x, y, i % 3 + 1);
      if (i % 9 === 0) {
        for (const d of [-2, -1, 1, 2]) {
          put(x, y + d, 3 - Math.abs(d));
          put(x + d, y, 3 - Math.abs(d));
        }
      }
    }
    for (let x = 0; x < 384; ++x) {
      const u = x - 192 - 2 * parallax;
      for (let y = 0; y < 180; ++y) {
        const v = y - 93;
        const radius = u * u + v * v;
        const ringY = v + 0.26 * u;
        const ring = u * u + 16 * ringY * ringY;
        if (radius < 57 * 57) {
          const lit = (u - 25) ** 2 + (v - 16) ** 2 > 65 ** 2;
          const stripe = ((y + (x >> 2)) & 15) < 3;
          put(x, y, radius > 54 * 54 ? 3 : lit ? (stripe ? 2 : 3) : 1);
        }
        if (ringY > 0 || radius >= 57 * 57) {
          if (ring > 90 ** 2 && ring < 111 ** 2) put(x, y, ring < 103 ** 2 ? 3 : 2);
          if (ring > 117 ** 2 && ring < 120 ** 2) put(x, y, 1);
        }
      }
      // Three ridgelines with increasing binocular separation.
      for (let i = 0; i < 3; ++i) {
        const pos = x - parallax * (2 + 3 * i);
        const ridge = (n: number) => Math.abs(((pos + 123 + 35 * i) % (2 * n)) - n);
        const top = 149 + i * 19 + Math.floor(ridge(41) * 0.64 + ridge(19) * 0.45);
        for (let y = top; y < 224; ++y) {
          const dot = y - top < 14 && ((x + y * 3) & 7) === 0;
          put(x, y, y === top ? 3 - i : dot ? 2 : i === 0 ? 1 : 0);
        }
      }
    }
  }
  return rom;
}
