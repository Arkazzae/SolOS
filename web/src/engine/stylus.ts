// The same centred fit as Screen.present, in CSS pixels. Only the bottom half is touch-sensitive.
type Point = [number, number];
type Handheld = 'nds' | 'n3ds';

export function touchPoint(x: number, y: number, width: number, height: number, system: Handheld = 'nds'): Point | null {
  // The 320-pixel lower screen is centred under a 400-pixel upper screen on 3DS.
  const [frameWidth, touchWidth, touchHeight] = system === 'n3ds' ? [400, 320, 240] as const : [256, 256, 192] as const;
  const scale = Math.min(width / frameWidth, height / (2 * touchHeight));
  if (scale <= 0) return null;
  const u = Math.floor((x - width / 2) / scale + touchWidth / 2);
  const v = Math.floor((y - height / 2) / scale);
  return u >= 0 && u < touchWidth && v >= 0 && v < touchHeight ? [u, v] : null;
}

/** One pen, whether a mouse, finger or stylus. Sample with the rest of the input so a
 * short tap between animation frames still reaches the game. */
export class Stylus {
  private id: number | null = null;
  private held: Point | null = null;
  private pending: Point | null = null;
  private readonly events = new AbortController();

  constructor(canvas: HTMLCanvasElement, system: Handheld) {
    const options = { signal: this.events.signal };
    const position = (event: PointerEvent) => {
      const box = canvas.getBoundingClientRect();
      return touchPoint(event.clientX - box.left, event.clientY - box.top, box.width, box.height, system);
    };
    canvas.addEventListener('pointerdown', (event) => {
      if (this.id !== null || event.button !== 0) return;
      const at = position(event);
      if (!at) return;
      canvas.setPointerCapture(event.pointerId);
      this.id = event.pointerId;
      this.pending = this.held = at;
    }, options);
    canvas.addEventListener('pointermove', (event) => {
      if (event.pointerId === this.id) this.held = position(event);
    }, options);
    canvas.addEventListener('pointerup', (event) => {
      if (event.pointerId !== this.id) return;
      this.id = this.held = null;
    }, options);
    const cancel = (event: PointerEvent) => {
      if (event.pointerId === this.id) this.clear();
    };
    canvas.addEventListener('pointercancel', cancel, options);
    canvas.addEventListener('lostpointercapture', cancel, options);
    window.addEventListener('blur', () => this.clear(), options);
  }

  sample(): Point {
    const at = this.pending ?? this.held;
    this.pending = null;
    return at ?? [-1, -1];
  }

  clear(): void {
    this.id = this.held = this.pending = null;
  }

  stop(): void {
    this.events.abort();
    this.clear();
  }
}
