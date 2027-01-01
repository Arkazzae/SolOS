//! An OpenGL ES 3 context for the boards the console runs on, opened when asked for (EGL, GBM and the GLES
//! library are loaded with `dlopen`, so a build for a board without them still links):
//!
//! - `Kind::Fbdev`: PowerVR's NullWS path, the TrimUI Smart Pro's: both native handles are null, the
//!   driver owns presentation, and the context needs a window surface to be current (as `solui::gl::Egl::fbdev`).
//! - `Kind::Gbm`: a render node (`/dev/dri/renderD128`) through GBM with no surface, as the Pi 5's Mesa wants.
//! - `Kind::Surfaceless`: Mesa's surfaceless platform, for a PC or a server with no GPU (llvmpipe).
//!
//! `open` leaves the context current for the process lifetime. `open_worker` scopes it to one game.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::AsRawFd;
use std::ptr::null_mut;

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(library: *mut c_void) -> c_int;
}

const RTLD_NOW: c_int = 2;
const EGL_PLATFORM_GBM: u32 = 0x31d7;
const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31dd;
const EGL_OPENGL_ES_API: u32 = 0x30a0;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_WINDOW_BIT: i32 = 0x0004;
const EGL_DONT_CARE: i32 = -1;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_ES2_BIT: i32 = 0x0004;
const EGL_OPENGL_ES3_BIT: i32 = 0x0040;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_NONE: i32 = 0x3038;
/// EGL_CONTEXT_CLIENT_VERSION in EGL 1.3 and EGL_CONTEXT_MAJOR_VERSION in 1.5: one value, so an EGL 1.4 driver knows it.
const EGL_CONTEXT_MAJOR_VERSION: i32 = 0x3098;
const EGL_VENDOR: i32 = 0x3053;
const EGL_VERSION: i32 = 0x3054;
const EGL_EXTENSIONS: i32 = 0x3055;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fbdev,
    Gbm,
    Surfaceless,
}

pub struct Context {
    pub gl: glow::Context,
    /// What EGL said about itself, and which ES version the context was asked for.
    pub description: String,
}

type Display = *mut c_void;
type MakeCurrent = unsafe extern "C" fn(Display, *mut c_void, *mut c_void, *mut c_void) -> u32;

struct Library(*mut c_void);

impl Drop for Library {
    fn drop(&mut self) {
        // Safety: every successful dlopen supplies one reference.
        unsafe { dlclose(self.0); }
    }
}

struct Gbm {
    device: *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    // GBM borrows the fd until gbm_device_destroy returns.
    _node: std::fs::File,
    _library: Library,
}

impl Drop for Gbm {
    fn drop(&mut self) {
        // Safety: the display is already terminated. The fd and library are still live.
        unsafe { (self.destroy)(self.device); }
    }
}

/// Keeps the EGL display and its GBM device on the thread that opened them.
/// The raw handles also make this guard neither Send nor Sync.
#[must_use = "keep the guard until the last GL call on this thread"]
pub struct WorkerGuard {
    display: Display,
    context: *mut c_void,
    surface: *mut c_void,
    current: bool,
    make_current: MakeCurrent,
    destroy_surface: unsafe extern "C" fn(Display, *mut c_void) -> u32,
    destroy_context: unsafe extern "C" fn(Display, *mut c_void) -> u32,
    terminate: Option<unsafe extern "C" fn(Display) -> u32>,
    release_thread: unsafe extern "C" fn() -> u32,
    // Fields drop in declaration order, after the EGL teardown below.
    gbm: Option<Gbm>,
    _gles: Option<Library>,
    _egl: Library,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        // Safety: each handle is recorded only after its acquisition succeeds. All
        // function pointers refer to libraries that outlive this destructor.
        unsafe {
            if self.current {
                (self.make_current)(self.display, null_mut(), null_mut(), null_mut());
            }
            if !self.surface.is_null() {
                (self.destroy_surface)(self.display, self.surface);
            }
            if !self.context.is_null() {
                (self.destroy_context)(self.display, self.context);
            }
            if !self.display.is_null() && let Some(terminate) = self.terminate {
                terminate(self.display);
            }
            (self.release_thread)();
        }
    }
}

unsafe fn symbol(library: *mut c_void, name: &str) -> Result<*mut c_void, String> {
    let c_name = CString::new(name).unwrap();
    // Safety: the library is open and the name a C string.
    let found = unsafe { dlsym(library, c_name.as_ptr()) };
    if found.is_null() { Err(format!("no {name}")) } else { Ok(found) }
}

unsafe fn function<T: Copy>(library: *mut c_void, name: &str) -> Result<T, String> {
    // Safety: the caller names the signature of the function the symbol is.
    unsafe { Ok(std::mem::transmute_copy::<*mut c_void, T>(&symbol(library, name)?)) }
}

