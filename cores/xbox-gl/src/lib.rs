//! Synchronous NV2A surface draws on GLES 3.1. A private thread owns its EGL
//! context and two reusable shader storage buffers. Only a completed readback
//! reaches the guest, so saves and subsequent software draws always see RAM.

use glow::{HasContext, SHADER_STORAGE_BUFFER as SSBO};
use sol_egl as context;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use xbox::pgraph::Blit;

pub struct Renderer {
    name: String,
    jobs: Option<Sender<Blit>>,
    results: Receiver<Result<Blit, String>>,
    worker: Option<JoinHandle<()>>,
}

impl Renderer {
    /// Require compute shaders. A caller can keep PGRAPH's software path if
    /// the device, the required ES version or shader compilation is unavailable.
    pub fn new() -> Result<Self, String> {
        if cfg!(target_endian = "big") {
            return Err("NV2A SSBO uploads require a little-endian host".into());
        }
        let (jobs, requests) = mpsc::channel();
        let (replies, results) = mpsc::channel();
        let (ready, init) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("nv2a-gles".into())
            .spawn(move || {
                let mut device = match Device::open() {
                    Ok(device) => device,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                // Safety: the worker's context is current until Device drops.
                let name = unsafe { device.gl.get_parameter_string(glow::RENDERER) };
                if ready.send(Ok(name)).is_err() {
                    return;
                }
                for mut job in requests {
                    let result = device.run(&mut job).map(|()| job);
                    let failed = result.is_err();
                    if replies.send(result).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let name = match init.recv().unwrap_or_else(|e| Err(e.to_string())) {
            Ok(name) => name,
            Err(error) => {
                let _ = worker.join();
                return Err(error);
            }
        };
        Ok(Self { name, jobs: Some(jobs), results, worker: Some(worker) })
    }

    /// The driver-reported GL_RENDERER, for benchmark diagnostics.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl xbox::pgraph::Renderer for Renderer {
    fn blit(&mut self, job: Blit) -> Result<Blit, String> {
        self.jobs.as_ref().unwrap().send(job).map_err(|e| e.to_string())?;
        self.results.recv().map_err(|e| e.to_string())?
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Device {
    gl: glow::Context,
    input: glow::Buffer,
    output: glow::Buffer,
    input_size: usize,
    output_size: usize,
    pitch: glow::UniformLocation,
    origin: glow::UniformLocation,
    stride: glow::UniformLocation,
    // Last field. The EGL context owns and releases all GL objects together.
    _guard: context::WorkerGuard,
}

impl Device {
    fn open() -> Result<Self, String> {
        let kind = if cfg!(target_arch = "aarch64") {
            context::Kind::Gbm
        } else {
            context::Kind::Surfaceless
        };
        // Safety: the worker exclusively owns the context and guard and
        // never makes another context current on this thread.
        unsafe {
            let (context, guard) = context::open_scoped(kind)?;
            let gl = context.gl;
            let v = gl.version();
            if !v.is_embedded || (v.major, v.minor) < (3, 1) {
                return Err(format!("NV2A requires OpenGL ES 3.1, got {v:?}"));
            }
            let shader = gl.create_shader(glow::COMPUTE_SHADER)?;
            gl.shader_source(shader, include_str!("blit.comp"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            let program = gl.create_program()?;
            gl.attach_shader(program, shader);
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            gl.use_program(Some(program));
            let uniform = |name| gl.get_uniform_location(program, name)
                .ok_or_else(|| format!("missing NV2A shader uniform {name}"));
            let input = gl.create_buffer()?;
            let output = gl.create_buffer()?;
            check(&gl)?;
            Ok(Self {
                pitch: uniform("pitch")?,
                origin: uniform("origin")?,
                stride: uniform("stride")?,
                gl, input, output, input_size: 0, output_size: 0, _guard: guard,
            })
        }
    }

    fn run(&mut self, job: &mut Blit) -> Result<(), String> {
        let gl = &self.gl;
        let side = job.side();
        let pixels = job.output().len();
        let size = pixels + job.retry_mask().len();
        // Safety: the current context and all buffers belong to this worker.
        // PGRAPH bounds each job to 8 MiB of source and 512^2 output pixels.
        unsafe {
            gl.bind_buffer(SSBO, Some(self.input));
            if self.input_size != job.source().len() {
                self.input_size = job.source().len();
                gl.buffer_data_size(SSBO, self.input_size as i32, glow::STREAM_DRAW);
                gl.bind_buffer_base(SSBO, 0, Some(self.input));
            }
            gl.buffer_sub_data_u8_slice(SSBO, 0, job.source());
            gl.bind_buffer(SSBO, Some(self.output));
            if self.output_size != size {
                self.output_size = size;
                gl.buffer_data_size(SSBO, size as i32, glow::STREAM_READ);
                gl.bind_buffer_base(SSBO, 1, Some(self.output));
            }
            gl.buffer_sub_data_u8_slice(SSBO, pixels as i32, job.retry_mask());
            let [x, y] = job.origin();
            gl.uniform_2_u32(Some(&self.origin), x, y);
            let [dx, dy] = job.step();
            gl.uniform_2_u32(Some(&self.stride), dx, dy);
            gl.uniform_1_u32(Some(&self.pitch), job.pitch_words());
            check(gl)?;
            gl.dispatch_compute(side / 8, side / 8, 1);
            gl.memory_barrier(glow::BUFFER_UPDATE_BARRIER_BIT);
            check(gl)?;
            let data = gl.map_buffer_range(SSBO, 0, size as i32, glow::MAP_READ_BIT);
            if data.is_null() {
                return Err("NV2A readback mapping failed".into());
            }
            // The mapping spans the requested output and correction mask.
            // Copy both before unmapping and publishing the finished job.
            let (image, retry) = std::slice::from_raw_parts(data, size).split_at(pixels);
            job.output().copy_from_slice(image);
            job.retry_mask().copy_from_slice(retry);
            gl.unmap_buffer(SSBO);
            check(gl)
        }
    }
}

fn check(gl: &glow::Context) -> Result<(), String> {
    // Safety: all calls originate on the worker with its own context.
    let error = unsafe { gl.get_error() };
    if error == glow::NO_ERROR {
        Ok(())
    } else {
        Err(format!("NV2A GLES error {error:#x}"))
    }
}
