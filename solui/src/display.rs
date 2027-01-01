//! Presentation shared by the frontend and game host. Raspberry Pis use KMS page flips; the
//! TrimUI uses PowerVR's fbdev EGL window. The offscreen path exercises the same runtime and
//! surface handover on a PC. EGL 1.4 suffices, and a handheld build needs neither DRM nor GBM.

use std::error::Error;
use std::time::{Duration, Instant};

use glow::HasContext;

use crate::{device::Device, gl::Egl};

#[cfg(feature = "kms")]
use drm::{Device as _, control::{Device as _, Event, PageFlipFlags, framebuffer}};

/// An output's backend, selected without probing or changing unrelated hardware.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind { Kms, Fbdev, Offscreen }

impl Kind {
    pub fn select(device: &Device, asked: Option<&str>) -> Result<Kind, String> {
        match asked {
            None | Some("") | Some("auto") => Ok(if device.handheld() { Kind::Fbdev } else { Kind::Kms }),
            Some("kms") => Ok(Kind::Kms),
            Some("fbdev") => Ok(Kind::Fbdev),
            Some("offscreen") => Ok(Kind::Offscreen),
            Some(s) => Err(format!("unknown SOL_DISPLAY={s}; expected auto, kms, fbdev or offscreen")),
        }
    }
}

pub struct Display {
    // Destroy EGL before the GBM surface, and its buffers before the GBM device.
    egl: Egl,
    backend: Backend,
    size: (u32, u32),
    first: bool,
    last_swap: Instant,
}

enum Backend {
    #[cfg(feature = "kms")]
    Kms(Kms),
    Fbdev,
    Offscreen,
}

#[cfg(feature = "kms")]
struct Kms {
    pending: Option<gbm::BufferObject<framebuffer::Handle>>,
    shown: Option<gbm::BufferObject<framebuffer::Handle>>,
    surface: gbm::Surface<framebuffer::Handle>,
    gbm: gbm::Device<crate::kms::Card>,
    output: crate::kms::Output,
    mode: drm::control::Mode,
}

/// A swap either completes now (fbdev/offscreen) or waits for a KMS page flip.
pub struct Presented {
    pub first: bool,
    pub at: Option<Duration>,
}

impl Display {
    pub fn open(device: &Device, p720: bool) -> Result<Display, Box<dyn Error>> {
        let asked = std::env::var("SOL_DISPLAY").ok();
        match Kind::select(device, asked.as_deref())? {
            Kind::Fbdev => {
                let egl = Egl::fbdev()?;
                let size = egl.size()?;
                Ok(Self::new(egl, Backend::Fbdev, size))
            }
            Kind::Offscreen => Self::offscreen(if device.handheld() || p720 { (1280, 720) } else { (1920, 1080) }),
            #[cfg(feature = "kms")]
            Kind::Kms => Self::kms(p720),
            #[cfg(not(feature = "kms"))]
            Kind::Kms => Err("KMS support was disabled at build time; use fbdev on the handheld".into()),
        }
    }

    fn new(egl: Egl, backend: Backend, size: (u32, u32)) -> Display {
        Display { egl, backend, size, first: true, last_swap: Instant::now() }
    }

    pub fn offscreen(size: (u32, u32)) -> Result<Display, Box<dyn Error>> {
        Ok(Self::new(Egl::pbuffer(size.0, size.1)?, Backend::Offscreen, size))
    }

    #[cfg(feature = "kms")]
    fn kms(p720: bool) -> Result<Display, Box<dyn Error>> {
        let gbm = gbm::Device::new(crate::kms::Card::open_display()?)?;
        acquire(&gbm)?;
        let output = crate::kms::find_hdmi(&gbm)?;
        let mode = if p720 { crate::kms::cea_720p60() } else { crate::kms::cea_1080p60() };
        let (w, h) = mode.size();
        let size = (u32::from(w), u32::from(h));
        let flags = gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING;
        let surface = gbm.create_surface(size.0, size.1, gbm::Format::Xrgb8888, flags)?;
        let egl = Egl::new(&gbm, &surface)?;
        let kms = Kms { pending: None, shown: None, surface, gbm, output, mode };
        Ok(Self::new(egl, Backend::Kms(kms), size))
    }

    pub fn size(&self) -> (u32, u32) { self.size }
    pub fn glow(&self) -> glow::Context { self.egl.glow() }
    pub fn period(&self) -> Duration { Duration::from_secs_f64(1.0 / 60.0) }

    pub fn hdmi_port(&self) -> Option<u32> {
        match &self.backend {
            #[cfg(feature = "kms")]
            Backend::Kms(kms) => Some(kms.output.port),
            _ => None,
        }
    }

    pub fn name(&self) -> String {
        match &self.backend {
            #[cfg(feature = "kms")]
            Backend::Kms(kms) => format!("HDMI-A-{}", kms.output.port),
            Backend::Fbdev => "fbdev EGL".into(),
            Backend::Offscreen => "offscreen EGL".into(),
        }
    }