unsafe fn library(names: &[&str]) -> Result<Library, String> {
    for name in names {
        let c_name = CString::new(*name).unwrap();
        // Safety: a C string.
        let library = unsafe { dlopen(c_name.as_ptr(), RTLD_NOW) };
        if !library.is_null() {
            return Ok(Library(library));
        }
    }
    Err(format!("no {}", names[0]))
}

fn text(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // Safety: EGL returns a C string that lives as long as the display.
    unsafe { CStr::from_ptr(pointer) }.to_string_lossy().into_owned()
}

/// Opens a context of `kind` and makes it current on this thread.
///
/// # Safety
/// The context stays current on the calling thread: nothing else may use one there.
pub unsafe fn open(kind: Kind) -> Result<Context, String> {
    // Existing standalone tools own the thread and context for the process lifetime.
    let (context, guard) = unsafe { open_scoped(kind)? };
    std::mem::forget(guard);
    Ok(context)
}

/// Opens a private GBM display and a surfaceless ES context for a renderer thread.
///
/// # Safety
/// This thread must be dedicated to the context. Keep the guard on it until the GL
/// context and all GL resources are dropped. In a struct, declare the guard last.
pub unsafe fn open_worker() -> Result<(glow::Context, WorkerGuard), String> {
    let (context, guard) = unsafe { open_scoped(Kind::Gbm)? };
    Ok((context.gl, guard))
}

/// Make one EGL context current for the lifetime of the returned guard.
///
/// # Safety
/// Keep the guard on this thread until the context and its resources
/// have been dropped. Keep the display initialized for the guard's lifetime.
/// Surfaceless contexts may share a display with the offscreen frontend.
pub unsafe fn open_scoped(kind: Kind) -> Result<(Context, WorkerGuard), String> {
    unsafe {
        let egl_lib = library(&["libEGL.so.1", "libEGL.so"])?;
        let gles_lib = library(&["libGLESv2.so.2", "libGLESv2.so"]).ok();
        let egl = egl_lib.0;
        let gles = gles_lib.as_ref().map(|lib| lib.0);
        let get_proc: unsafe extern "C" fn(*const c_char) -> *const c_void = function(egl, "eglGetProcAddress")?;
        let initialize: unsafe extern "C" fn(Display, *mut i32, *mut i32) -> u32 = function(egl, "eglInitialize")?;
        let bind_api: unsafe extern "C" fn(u32) -> u32 = function(egl, "eglBindAPI")?;
        let choose_config: unsafe extern "C" fn(Display, *const i32, *mut *mut c_void, i32, *mut i32) -> u32 =
            function(egl, "eglChooseConfig")?;
        let create_context: unsafe extern "C" fn(Display, *mut c_void, *mut c_void, *const i32) -> *mut c_void =
            function(egl, "eglCreateContext")?;
        let create_window: unsafe extern "C" fn(Display, *mut c_void, *mut c_void, *const i32) -> *mut c_void =
            function(egl, "eglCreateWindowSurface")?;
        let make_current: MakeCurrent = function(egl, "eglMakeCurrent")?;
        let query_string: unsafe extern "C" fn(Display, i32) -> *const c_char = function(egl, "eglQueryString")?;
        let mut guard = WorkerGuard {
            display: null_mut(), context: null_mut(), surface: null_mut(), current: false,
            make_current,
            destroy_surface: function(egl, "eglDestroySurface")?,
            destroy_context: function(egl, "eglDestroyContext")?,
            // The offscreen frontend may still own another context on the
            // process-wide surfaceless display. Only terminate private displays.
            terminate: if kind == Kind::Surfaceless { None } else { Some(function(egl, "eglTerminate")?) },
            release_thread: function(egl, "eglReleaseThread")?,
            gbm: None,
            _gles: gles_lib,
            _egl: egl_lib,
        };

        let display: Display = match kind {
            Kind::Fbdev => {
                let get_display: unsafe extern "C" fn(*mut c_void) -> Display = function(egl, "eglGetDisplay")?;
                get_display(std::ptr::null_mut())
            }
            Kind::Surfaceless | Kind::Gbm => {
                let get_platform: unsafe extern "C" fn(u32, *mut c_void, *const isize) -> Display =
                    function(egl, "eglGetPlatformDisplay")
                        .or_else(|_| function(egl, "eglGetPlatformDisplayEXT"))
                        .map_err(|_: String| "no eglGetPlatformDisplay".to_string())?;
                if kind == Kind::Surfaceless {
                    get_platform(EGL_PLATFORM_SURFACELESS_MESA, std::ptr::null_mut(), std::ptr::null())
                } else {
                    let node = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open("/dev/dri/renderD128")
                        .map_err(|error| format!("renderD128: {error}"))?;
                    let gbm = library(&["libgbm.so.1", "libgbm.so"])?;
                    let create_device: unsafe extern "C" fn(c_int) -> *mut c_void = function(gbm.0, "gbm_create_device")?;
                    let destroy = function(gbm.0, "gbm_device_destroy")?;
                    let device = create_device(node.as_raw_fd());
                    if device.is_null() {
                        return Err("gbm_create_device".into());
                    }
                    guard.gbm = Some(Gbm { device, destroy, _node: node, _library: gbm });
                    get_platform(EGL_PLATFORM_GBM, device, std::ptr::null())
                }
            }
        };
        let (mut major, mut minor) = (0, 0);
        if display.is_null() || initialize(display, &mut major, &mut minor) == 0 {
            return Err("eglInitialize".into());
        }
        guard.display = display;
        if bind_api(EGL_OPENGL_ES_API) == 0 {
            return Err("eglBindAPI".into());
        }

        // A config that renders ES 3, else ES 2 (the context is then asked for 2).
        let mut chosen = None;
        for (bit, version) in [(EGL_OPENGL_ES3_BIT, 3), (EGL_OPENGL_ES2_BIT, 2)] {
            let surface_type = if kind == Kind::Fbdev { EGL_WINDOW_BIT } else { EGL_DONT_CARE };
            let attributes = [
                EGL_SURFACE_TYPE, surface_type, EGL_RENDERABLE_TYPE, bit,
                EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_NONE,
            ];
            let (mut config, mut count) = (std::ptr::null_mut(), 0);
            if choose_config(display, attributes.as_ptr(), &mut config, 1, &mut count) != 0 && count > 0 {
                chosen = Some((config, version));
                break;
            }
        }
        let Some((config, version)) = chosen else { return Err("eglChooseConfig".into()) };
        let attributes = [EGL_CONTEXT_MAJOR_VERSION, version, EGL_NONE];
        let context = create_context(display, config, std::ptr::null_mut(), attributes.as_ptr());
        if context.is_null() {
            return Err(format!("eglCreateContext (ES {version})"));
        }
        guard.context = context;
        let surface = if kind == Kind::Fbdev {
            let surface = create_window(display, config, std::ptr::null_mut(), std::ptr::null());
            if surface.is_null() {
                return Err("eglCreateWindowSurface".into());
            }
            surface
        } else {
            std::ptr::null_mut()
        };
        guard.surface = surface;
        if make_current(display, surface, surface, context) == 0 {
            return Err("eglMakeCurrent".into());
        }
        guard.current = true;
        let description = format!(
            "EGL {major}.{minor} {} / {}, context asked for ES {version}; EGL extensions: {}",
            text(query_string(display, EGL_VENDOR)),
            text(query_string(display, EGL_VERSION)),
            text(query_string(display, EGL_EXTENSIONS)),
        );
        let gl = glow::Context::from_loader_function(|name| {
            let c_name = CString::new(name).unwrap();
            let address = get_proc(c_name.as_ptr());
            // The TrimUI's PowerVR EGL (1.4) answers a core function's name with no address but not with
            // null either (glow takes a value below 8 or all ones as none): ask the GLES library itself.
            if (address as usize) < 8 || address as usize == usize::MAX {
                match gles {
                    Some(gles) => dlsym(gles, c_name.as_ptr()) as *const c_void,
                    None => std::ptr::null(),
                }
            } else {
                address
            }
        });
        Ok((Context { gl, description }, guard))
    }
}

