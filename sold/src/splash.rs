//! The handheld's first picture: Sol's logo and loading bar, from the moment init runs until the
//! frontend's first frame, in place of what the framebuffer held before (docs/ui.md). The frontend
//! needs another second for the GPU, and opens on Start.
//!
//! fb0 is landscape on a portrait panel: a write shows only once a pan has had the display engine
//! turn it, so each step of the bar is a pan. The picture sits on the framebuffer's last whole
//! screen, far from EGL's buffers at its start, and that is also how it knows when to stop: EGL's
//! first frame moves the offset. Nothing has to tell it, and it never draws on the frontend's frames.
//!
//! The picture is solui's own Boot screen at the start of its bar, cut by solui/tools/boot-picture.py
//! around the middle of the screen: it goes in the middle here, on the colour of its corner. Its
//! lowest block of rows is the bar, and the brightest pixel there the colour the bar fills with.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

const PICTURE: &str = "/usr/share/sol/boot.ppm";
const FB: &str = "/dev/fb0";
/// Between steps of the bar; a pan waits for the display as well, so about 30 a second.
const STEP: Duration = Duration::from_millis(16);
/// A frontend that does not come: the picture stays and nothing goes on panning.
const LIMIT: Duration = Duration::from_secs(60);
/// Seconds at which the bar is half full. It nears the end and never reaches it, as a first start
/// takes eight seconds more than the usual one and a bit: the frontend ends it where it is.
const HALF: f32 = 0.6;

// linux/fb.h
const FBIOGET_VSCREENINFO: u64 = 0x4600;
const FBIOGET_FSCREENINFO: u64 = 0x4602;
const FBIOPAN_DISPLAY: u64 = 0x4606;

/// fb_var_screeninfo, as 40 words: those read here by their place.
type Var = [u32; 40];
const XRES: usize = 0;
const YRES: usize = 1;
const YRES_VIRTUAL: usize = 3;
const XOFFSET: usize = 4;
const YOFFSET: usize = 5;
const BITS: usize = 6;
const RED: usize = 8;
const GREEN: usize = 11;
const BLUE: usize = 14;
const ALPHA: usize = 17;

/// fb_fix_screeninfo.
#[repr(C)]
struct Fix {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    kind: u32,
    aux: u32,
    visual: u32,
    xpan: u16,
    ypan: u16,
    ywrap: u16,
    line: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    caps: u16,
    reserved: [u16; 2],
}

/// A binary PPM's size and pixels, three bytes each.
fn ppm(file: &[u8]) -> Option<(usize, usize, &[u8])> {
    let mut at = 0;
    let mut word = || {
        let from = at + file[at..].iter().position(|b| !b.is_ascii_whitespace())?;
        let len = file[from..].iter().position(u8::is_ascii_whitespace)?;
        at = from + len;
        std::str::from_utf8(&file[from..at]).ok()
    };
    if word()? != "P6" { return None; }
    let (w, h): (usize, usize) = (word()?.parse().ok()?, word()?.parse().ok()?);
    if word()? != "255" { return None; }
    let pixels = file.get(at + 1..at + 1 + w * h * 3)?;
    Some((w, h, pixels))
}

/// A picture: width, height, pixels.
type Picture<'a> = (usize, usize, &'a [u8]);

/// Where the bytes of a colour go in a 32-bit pixel. shifts: red, green, blue and alpha.
fn pixel(rgb: &[u8], shifts: [u32; 4]) -> [u8; 4] {
    let [r, g, b, a] = shifts;
    ((rgb[0] as u32) << r | (rgb[1] as u32) << g | (rgb[2] as u32) << b | 0xff << a).to_ne_bytes()
}