    /// The frame just drawn, before swapping. Useful on a unit and on the offscreen runtime;
    /// unlike a core's Quick Resume frame, this includes scaling and the display's black bars.
    pub fn capture(&self, gl: &glow::Context, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        let (w, h) = self.size;
        let mut pixels = vec![0u8; w as usize * h as usize * 4];
        unsafe {
            gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)));
        }
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        write!(file, "P6\n{w} {h}\n255\n")?;
        for row in pixels.chunks_exact(w as usize * 4).rev() {
            for rgba in row.chunks_exact(4) { file.write_all(&rgba[..3])?; }
        }
        file.flush()
    }

    pub fn pending(&self) -> bool {
        match &self.backend {
            #[cfg(feature = "kms")]
            Backend::Kms(kms) => kms.pending.is_some(),
            _ => false,
        }
    }

    /// The prior frame is on screen, and its previous buffer may be reused.
    pub fn finish(&mut self) -> Result<Option<Duration>, Box<dyn Error>> {
        #[cfg(feature = "kms")]
        if let Backend::Kms(kms) = &mut self.backend
            && let Some(bo) = kms.pending.take()
        {
            let at = loop {
                let events = kms.gbm.receive_events()?;
                if let Some(at) = events.into_iter().find_map(|e| match e {
                    Event::PageFlip(flip) => Some(flip.duration), _ => None,
                }) { break at; }
            };
            kms.shown = Some(bo);
            return Ok(Some(at));
        }
        Ok(None)
    }

    pub fn present(&mut self) -> Result<Presented, Box<dyn Error>> {
        if self.pending() { return Err("a frame is still waiting for its page flip".into()); }
        self.egl.swap_buffers()?;
        let first = std::mem::replace(&mut self.first, false);
        #[cfg(feature = "kms")]
        if let Backend::Kms(kms) = &mut self.backend {
            let mut bo = unsafe { kms.surface.lock_front_buffer()? };
            let fb = match bo.userdata() {
                Some(&fb) => fb,
                None => {
                    let fb = kms.gbm.add_framebuffer(&bo, 24, 32)?;
                    bo.set_userdata(fb);
                    fb
                }
            };
            if kms.shown.is_none() {
                kms.gbm.set_crtc(kms.output.crtc, Some(fb), (0, 0), &[kms.output.connector], Some(kms.mode))?;
                kms.shown = Some(bo);
                return Ok(Presented { first, at: Some(monotonic()) });
            }
            kms.gbm.page_flip(kms.output.crtc, fb, PageFlipFlags::EVENT, None)?;
            kms.pending = Some(bo);
            return Ok(Presented { first, at: None });
        }
        if matches!(self.backend, Backend::Offscreen) {
            // A pbuffer has no vblank. Keep a fixed refresh clock so sleep
            // overshoot does not accumulate. Drop missed periods after a stall.
            let period = self.period();
            let next = self.last_swap + period;
            let now = Instant::now();
            if now < next {
                std::thread::sleep(next - now);
            }
            self.last_swap = if now >= next + period { now } else { next };
        } else {
            self.last_swap = Instant::now();
        }
        Ok(Presented { first, at: Some(monotonic()) })
    }

    /// On a handheld the hardware adapter darkens the backlight. HDMI loses its signal.
    pub fn blank(&mut self) -> Result<(), Box<dyn Error>> {
        self.finish()?;
        #[cfg(feature = "kms")]
        if let Backend::Kms(kms) = &self.backend {
            kms.gbm.set_crtc(kms.output.crtc, None, (0, 0), &[], None)?;
        }
        Ok(())
    }

    pub fn restore(&self) -> Result<(), Box<dyn Error>> {
        #[cfg(feature = "kms")]
        if let Backend::Kms(kms) = &self.backend
            && let Some(&fb) = kms.shown.as_ref().and_then(|bo| bo.userdata())
        {
            kms.gbm.set_crtc(kms.output.crtc, Some(fb), (0, 0), &[kms.output.connector], Some(kms.mode))?;
        }
        Ok(())
    }

    pub fn release(&mut self, gl: &glow::Context) -> Result<(), Box<dyn Error>> {
        self.finish()?;
        unsafe { gl.finish(); }
        match &self.backend {
            #[cfg(feature = "kms")]
            Backend::Kms(kms) => kms.gbm.release_master_lock()?,
            _ => self.egl.release()?,
        }
        Ok(())
    }

    pub fn take(&mut self) -> Result<(), Box<dyn Error>> {
        self.take_over()?;
        self.restore()
    }

    /// The display back with what is on the screen left there until the next frame flips over it:
    /// a game's menu over the host's last picture, rather than this side's own older frame between.
    pub fn take_over(&mut self) -> Result<(), Box<dyn Error>> {
        #[cfg(feature = "kms")]
        if let Backend::Kms(kms) = &self.backend { acquire(&kms.gbm)?; }
        self.egl.resume()?;
        self.last_swap = Instant::now();
        Ok(())
    }
}

#[cfg(feature = "kms")]
fn acquire(gbm: &gbm::Device<crate::kms::Card>) -> std::io::Result<()> {
    for i in 0..100 {
        match gbm.acquire_master_lock() {
            Ok(()) => return Ok(()),
            Err(e) if i == 99 => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    unreachable!()
}

/// Same clock as KMS flip timestamps, so presentation backends share the frame scheduler.
pub fn monotonic() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}