#[test]
fn renderer_thread_can_release_and_reopen_its_context() {
    // Safety: this test owns its thread. Hold an extra EGL reference while querying
    // thread state after the renderer has released its own libraries.
    unsafe {
        let Ok(egl) = library(&["libEGL.so.1", "libEGL.so"]) else { return };
        let current: unsafe extern "C" fn() -> *mut c_void = function(egl.0, "eglGetCurrentContext").unwrap();
        for kind in [Kind::Gbm, Kind::Surfaceless] {
            let Ok((context, guard)) = open_scoped(kind) else { continue };
            assert_eq!(current(), guard.context);
            drop(context);
            drop(guard);
            assert!(current().is_null());
            let (context, guard) = open_scoped(kind).unwrap();
            assert_eq!(current(), guard.context);
            drop(context);
            drop(guard);
            assert!(current().is_null());
        }
    }
}

#[test]
fn closing_a_worker_preserves_the_frontends_surfaceless_display() {
    // Safety: the test and the worker each own their thread and GL resources.
    // Mesa returns the same process-wide EGLDisplay to both.
    unsafe {
        let Ok((frontend, guard)) = open_scoped(Kind::Surfaceless) else { return };
        let query: unsafe extern "C" fn(Display, i32) -> *const c_char =
            function(guard._egl.0, "eglQueryString").unwrap();
        assert!(!query(guard.display, EGL_VERSION).is_null());
        std::thread::spawn(|| {
            let (worker, worker_guard) = open_scoped(Kind::Surfaceless).unwrap();
            drop(worker);
            drop(worker_guard);
        }).join().unwrap();
        assert!(!query(guard.display, EGL_VERSION).is_null());
        drop(frontend);
    }
}