/// The screen a framebuffer shows, line by line: the picture in the middle on its corner's colour.
fn frame(picture: Picture, screen: (usize, usize), line: usize, shifts: [u32; 4]) -> Option<Vec<u8>> {
    let (w, h, pixels) = picture;
    let (sw, sh) = screen;
    if w == 0 || h == 0 || w > sw || h > sh || line < sw * 4 { return None; }
    let back = pixel(&pixels[..3], shifts);
    let mut out = vec![0; line * sh];
    for row in out.chunks_exact_mut(line) {
        for p in row[..sw * 4].chunks_exact_mut(4) {
            p.copy_from_slice(&back);
        }
    }
    let (x, y) = ((sw - w) / 2, (sh - h) / 2);
    for (i, rgb) in pixels.chunks_exact(3).enumerate() {
        let at = (y + i / w) * line + (x + i % w) * 4;
        out[at..at + 4].copy_from_slice(&pixel(rgb, shifts));
    }
    Some(out)
}

/// The loading bar: its box and the colour that fills it.
#[derive(Debug, PartialEq)]
struct Bar {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    fill: [u8; 3],
}

/// The bar in a picture: its lowest rows that are not all background, up to the first that is.
fn find_bar(picture: Picture) -> Option<Bar> {
    let (w, h, pixels) = picture;
    let back = pixels.get(..3)?;
    let used = |y: usize| pixels[y * w * 3..(y + 1) * w * 3].chunks_exact(3).any(|p| p != back);
    let end = (0..h).rev().find(|&y| used(y))? + 1;
    let y = (0..end).rev().find(|&y| !used(y)).map_or(0, |y| y + 1);
    let mut bar = Bar { x: w, y, w: 0, h: end - y, fill: [0; 3] };
    let mut right = 0;
    for row in y..end {
        for x in 0..w {
            let p = &pixels[(row * w + x) * 3..][..3];
            if p == back { continue; }
            (bar.x, right) = (bar.x.min(x), right.max(x + 1));
            if p.iter().map(|&c| c as u32).sum::<u32>() > bar.fill.iter().map(|&c| c as u32).sum() {
                bar.fill.copy_from_slice(p);
            }
        }
    }
    bar.w = right - bar.x;
    Some(bar)
}

/// How much of the pixel at x, y of a bar a fill w long covers: a capsule as high as the bar.
fn covered(x: f32, y: f32, w: f32, h: f32) -> f32 {
    let r = h / 2.0;
    let along = x.clamp(r, (w - r).max(r));
    let off = ((x - along).powi(2) + (y - r).powi(2)).sqrt() - r;
    (0.5 - off).clamp(0.0, 1.0)
}

/// The bar's rows at a share, on the screen as frame() made it. x and y are the screen's here.
fn bar_rows(screen: &[u8], line: usize, bar: &Bar, fill: [u8; 4], share: f32) -> Vec<u8> {
    let len = (bar.w as f32 * share).max(bar.h as f32);
    let mut out = Vec::with_capacity(bar.w * bar.h * 4);
    for y in 0..bar.h {
        for x in 0..bar.w {
            let at = (bar.y + y) * line + (bar.x + x) * 4;
            let cover = covered(x as f32 + 0.5, y as f32 + 0.5, len, bar.h as f32);
            for c in 0..4 {
                let (from, to) = (screen[at + c] as f32, fill[c] as f32);
                out.push((from + (to - from) * cover + 0.5) as u8);
            }
        }
    }
    out
}

/// How far the bar has come after so many seconds.
fn share(secs: f32) -> f32 {
    secs / (secs + HALF)
}

