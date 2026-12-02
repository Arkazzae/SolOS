//! gpu-probe: asks a board's graphics drivers what they really expose.
//!
//! Prints plain `key: value` lines under `== section ==` headings, to be read over SSH. Every section
//! is independent: a missing library or a failing call says so and the program goes on. It exits 0
//! whatever a driver does. The vendor's libraries are loaded at run time (`--egl-lib`, `--gles-lib`,
//! `--vulkan-lib`), so one binary asks whatever the board has.
//!
//! The EGL part draws nowhere: its context is current on a 64x64 pbuffer. `--window` makes it use a
//! window surface instead, which on a framebuffer driver draws to the screen, so it is opt-in.

use std::ffi::{CStr, c_char, c_void};
use std::{env, fs, ptr};

use ash::{Entry, khr, vk};
use libloading::Library;

type Handle = *mut c_void;

struct Args {
    window: bool,
    vulkan_lib: String,
    egl_lib: String,
    gles_lib: String,
}

fn parse_args() -> Args {
    let mut args = Args {
        window: false,
        vulkan_lib: "libvulkan.so.1".into(),
        egl_lib: "libEGL.so.1".into(),
        gles_lib: "libGLESv2.so.2".into(),
    };
    let mut rest = env::args().skip(1);
    while let Some(arg) = rest.next() {
        let value = |rest: &mut std::iter::Skip<env::Args>| rest.next();
        match arg.as_str() {
            "--window" => args.window = true,
            "--vulkan-lib" => args.vulkan_lib = value(&mut rest).unwrap_or(args.vulkan_lib),
            "--egl-lib" => args.egl_lib = value(&mut rest).unwrap_or(args.egl_lib),
            "--gles-lib" => args.gles_lib = value(&mut rest).unwrap_or(args.gles_lib),
            "-h" | "--help" => {
                println!("usage: gpu-probe [--window] [--vulkan-lib P] [--egl-lib P] [--gles-lib P]");
                std::process::exit(0);
            }
            other => println!("ignoring the argument {other}"),
        }
    }
    args
}

fn main() {
    let args = parse_args();
    system();
    println!("== egl ==");
    report("egl", egl_gles(&args));
    println!("== vulkan ==");
    report("vulkan", vulkan(&args));
}

fn report(section: &str, result: Result<(), String>) {
    if let Err(reason) = result {
        println!("{section}: unavailable ({reason})");
    }
}

