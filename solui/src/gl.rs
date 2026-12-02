//! EGL/GLES 2 on GBM, PowerVR's NullWS framebuffer or Mesa offscreen. Only EGL 1.4 entry points
//! are linked: Mesa's platform extension is resolved at runtime. A window can be given up while
//! retaining the context and its textures, then recreated when the other process gives it back.

use std::ffi::{CString, c_char, c_void};
#[cfg(feature = "kms")]
use std::os::fd::AsFd;

#[cfg(feature = "kms")]
use gbm::AsRaw;
use khronos_egl as egl;

// libEGL is linked directly; khronos-egl's static mode leaves that to us.
#[link(name = "EGL")]
unsafe extern "C" {}

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(file: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(library: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(library: *mut c_void) -> i32;
}

/// EGL 1.4 need only resolve extensions. Keep GLES loaded for implementations which return no
/// core functions from eglGetProcAddress (the SDL fbdev path uses the same fallback).
struct Gles(*mut c_void);

impl Gles {
    fn open() -> Gles {
        for name in [c"libGLESv2.so.2", c"libGLESv2.so"] {
            let library = unsafe { dlopen(name.as_ptr(), 1) }; // RTLD_LAZY | RTLD_LOCAL
            if !library.is_null() { return Gles(library); }
        }
        Gles(std::ptr::null_mut())
    }

    fn symbol(&self, name: &str) -> *const c_void {
        if self.0.is_null() { return std::ptr::null(); }
        let Ok(name) = CString::new(name) else { return std::ptr::null() };
        unsafe { dlsym(self.0, name.as_ptr()).cast_const() }
    }
}

impl Drop for Gles {
    fn drop(&mut self) {
        if !self.0.is_null() { unsafe { dlclose(self.0); } }
    }
}

#[cfg(feature = "kms")]
const PLATFORM_GBM_KHR: egl::Enum = 0x31D7;
const PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
/// GBM_FORMAT_XRGB8888, which the scanout buffers use.
#[cfg(feature = "kms")]
const GBM_FORMAT_XRGB8888: egl::Int = 0x3432_5258;

pub struct Egl {
    pub egl: egl::Instance<egl::Static>,
    pub display: egl::Display,
    /// None off screen.
    pub surface: Option<egl::Surface>,
    /// Current for the life of the process.
    context: egl::Context,
    config: egl::Config,
    kind: SurfaceKind,
    gles: Gles,
}

#[derive(Clone, Copy)]
enum SurfaceKind {
    Window(*mut c_void),
    Pbuffer(i32, i32),
    Surfaceless,
}

/// EGL 1.4's platform extension: the stock PowerVR library need not export any EGL 1.5 symbols.
fn platform(egl: &egl::Instance<egl::Static>, id: u32, native: *mut c_void) -> Result<egl::Display, egl::Error> {
    let address = egl.get_proc_address("eglGetPlatformDisplayEXT").ok_or(egl::Error::BadDisplay)?;
    let get: unsafe extern "system" fn(u32, *mut c_void, *const i32) -> *mut c_void = unsafe {
        std::mem::transmute(address)
    };
    let display = unsafe { get(id, native, [egl::NONE].as_ptr()) };
    if display.is_null() { return Err(egl::Error::BadDisplay); }
    Ok(unsafe { egl::Display::from_ptr(display) })
}

impl Egl {
    #[cfg(feature = "kms")]
    pub fn new<T: AsFd, U: 'static>(
        gbm: &gbm::Device<T>,
        window: &gbm::Surface<U>,
    ) -> Result<Egl, egl::Error> {
        let egl = egl::Instance::new(egl::Static);
        let display = platform(&egl, PLATFORM_GBM_KHR, gbm.as_raw() as *mut c_void)?;
        egl.initialize(display)?;
        egl.bind_api(egl::OPENGL_ES_API)?;

        let mut configs = Vec::with_capacity(64);
        egl.choose_config(
            display,
            &[
                egl::SURFACE_TYPE,
                egl::WINDOW_BIT,
                egl::RENDERABLE_TYPE,
                egl::OPENGL_ES2_BIT,
                egl::RED_SIZE,
                8,
                egl::GREEN_SIZE,
                8,
                egl::BLUE_SIZE,
                8,
                egl::NONE,
            ],
            &mut configs,
        )?;
        // EGL may offer several 8-bit configs; the one matching the GBM
        // surface's format is the one that can be scanned out.
        let config = configs
            .into_iter()
            .find(|&c| {
                egl.get_config_attrib(display, c, egl::NATIVE_VISUAL_ID)
                    .is_ok_and(|id| id == GBM_FORMAT_XRGB8888)
            })
            .ok_or(egl::Error::BadConfig)?;

        Self::with_config(egl, display, config, SurfaceKind::Window(window.as_raw() as *mut c_void))
    }

    /// PowerVR's NullWS/fbdev path, as Knulli's GE8300 SDL backend uses it: both native handles
    /// are null. The driver owns presentation; no DRM node, GBM surface or EGL 1.5 entry points.
    pub fn fbdev() -> Result<Egl, egl::Error> {
        let egl = egl::Instance::new(egl::Static);
        let display = unsafe { egl.get_display(std::ptr::null_mut()) }.ok_or(egl::Error::BadDisplay)?;
        Self::configured(egl, display, SurfaceKind::Window(std::ptr::null_mut()))
    }

    /// A context with no surface, drawing only into framebuffer objects (the headless renderer).
    pub fn surfaceless() -> Result<Egl, egl::Error> {
        let egl = egl::Instance::new(egl::Static);
        let display = platform(&egl, PLATFORM_SURFACELESS_MESA, std::ptr::null_mut())?;
        Self::configured(egl, display, SurfaceKind::Surfaceless)
    }

    /// A real drawable on Mesa with no physical display, for testing the runtime and handovers.
    pub fn pbuffer(w: u32, h: u32) -> Result<Egl, egl::Error> {
        if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 {
            return Err(egl::Error::BadParameter);
        }
        let egl = egl::Instance::new(egl::Static);
        let display = platform(&egl, PLATFORM_SURFACELESS_MESA, std::ptr::null_mut())?;
        Self::configured(egl, display, SurfaceKind::Pbuffer(w as i32, h as i32))
    }

    fn configured(egl: egl::Instance<egl::Static>, display: egl::Display, kind: SurfaceKind) -> Result<Egl, egl::Error> {
        egl.initialize(display)?;
        egl.bind_api(egl::OPENGL_ES_API)?;
        let surface = if matches!(kind, SurfaceKind::Window(_)) { egl::WINDOW_BIT } else { egl::PBUFFER_BIT };
        let config = egl.choose_first_config(display, &[
            egl::SURFACE_TYPE, surface, egl::RENDERABLE_TYPE, egl::OPENGL_ES2_BIT,
            egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::NONE,
        ])?.ok_or(egl::Error::BadConfig)?;
        Self::with_config(egl, display, config, kind)
    }

    fn with_config(
        egl: egl::Instance<egl::Static>, display: egl::Display, config: egl::Config, kind: SurfaceKind,
    ) -> Result<Egl, egl::Error> {
        let context = egl.create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE])?;
        let mut own = Egl { egl, display, surface: None, context, config, kind, gles: Gles::open() };
        own.resume()?;
        Ok(own)
    }

    /// Give the native window back while retaining textures, programs and the context. A second
    /// process can create its framebuffer surface while this process waits for it.
    pub fn release(&mut self) -> Result<(), egl::Error> {
        self.egl.make_current(self.display, None, None, None)?;
        if let Some(surface) = self.surface {
            self.egl.destroy_surface(self.display, surface)?;
            self.surface = None;
        }
        Ok(())
    }

    pub fn resume(&mut self) -> Result<(), egl::Error> {
        if self.surface.is_none() {
            self.surface = match self.kind {
                SurfaceKind::Window(native) => Some(unsafe {
                    self.egl.create_window_surface(self.display, self.config, native, None)?
                }),
                SurfaceKind::Pbuffer(w, h) => Some(self.egl.create_pbuffer_surface(
                    self.display, self.config, &[egl::WIDTH, w, egl::HEIGHT, h, egl::NONE],
                )?),
                SurfaceKind::Surfaceless => None,
            };
        }
        self.egl.make_current(self.display, self.surface, self.surface, Some(self.context))?;
        if self.surface.is_some() {
            self.egl.swap_interval(self.display, 1)?;
        }
        Ok(())
    }

    pub fn size(&self) -> Result<(u32, u32), egl::Error> {
        let surface = self.surface.ok_or(egl::Error::BadSurface)?;
        let w = self.egl.query_surface(self.display, surface, egl::WIDTH)?;
        let h = self.egl.query_surface(self.display, surface, egl::HEIGHT)?;
        if w <= 0 || h <= 0 { return Err(egl::Error::BadSurface); }
        Ok((w as u32, h as u32))
    }

    pub fn glow(&self) -> glow::Context {
        unsafe {
            glow::Context::from_loader_function(|name| {
                let address = self.egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void);
                // The TrimUI's PowerVR EGL (1.4) answers a core function's name with no address but
                // not with null either: glow takes a value below 8 or all ones as none, and so must
                // we, or glGetString is never looked up in libGLESv2 (the first start on a unit).
                if (address as usize) < 8 || address as usize == usize::MAX { self.gles.symbol(name) } else { address }
            })
        }
    }

    pub fn swap_buffers(&self) -> Result<(), egl::Error> {
        match self.surface {
            Some(surface) => self.egl.swap_buffers(self.display, surface),
            None => Ok(()),
        }
    }
}

impl Drop for Egl {
    fn drop(&mut self) {
        // Another context may already be current (two offscreen runtimes in a handover test).
        if self.egl.get_current_context() == Some(self.context) {
            let _ = self.egl.make_current(self.display, None, None, None);
        }
        if let Some(surface) = self.surface.take() {
            let _ = self.egl.destroy_surface(self.display, surface);
        }
        let _ = self.egl.destroy_context(self.display, self.context);
        // Do not eglTerminate a shared process display: it would invalidate other live contexts.
    }
}
