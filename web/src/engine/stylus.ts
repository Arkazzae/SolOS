// The same centred fit as Screen.present, in CSS pixels. Only the bottom half is touch-sensitive.
type Point = [number, number];

export function touchPoint(x: number, y: number, width: number, height: number): Point | null {
  const scale = Math.min(width / 256, height / 384);
  if (scale <= 0) return null;
  const u = Math.floor((x - width / 2) / scale + 128);
  const v = Math.floor((y - height / 2) / scale);
  return u >= 0 && u < 256 && v >= 0 && v < 192 ? [u, v] : null;
}

/** One pen, whether a mouse, finger or stylus. Sample with the rest of the input so a
 * short tap between animation frames still reaches the game. */
export class Stylus {
  private id: number | null = null;
  private held: Point | null = null;
  private pending: Point | null = null;
  private readonly events = new AbortController();

  constructor(canvas: HTMLCanvasElement) {
    const options = { signal: this.events.signal };
    const position = (event: PointerEvent) => {
      const box = canvas.getBoundingClientRect();
      return touchPoint(event.clientX - box.left, event.clientY - box.top, box.width, box.height);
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