fn last_error() -> String {
    format!("{FB}: {}", std::io::Error::last_os_error())
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let file = fs::read(PICTURE).map_err(|e| format!("{PICTURE}: {e}"))?;
    let picture = ppm(&file).ok_or(format!("{PICTURE}: not a picture"))?;
    let bar = find_bar(picture).ok_or(format!("{PICTURE}: no bar"))?;
    let fb = OpenOptions::new().read(true).write(true).open(FB).map_err(|e| format!("{FB}: {e}"))?;
    let fd = fb.as_raw_fd();
    let mut var: Var = [0; 40];
    let mut fix: Fix = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, var.as_mut_ptr()) } != 0
        || unsafe { libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut fix as *mut Fix) } != 0
    {
        return Err(last_error().into());
    }
    if var[BITS] != 32 { return Err(format!("{FB}: {} bits a pixel", var[BITS]).into()); }
    let (screen, line) = ((var[XRES] as usize, var[YRES] as usize), fix.line as usize);
    let shifts = [var[RED], var[GREEN], var[BLUE], var[ALPHA]];
    let out = frame(picture, screen, line, shifts).ok_or(format!("{PICTURE}: does not fit the screen"))?;

    let top = (var[YRES_VIRTUAL] / var[YRES]).saturating_sub(1) * var[YRES];
    if top == 0 { return Err(format!("{FB}: no room for a screen of its own").into()); }
    let len = top as usize * line + out.len();
    let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
    if map == libc::MAP_FAILED { return Err(last_error().into()); }
    let shown = unsafe { (map as *mut u8).add(top as usize * line) };
    unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), shown, out.len()) };

    let at = ((screen.0 - picture.0) / 2 + bar.x, (screen.1 - picture.1) / 2 + bar.y);
    let (fill, bar) = (pixel(&bar.fill, shifts), Bar { x: at.0, y: at.1, ..bar });
    (var[XOFFSET], var[YOFFSET]) = (0, top);
    let started = Instant::now();
    while started.elapsed() < LIMIT {
        let rows = bar_rows(&out, line, &bar, fill, share(started.elapsed().as_secs_f32()));
        for (y, row) in rows.chunks_exact(bar.w * 4).enumerate() {
            let to = unsafe { shown.add((bar.y + y) * line + bar.x * 4) };
            unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), to, row.len()) };
        }
        if unsafe { libc::ioctl(fd, FBIOPAN_DISPLAY as _, var.as_mut_ptr()) } != 0 { return Err(last_error().into()); }
        std::thread::sleep(STEP);
        let mut now: Var = [0; 40];
        if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, now.as_mut_ptr()) } != 0 { return Err(last_error().into()); }
        if now[YOFFSET] != top { break; }
    }
    let _ = fs::write("/dev/kmsg", "sol: boot picture ended\n");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BGRA: [u32; 4] = [16, 8, 0, 24];

    fn px(out: &[u8], line: usize, x: usize, y: usize) -> [u8; 4] {
        out[y * line + x * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn reads_a_ppm() {
        let file = b"P6\n2 1\n255\n\x01\x02\x03\x04\x05\x06";
        assert_eq!(ppm(file), Some((2, 1, &file[11..])));
    }

    #[test]
    fn a_pixel_may_be_whitespace() {
        // After the one byte ending the header, the pixels start, whatever they are.
        let file = b"P6 1 1 255 \n\t ";
        assert_eq!(ppm(file), Some((1, 1, &b"\n\t "[..])));
    }

    #[test]
    fn refuses_what_is_no_ppm() {
        assert_eq!(ppm(b"P5\n1 1\n255\n\0"), None);
        assert_eq!(ppm(b"P6\n1 1\n65535\n\0\0\0\0\0\0"), None);
        assert_eq!(ppm(b"P6\n2 2\n255\n\0\0\0"), None);
        assert_eq!(ppm(b""), None);
    }

    #[test]
    fn the_picture_goes_in_the_middle_on_its_corners_colour() {
        // Corner #0a0b0c, then one white pixel: a 2x1 picture on a 6x3 screen, 8 spare bytes a line.
        let pixels = [0x0a, 0x0b, 0x0c, 0xff, 0xff, 0xff];
        let line = 6 * 4 + 8;
        let out = frame((2, 1, &pixels), (6, 3), line, BGRA).unwrap();
        assert_eq!(out.len(), line * 3);
        let back = [0x0c, 0x0b, 0x0a, 0xff];
        assert_eq!(px(&out, line, 0, 0), back);
        assert_eq!(px(&out, line, 5, 2), back);
        assert_eq!(px(&out, line, 2, 1), back);
        assert_eq!(px(&out, line, 3, 1), [0xff; 4]);
        assert_eq!(px(&out, line, 4, 1), back);
        assert_eq!(&out[6 * 4..line], &[0; 8]);
    }

    #[test]
    fn follows_the_framebuffers_channels() {
        let out = frame((1, 1, &[1, 2, 3]), (1, 1), 4, [0, 8, 16, 24]).unwrap();
        assert_eq!(out, [1, 2, 3, 0xff]);
    }

    /// Rows of a picture 6 wide, from one letter each: . background, # logo, - bar's track, = its fill.
    fn drawn(rows: &[&str]) -> Vec<u8> {
        let colour = |c| match c { '.' => [0, 0, 0], '#' => [200, 90, 40], '-' => [50, 50, 50], _ => [240, 240, 230] };
        rows.iter().flat_map(|r| r.chars().flat_map(colour)).collect()
    }

    #[test]
    fn the_bar_is_the_lowest_block_of_rows() {
        let pixels = drawn(&["......", ".####.", "......", ".=---.", ".----.", "......"]);
        let bar = find_bar((6, 6, &pixels));
        assert_eq!(bar, Some(Bar { x: 1, y: 3, w: 4, h: 2, fill: [240, 240, 230] }));
    }

    #[test]
    fn a_blank_picture_has_no_bar() {
        assert_eq!(find_bar((6, 2, &drawn(&["......", "......"]))), None);
    }

    #[test]
    fn the_bar_fills_from_the_left_over_its_track() {
        let (track, fill) = ([50, 50, 50, 0xff], [240, 240, 230, 0xff]);
        let bar = Bar { x: 1, y: 1, w: 40, h: 4, fill: [240, 240, 230] };
        let line = 42 * 4;
        let mut screen = vec![0; line * 6];
        for y in 1..5 {
            for x in 1..41 { screen[y * line + x * 4..][..4].copy_from_slice(&track); }
        }
        let rows = bar_rows(&screen, line, &bar, fill, 0.5);
        assert_eq!(rows.len(), 40 * 4 * 4);
        let at = |x: usize, y: usize| -> [u8; 4] { rows[(y * 40 + x) * 4..][..4].try_into().unwrap() };
        assert_eq!(at(10, 1), fill);
        assert_eq!(at(17, 2), fill);
        assert_eq!(at(30, 1), track);
        assert_eq!(at(39, 2), track);
    }

    #[test]
    fn an_early_bar_is_a_round_end_not_a_sliver() {
        let bar = Bar { x: 0, y: 0, w: 40, h: 4, fill: [255; 3] };
        let screen = vec![0; 40 * 4 * 4];
        let rows = bar_rows(&screen, 40 * 4, &bar, [255; 4], 0.0);
        assert_eq!(rows[(1 * 40 + 1) * 4], 255);
        assert_eq!(rows[(1 * 40 + 6) * 4], 0);
    }

    #[test]
    fn the_bar_nears_the_end_and_never_gets_there() {
        assert_eq!(share(0.0), 0.0);
        assert_eq!(share(HALF), 0.5);
        assert!(share(1.3) > 0.6 && share(1.3) < 0.75);
        assert!(share(10.0) < 1.0 && share(10.0) > share(5.0));
    }

    #[test]
    fn refuses_a_picture_larger_than_the_screen() {
        assert_eq!(frame((2, 1, &[0; 6]), (1, 1), 4, BGRA), None);
        assert_eq!(frame((1, 2, &[0; 6]), (1, 1), 4, BGRA), None);
        assert_eq!(frame((1, 1, &[0; 3]), (2, 1), 4, BGRA), None);
    }
}
