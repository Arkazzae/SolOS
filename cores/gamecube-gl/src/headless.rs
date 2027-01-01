//! An OpenGL ES 3.1 context with no window, on the GPU's render node, for the GX thread: it draws
//! into its own framebuffers and reads the copies back, and shares nothing with the host's display.
//! EGL and GBM are opened when asked for, so that a build for a board without them still links.

use std::ffi::{CString, c_char, c_int, c_void};
use std::os::fd::IntoRawFd;

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

const RTLD_NOW: c_int = 2;
const EGL_PLATFORM_GBM: u32 = 0x31d7;
const EGL_OPENGL_ES_API: u32 = 0x30a0;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_WINDOW_BIT: i32 = 0x0004;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_ES3_BIT: i32 = 0x40;
const EGL_NONE: i32 = 0x3038;
const EGL_CONTEXT_MAJOR_VERSION: i32 = 0x3098;
const EGL_CONTEXT_MINOR_VERSION: i32 = 0x30fb;

/// A symbol of a library opened with `dlopen`.
unsafe fn symbol(library: *mut c_void, name: &str) -> Result<*mut c_void, String> {
    let c_name = CString::new(name).unwrap();
    // Safety: the library is open and the name a C string.
    let found = unsafe { dlsym(library, c_name.as_ptr()) };
    if found.is_null() { Err(format!("no {name}")) } else { Ok(found) }
}

unsafe fn library(names: &[&str]) -> Result<*mut c_void, String> {
    for name in names {
        let c_name = CString::new(*name).unwrap();
        // Safety: a C string.
        let library = unsafe { dlopen(c_name.as_ptr(), RTLD_NOW) };
        if !library.is_null() {
            return Ok(library);
        }
    }
    Err(format!("no {}", names[0]))
}

/// Makes a context and leaves it current on this thread for good.
///
/// # Safety
/// The context is current on the calling thread from now on: nothing else may use one there.
pub unsafe fn context() -> Result<glow::Context, String> {
    unsafe {
        let card = std::fs::OpenOptions::new().read(true).write(true).open("/dev/dri/renderD128").map_err(|error| error.to_string())?;
        let gbm = library(&["libgbm.so.1", "libgbm.so"])?;
        let egl = library(&["libEGL.so.1", "libEGL.so"])?;
        let create_device: unsafe extern "C" fn(c_int) -> *mut c_void = std::mem::transmute(symbol(gbm, "gbm_create_device")?);
        let get_display: unsafe extern "C" fn(u32, *mut c_void, *const isize) -> *mut c_void =
            std::mem::transmute(symbol(egl, "eglGetPlatformDisplay")?);
        let initialize: unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32) -> u32 = std::mem::transmute(symbol(egl, "eglInitialize")?);
        let bind_api: unsafe extern "C" fn(u32) -> u32 = std::mem::transmute(symbol(egl, "eglBindAPI")?);
        let choose_config: unsafe extern "C" fn(*mut c_void, *const i32, *mut *mut c_void, i32, *mut i32) -> u32 =
            std::mem::transmute(symbol(egl, "eglChooseConfig")?);
        let create_context: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const i32) -> *mut c_void =
            std::mem::transmute(symbol(egl, "eglCreateContext")?);
        let make_current: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> u32 =
            std::mem::transmute(symbol(egl, "eglMakeCurrent")?);
        let get_proc: unsafe extern "C" fn(*const c_char) -> *const c_void = std::mem::transmute(symbol(egl, "eglGetProcAddress")?);

        // The device lasts as long as the process: the context needs it.
        let device = create_device(card.into_raw_fd());
        if device.is_null() {
            return Err("gbm_create_device".into());
        }
        let display = get_display(EGL_PLATFORM_GBM, device, std::ptr::null());
        let (mut major, mut minor) = (0, 0);
        if display.is_null() || initialize(display, &mut major, &mut minor) == 0 {
            return Err("eglInitialize".into());
        }
        bind_api(EGL_OPENGL_ES_API);
        let attributes = [EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_NONE];
        let (mut config, mut count) = (std::ptr::null_mut(), 0);
        if choose_config(display, attributes.as_ptr(), &mut config, 1, &mut count) == 0 || count == 0 {
            return Err("eglChooseConfig".into());
        }
        let version = [EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 1, EGL_NONE];
        let context = create_context(display, config, std::ptr::null_mut(), version.as_ptr());
        if context.is_null() {
            return Err("eglCreateContext".into());
        }
        if make_current(display, std::ptr::null_mut(), std::ptr::null_mut(), context) == 0 {
            return Err("eglMakeCurrent".into());
        }
        Ok(glow::Context::from_loader_function(|name| {
            let name = CString::new(name).unwrap();
            get_proc(name.as_ptr())
        }))
    }
}