/// A C string a driver returned, or "(null)".
fn c_text(text: *const c_char) -> String {
    if text.is_null() {
        return "(null)".into();
    }
    // SAFETY: a non-null string a driver returned is NUL-terminated and stays valid for this call.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

/// A fixed-size name array of a Vulkan struct (NUL-terminated by the specification).
fn fixed_name(name: &[c_char]) -> String {
    c_text(name.as_ptr())
}

// ---------------------------------------------------------------------------------------------
// system

fn system() {
    println!("== system ==");
    if let Ok(version) = fs::read_to_string("/proc/version") {
        println!("kernel: {}", version.lines().next().unwrap_or(""));
    }
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let wanted = ["MemTotal", "MemFree", "MemAvailable", "Cached", "CmaTotal", "CmaFree"];
        for line in meminfo.lines() {
            let key = line.split(':').next().unwrap_or("");
            if wanted.contains(&key) {
                println!("{}", line.split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
    }
    for file in ["virtual_size", "bits_per_pixel"] {
        if let Ok(value) = fs::read_to_string(format!("/sys/class/graphics/fb0/{file}")) {
            println!("fb0 {file}: {}", value.trim());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// EGL

/// The EGL functions the probe calls, with the library that holds them. The handles passed around
/// are the driver's own opaque pointers; the probe uses each only between its creation and its
/// destruction, and only with the driver that made it.
struct Egl {
    _lib: Library,
    get_display: unsafe extern "C" fn(Handle) -> Handle,
    initialize: unsafe extern "C" fn(Handle, *mut i32, *mut i32) -> u32,
    query_string: unsafe extern "C" fn(Handle, i32) -> *const c_char,
    bind_api: unsafe extern "C" fn(u32) -> u32,
    choose_config: unsafe extern "C" fn(Handle, *const i32, *mut Handle, i32, *mut i32) -> u32,
    get_config_attrib: unsafe extern "C" fn(Handle, Handle, i32, *mut i32) -> u32,
    create_context: unsafe extern "C" fn(Handle, Handle, Handle, *const i32) -> Handle,
    create_pbuffer: unsafe extern "C" fn(Handle, Handle, *const i32) -> Handle,
    create_window: unsafe extern "C" fn(Handle, Handle, Handle, *const i32) -> Handle,
    make_current: unsafe extern "C" fn(Handle, Handle, Handle, Handle) -> u32,
    destroy_context: unsafe extern "C" fn(Handle, Handle) -> u32,
    destroy_surface: unsafe extern "C" fn(Handle, Handle) -> u32,
    terminate: unsafe extern "C" fn(Handle) -> u32,
    get_error: unsafe extern "C" fn() -> i32,
}

/// Looks `$name` up in `$lib` as a function of type `$ty` and copies the pointer out.
macro_rules! symbol {
    ($lib:expr, $name:literal, $ty:ty) => {{
        // SAFETY: `$ty` is the C prototype of the function of that name.
        let found: libloading::Symbol<$ty> =
            unsafe { $lib.get(concat!($name, "\0").as_bytes()) }.map_err(|e| format!("{}: {e}", $name))?;
        *found
    }};
}

const EGL_OPENGL_ES_API: u32 = 0x30A0;
const EGL_NONE: i32 = 0x3038;

impl Egl {
    fn load(path: &str) -> Result<Egl, String> {
        // SAFETY: loading a driver library runs its initialisers, as any EGL program does.
        let lib = unsafe { Library::new(path) }.map_err(|e| format!("{path}: {e}"))?;
        Ok(Egl {
            get_display: symbol!(lib, "eglGetDisplay", unsafe extern "C" fn(Handle) -> Handle),
            initialize: symbol!(
                lib,
                "eglInitialize",
                unsafe extern "C" fn(Handle, *mut i32, *mut i32) -> u32
            ),
            query_string: symbol!(
                lib,
                "eglQueryString",
                unsafe extern "C" fn(Handle, i32) -> *const c_char
            ),
            bind_api: symbol!(lib, "eglBindAPI", unsafe extern "C" fn(u32) -> u32),
            choose_config: symbol!(
                lib,
                "eglChooseConfig",
                unsafe extern "C" fn(Handle, *const i32, *mut Handle, i32, *mut i32) -> u32
            ),
            get_config_attrib: symbol!(
                lib,
                "eglGetConfigAttrib",
                unsafe extern "C" fn(Handle, Handle, i32, *mut i32) -> u32
            ),
            create_context: symbol!(
                lib,
                "eglCreateContext",
                unsafe extern "C" fn(Handle, Handle, Handle, *const i32) -> Handle
            ),
            create_pbuffer: symbol!(
                lib,
                "eglCreatePbufferSurface",
                unsafe extern "C" fn(Handle, Handle, *const i32) -> Handle
            ),
            create_window: symbol!(
                lib,
                "eglCreateWindowSurface",
                unsafe extern "C" fn(Handle, Handle, Handle, *const i32) -> Handle
            ),
            make_current: symbol!(
                lib,
                "eglMakeCurrent",
                unsafe extern "C" fn(Handle, Handle, Handle, Handle) -> u32
            ),
            destroy_context: symbol!(lib, "eglDestroyContext", unsafe extern "C" fn(Handle, Handle) -> u32),
            destroy_surface: symbol!(lib, "eglDestroySurface", unsafe extern "C" fn(Handle, Handle) -> u32),
            terminate: symbol!(lib, "eglTerminate", unsafe extern "C" fn(Handle) -> u32),
            get_error: symbol!(lib, "eglGetError", unsafe extern "C" fn() -> i32),
            _lib: lib,
        })
    }

    fn error(&self) -> String {
        // SAFETY: takes no arguments and reads the thread's last error.
        format!("EGL error 0x{:x}", unsafe { (self.get_error)() })
    }

    fn default_display(&self) -> Option<Handle> {
        // SAFETY: a null native display is EGL_DEFAULT_DISPLAY.
        let display = unsafe { (self.get_display)(ptr::null_mut()) };
        (!display.is_null()).then_some(display)
    }

    fn initialize(&self, display: Handle) -> Option<(i32, i32)> {
        let (mut major, mut minor) = (0, 0);
        // SAFETY: the two pointers are to live integers.
        let ok = unsafe { (self.initialize)(display, &mut major, &mut minor) };
        (ok != 0).then_some((major, minor))
    }

    fn query(&self, display: Handle, name: i32) -> String {
        // SAFETY: a name EGL defines; the result is a string the driver owns.
        c_text(unsafe { (self.query_string)(display, name) })
    }

    /// The first config with `renderable` bits and `surface` type bits and 8 bits a colour.
    fn choose(&self, display: Handle, renderable: i32, surface: i32) -> Option<Handle> {
        let attribs = [
            0x3040, renderable, 0x3033, surface, 0x3024, 8, 0x3023, 8, 0x3022, 8, EGL_NONE,
        ];
        let mut config: Handle = ptr::null_mut();
        let mut count = 0;
        // SAFETY: the attribute list ends with EGL_NONE; room for one config.
        let ok = unsafe { (self.choose_config)(display, attribs.as_ptr(), &mut config, 1, &mut count) };
        (ok != 0 && count > 0).then_some(config)
    }

    fn attrib(&self, display: Handle, config: Handle, attribute: i32) -> i32 {
        let mut value = -1;
        // SAFETY: a config this display gave; the pointer is to a live integer.
        unsafe { (self.get_config_attrib)(display, config, attribute, &mut value) };
        value
    }

    fn context(&self, display: Handle, config: Handle, version: i32) -> Option<Handle> {
        let attribs = [0x3098, version, EGL_NONE];
        // SAFETY: a config this display gave; the attribute list ends with EGL_NONE.
        let context = unsafe { (self.create_context)(display, config, ptr::null_mut(), attribs.as_ptr()) };
        (!context.is_null()).then_some(context)
    }

    fn pbuffer(&self, display: Handle, config: Handle) -> Option<Handle> {
        let attribs = [0x3057, 64, 0x3056, 64, EGL_NONE];
        // SAFETY: a config this display gave; the attribute list ends with EGL_NONE.
        let surface = unsafe { (self.create_pbuffer)(display, config, attribs.as_ptr()) };
        (!surface.is_null()).then_some(surface)
    }

    fn window(&self, display: Handle, config: Handle) -> Option<Handle> {
        let attribs = [EGL_NONE];
        // SAFETY: a null native window is what a framebuffer driver's null window system takes.
        let surface = unsafe { (self.create_window)(display, config, ptr::null_mut(), attribs.as_ptr()) };
        (!surface.is_null()).then_some(surface)
    }

    fn make_current(&self, display: Handle, surface: Handle, context: Handle) -> bool {
        // SAFETY: handles this display made, or null to release.
        unsafe { (self.make_current)(display, surface, surface, context) != 0 }
    }

    fn destroy(&self, display: Handle, surface: Handle, context: Handle) {
        // SAFETY: handles this display made, released from the thread before.
        unsafe {
            (self.destroy_context)(display, context);
            (self.destroy_surface)(display, surface);
        }
    }

    fn terminate(&self, display: Handle) {
        // SAFETY: the display is not used again.
        unsafe { (self.terminate)(display) };
    }
}

fn egl_gles(args: &Args) -> Result<(), String> {
    let egl = Egl::load(&args.egl_lib)?;
    let display = egl.default_display().ok_or("eglGetDisplay gave no display")?;
    let (major, minor) = egl
        .initialize(display)
        .ok_or_else(|| format!("eglInitialize failed ({})", egl.error()))?;
    println!("version: {major}.{minor}");
    for (name, key) in [("vendor", 0x3053), ("version", 0x3054), ("client apis", 0x308D)] {
        println!("{name}: {}", egl.query(display, key));
    }
    println!("extensions: {}", egl.query(display, 0x3055));
    let result = egl_context(&egl, display, args);
    egl.terminate(display);
    result
}

/// A context current on a surface, and what GLES says through it.
fn egl_context(egl: &Egl, display: Handle, args: &Args) -> Result<(), String> {
    // SAFETY: EGL_OPENGL_ES_API is a value EGL defines.
    unsafe { (egl.bind_api)(EGL_OPENGL_ES_API) };
    let surface_bit = if args.window { 0x4 } else { 0x1 };
    let mut chosen = None;
    for (label, renderable, version) in [("gles3", 0x40, 3), ("gles2", 0x04, 2)] {
        match egl.choose(display, renderable, surface_bit) {
            Some(config) => {
                chosen = Some((label, version, config));
                break;
            }
            None => println!("config {label}: none ({})", egl.error()),
        }
    }
    let (label, version, config) = chosen.ok_or("no EGL config for GLES 3 or 2")?;
    println!(
        "config: {label}, {} bits, depth {}, stencil {}, samples {}",
        egl.attrib(display, config, 0x3020),
        egl.attrib(display, config, 0x3025),
        egl.attrib(display, config, 0x3026),
        egl.attrib(display, config, 0x3031),
    );
    let context = egl
        .context(display, config, version)
        .ok_or_else(|| format!("eglCreateContext failed ({})", egl.error()))?;
    let (kind, surface) = if args.window {
        ("window", egl.window(display, config))
    } else {
        ("pbuffer", egl.pbuffer(display, config))
    };
    let Some(surface) = surface else {
        let reason = format!("{kind} surface failed ({})", egl.error());
        egl.destroy(display, ptr::null_mut(), context);
        return Err(reason);
    };
    println!("surface: {kind}");
    let result = if egl.make_current(display, surface, context) {
        println!("== gles ==");
        report("gles", gles(args));
        egl.make_current(display, ptr::null_mut(), ptr::null_mut());
        Ok(())
    } else {
        Err(format!("eglMakeCurrent failed ({})", egl.error()))
    };
    egl.destroy(display, surface, context);
    result
}

// ---------------------------------------------------------------------------------------------
// GLES

struct Gles {
    _lib: Library,
    get_string: unsafe extern "C" fn(u32) -> *const u8,
    get_integerv: unsafe extern "C" fn(u32, *mut i32),
}

const UNSET: i32 = i32::MIN;

impl Gles {
    fn load(path: &str) -> Result<Gles, String> {
        // SAFETY: loading a driver library runs its initialisers, as any GLES program does.
        let lib = unsafe { Library::new(path) }.map_err(|e| format!("{path}: {e}"))?;
        Ok(Gles {
            get_string: symbol!(lib, "glGetString", unsafe extern "C" fn(u32) -> *const u8),
            get_integerv: symbol!(lib, "glGetIntegerv", unsafe extern "C" fn(u32, *mut i32)),
            _lib: lib,
        })
    }

    fn string(&self, name: u32) -> String {
        // SAFETY: a context is current; the result is a string the driver owns.
        c_text(unsafe { (self.get_string)(name) }.cast())
    }

    /// The value of a limit, or None where the driver left it alone (it does not know it).
    fn integer(&self, name: u32) -> Option<i32> {
        let mut value = UNSET;
        // SAFETY: a context is current; the pointer is to a live integer.
        unsafe { (self.get_integerv)(name, &mut value) };
        (value != UNSET).then_some(value)
    }
}

fn gles(args: &Args) -> Result<(), String> {
    let gl = Gles::load(&args.gles_lib)?;
    let version = gl.string(0x1F02);
    for (name, key) in [("vendor", 0x1F00), ("renderer", 0x1F01), ("glsl", 0x8B8C)] {
        println!("{name}: {}", gl.string(key));
    }
    println!("version: {version}");
    let mut limits = vec![
        ("GL_MAX_TEXTURE_SIZE", 0x0D33),
        ("GL_MAX_ARRAY_TEXTURE_LAYERS", 0x88FF),
        ("GL_MAX_3D_TEXTURE_SIZE", 0x8073),
        ("GL_MAX_VERTEX_ATTRIBS", 0x8869),
        ("GL_MAX_TEXTURE_IMAGE_UNITS", 0x8872),
        ("GL_MAX_COLOR_ATTACHMENTS", 0x8CDF),
        ("GL_MAX_VERTEX_UNIFORM_VECTORS", 0x8DFB),
        ("GL_MAX_FRAGMENT_UNIFORM_VECTORS", 0x8DFD),
        ("GL_MAX_VARYING_VECTORS", 0x8DFC),
    ];
    if es_version_at_least(&version, (3, 1)) {
        limits.push(("GL_MAX_COMPUTE_WORK_GROUP_INVOCATIONS", 0x90EB));
    }
    for (name, key) in limits {
        match gl.integer(key) {
            Some(value) => println!("{name}: {value}"),
            None => println!("{name}: not reported"),
        }
    }
    println!("extensions: {}", gl.string(0x1F03));
    Ok(())
}

/// Whether "OpenGL ES 3.2 build ..." names a version of at least `wanted`.
fn es_version_at_least(text: &str, wanted: (u32, u32)) -> bool {
    let Some(rest) = text.split("OpenGL ES ").nth(1) else {
        return false;
    };
    let mut numbers = rest
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let major = numbers.next().unwrap_or(0);
    let minor = numbers.next().unwrap_or(0);
    (major, minor) >= wanted
}

// ---------------------------------------------------------------------------------------------
// Vulkan

fn version_text(version: u32) -> String {
    format!(
        "{}.{}.{}",
        vk::api_version_major(version),
        vk::api_version_minor(version),
        vk::api_version_patch(version)
    )
}

fn vulkan(args: &Args) -> Result<(), String> {
    // SAFETY: loading the vendor's Vulkan library runs its initialisers, as any Vulkan program does.
    let entry = unsafe { Entry::load_from(&args.vulkan_lib) }.map_err(|e| format!("{}: {e}", args.vulkan_lib))?;
    // SAFETY: plain queries of the loader, which has no instance yet.
    let version =
        unsafe { entry.try_enumerate_instance_version() }.map_err(|e| format!("vkEnumerateInstanceVersion: {e}"))?;
    match version {
        Some(version) => println!("instance version: {}", version_text(version)),
        None => println!("instance version: 1.0 (no vkEnumerateInstanceVersion)"),
    }
    // SAFETY: as above.
    let layers = unsafe { entry.enumerate_instance_layer_properties() }.map(|l| l.len());
    println!(
        "layers: {}",
        layers.map_or_else(|e| format!("({e})"), |n| n.to_string())
    );
    // SAFETY: as above.
    let extensions = unsafe { entry.enumerate_instance_extension_properties(None) }
        .map_err(|e| format!("vkEnumerateInstanceExtensionProperties: {e}"))?;
    let names: Vec<String> = extensions.iter().map(|e| fixed_name(&e.extension_name)).collect();
    println!("instance extensions: {}", names.join(" "));

    let wanted = [vk::KHR_SURFACE_NAME, vk::KHR_DISPLAY_NAME];
    let enabled: Vec<*const c_char> = wanted
        .iter()
        .filter(|want| names.iter().any(|n| n.as_bytes() == want.to_bytes()))
        .map(|want| want.as_ptr())
        .collect();
    let display = enabled.len() == wanted.len();
    if !display {
        println!("VK_KHR_display: not offered by the instance, display queries skipped");
    }
    let api = match version {
        Some(_) => vk::make_api_version(0, 1, 1, 0),
        None => vk::make_api_version(0, 1, 0, 0),
    };
    let app = vk::ApplicationInfo::default()
        .application_name(c"gpu-probe")
        .api_version(api);
    let info = vk::InstanceCreateInfo::default()
        .application_info(&app)
        .enabled_extension_names(if display { &enabled } else { &[] });
    // SAFETY: the create info and what it points to live through the call.
    let instance = unsafe { entry.create_instance(&info, None) }.map_err(|e| format!("vkCreateInstance: {e}"))?;
    let result = devices(&entry, &instance, display);
    // SAFETY: nothing made from the instance is used after this.
    unsafe { instance.destroy_instance(None) };
    result
}

fn devices(entry: &Entry, instance: &ash::Instance, display: bool) -> Result<(), String> {
    // SAFETY: plain queries of a live instance.
    let devices =
        unsafe { instance.enumerate_physical_devices() }.map_err(|e| format!("vkEnumeratePhysicalDevices: {e}"))?;
    println!("devices: {}", devices.len());
    for (index, &device) in devices.iter().enumerate() {
        println!("-- device {index}");
        device_info(instance, device);
        if display {
            report(
                "display",
                display_info(&khr::display::Instance::new(entry, instance), device),
            );
        }
    }
    Ok(())
}

fn device_info(instance: &ash::Instance, device: vk::PhysicalDevice) {
    // SAFETY: plain queries of a physical device of this live instance.
    let (props, memory, queues, features, extensions) = unsafe {
        (
            instance.get_physical_device_properties(device),
            instance.get_physical_device_memory_properties(device),
            instance.get_physical_device_queue_family_properties(device),
            instance.get_physical_device_features(device),
            instance.enumerate_device_extension_properties(device),
        )
    };
    println!("name: {}", fixed_name(&props.device_name));
    println!("type: {:?}", props.device_type);
    println!(
        "vendor id: 0x{:04x}, device id: 0x{:04x}",
        props.vendor_id, props.device_id
    );
    println!("api version: {}", version_text(props.api_version));
    println!("driver version: 0x{:08x}", props.driver_version);
    let l = &props.limits;
    println!(
        "limits: maxImageDimension2D {}, maxImageArrayLayers {}, maxPerStageDescriptorSamplers {}, \
         maxStorageBufferRange {}, maxUniformBufferRange {}, maxBoundDescriptorSets {}, \
         maxComputeSharedMemorySize {}",
        l.max_image_dimension2_d,
        l.max_image_array_layers,
        l.max_per_stage_descriptor_samplers,
        l.max_storage_buffer_range,
        l.max_uniform_buffer_range,
        l.max_bound_descriptor_sets,
        l.max_compute_shared_memory_size,
    );
    for heap in &memory.memory_heaps[..memory.memory_heap_count as usize] {
        let local = heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL);
        println!(
            "heap: {} MiB{}",
            heap.size >> 20,
            if local { ", device local" } else { "" }
        );
    }
    for kind in &memory.memory_types[..memory.memory_type_count as usize] {
        println!("memory type: heap {}, {:?}", kind.heap_index, kind.property_flags);
    }
    for (index, family) in queues.iter().enumerate() {
        println!("queue family {index}: {:?} x{}", family.queue_flags, family.queue_count);
    }
    let on = |flag: vk::Bool32| flag != 0;
    println!(
        "features: fullDrawIndexUint32 {}, multiDrawIndirect {}, drawIndirectFirstInstance {}, \
         samplerAnisotropy {}, textureCompressionBC {}, textureCompressionETC2 {}, \
         textureCompressionASTC_LDR {}, independentBlend {}, shaderFloat64 {}",
        on(features.full_draw_index_uint32),
        on(features.multi_draw_indirect),
        on(features.draw_indirect_first_instance),
        on(features.sampler_anisotropy),
        on(features.texture_compression_bc),
        on(features.texture_compression_etc2),
        on(features.texture_compression_astc_ldr),
        on(features.independent_blend),
        on(features.shader_float64),
    );
    match extensions {
        Ok(list) => {
            let names: Vec<String> = list.iter().map(|e| fixed_name(&e.extension_name)).collect();
            println!("device extensions: {}", names.join(" "));
        }
        Err(e) => println!("device extensions: unavailable ({e})"),
    }
}

fn display_info(display: &khr::display::Instance, device: vk::PhysicalDevice) -> Result<(), String> {
    // SAFETY: plain queries of a physical device of the live instance the loader was made from.
    let displays = unsafe { display.get_physical_device_display_properties(device) }
        .map_err(|e| format!("vkGetPhysicalDeviceDisplayPropertiesKHR: {e}"))?;
    println!("displays: {}", displays.len());
    for shown in &displays {
        println!(
            "display: {}, physical resolution {}x{}",
            c_text(shown.display_name),
            shown.physical_resolution.width,
            shown.physical_resolution.height
        );
    }
    // SAFETY: as above.
    let planes = unsafe { display.get_physical_device_display_plane_properties(device) }
        .map_err(|e| format!("vkGetPhysicalDeviceDisplayPlanePropertiesKHR: {e}"))?;
    println!("display planes: {}", planes.len());
    if let Some(first) = displays.first() {
        // SAFETY: a display the query above returned.
        let modes = unsafe { display.get_display_mode_properties(device, first.display) }
            .map_err(|e| format!("vkGetDisplayModePropertiesKHR: {e}"))?;
        println!("display modes: {}", modes.len());
        if let Some(mode) = modes.first() {
            let region = mode.parameters.visible_region;
            println!(
                "first mode: {}x{} at {:.2} Hz",
                region.width,
                region.height,
                f64::from(mode.parameters.refresh_rate) / 1000.0
            );
        }
    }
    Ok(())
}
