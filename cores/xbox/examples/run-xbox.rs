//! Read-only image inspection, entry probes and partial kernel-HLE startup.

use std::path::{Path, PathBuf};
use xbox::cpu::{Cpu, StepOutcome};
use xbox::machine::{Machine, StopReason, load_image};
use xbox::memory::Memory;
use xbox::ohci::Pad;
use xbox::xbe::{self, Executable};

const MAX_BUDGET: u64 = 1_000_000;
const MAX_RUNTIME_BUDGET: u64 = 20_000_000_000;
/// Methods a GPU capture keeps (40 bytes each in its file).
const CAPTURE_METHODS: usize = 8_000_000;

#[path = "support/image.rs"]
mod image;

#[path = "support/sampler.rs"]
mod sampler;

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn number(text: &str) -> Result<u64, String> {
    if let Some(hex) = text.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).map_err(|e| e.to_string())
    } else {
        text.parse::<u64>().map_err(|e| e.to_string())
    }
}

const USAGE: &str =
    "usage: run-xbox IMAGE.iso|PROGRAM.xbe [--inspect] [--probe STEPS | --run STEPS]
    [--trace N] [--frame OUT.ppm] [--dsp-dump PREFIX] [--survey-draws | --render]
    [--frames-every STEPS PREFIX] [--hot-spots] [--pad STATE] [--pad-at REFRESH STATE]...
    [--gpu-capture PREFIX] [--file PATH] [--partition-offset BYTES]

With --run, either pad option connects port 1 at boot. --pad sets the initial state.
Each --pad-at replaces the entire state at that refresh. Use 0 to release everything.
STATE accepts a digital mask (0..255 or hex) or controls joined by +, ignoring case.
    Digital bits 0..7   up down left right start back l3 r3
    Pressure buttons    a b x y black white lt rt (optional =0..255, default 255)
    Stick axes          lx ly rx ry (required =-32768..32767, positive right and up)

Example: --pad 0 --pad-at 360 a+right --pad-at 390 lx=27000+ly=-20000+rt=128 --pad-at 450 0";

fn pad_state(text: &str) -> Result<Pad, String> {
    const DIGITAL: [&str; 8] = ["up", "down", "left", "right", "start", "back", "l3", "r3"];
    const PRESSURE: [&str; 8] = ["a", "b", "x", "y", "black", "white", "lt", "rt"];
    let mut pad = Pad::default();
    let text = text.to_ascii_lowercase();
    if let Ok(mask) = number(&text) {
        pad.buttons = u8::try_from(mask)
            .map_err(|_| "pad buttons must be 0..=255")?
            .into();
        return Ok(pad);
    }
    for token in text.split('+') {
        let (name, value) = match token.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (token, None),
        };
        if let Some(bit) = DIGITAL.iter().position(|&key| key == name) {
            if value.is_some() {
                return Err(format!("digital button {name} does not take a value"));
            }
            pad.buttons |= 1 << bit;
        } else if let Some(index) = PRESSURE.iter().position(|&key| key == name) {
            pad.analog[index] = value
                .unwrap_or("255")
                .parse()
                .map_err(|_| format!("pressure for {name} must be 0..=255"))?;
        } else {
            let axis = match name {
                "lx" => &mut pad.left[0],
                "ly" => &mut pad.left[1],
                "rx" => &mut pad.right[0],
                "ry" => &mut pad.right[1],
                _ => return Err(format!("unknown pad control '{name}' (see --help)")),
            };
            *axis = value
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| format!("{name} requires a value in -32768..=32767"))?;
        }
    }
    Ok(pad)
}

struct Options {
    path: PathBuf,
    file: String,
    partition: Option<u64>,
    probe: Option<u64>,
    runtime: Option<u64>,
    trace: usize,
    /// Where to write the scanned-out picture at the end of a run (PPM).
    frame: Option<PathBuf>,
    /// Where to write the APU DSPs' memories at the end of a run (`PREFIX-gp.p` and so on).
    dsp_dump: Option<PathBuf>,
    /// Count begin/end draws instead of stopping at the first (nothing is drawn).
    survey_draws: bool,
    /// Carry the draws out (implies the survey).
    render: bool,
    /// Where to write the GPU capture (`PREFIX.methods`, `.ram`, `.pramin`) at the end of a run.
    gpu_capture: Option<PathBuf>,
    /// Write the scanned-out picture every N steps as PREFIX-STEPS.ppm.
    frames_every: Option<(u64, PathBuf)>,
    /// Count where the guest's instruction pointer is, every 4099th step (a prime, so a loop of a power of two steps does not hide), and report the top places.
    hot_spots: bool,
    pad: Vec<(u64, Pad)>,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let path = args.next().ok_or(USAGE)?;
    let mut opts = Options {
        path: path.into(),
        file: "default.xbe".into(),
        partition: None,
        probe: None,
        runtime: None,
        trace: 0,
        frame: None,
        dsp_dump: None,
        survey_draws: false,
        render: false,
        gpu_capture: None,
        hot_spots: false,
        pad: Vec::new(),
        frames_every: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--inspect" => {}
            "--probe" => {
                let budget = number(&args.next().ok_or("--probe requires a step budget")?)?;
                if budget == 0 || budget > MAX_BUDGET {
                    return Err(format!("probe budget must be 1..={MAX_BUDGET}"));
                }
                opts.probe = Some(budget);
            }
            "--run" => {
                let budget = number(&args.next().ok_or("--run requires a step budget")?)?;
                if budget == 0 || budget > MAX_RUNTIME_BUDGET {
                    return Err(format!("runtime budget must be 1..={MAX_RUNTIME_BUDGET}"));
                }
                opts.runtime = Some(budget);
            }
            "--trace" => {
                let count = number(&args.next().ok_or("--trace requires a count")?)?;
                if count > 1024 {
                    return Err("trace is limited to 1024 instructions".into());
                }
                opts.trace = count as usize;
            }
            "--file" => opts.file = args.next().ok_or("--file requires an XDVDFS path")?,
            "--frame" => opts.frame = Some(args.next().ok_or("--frame requires a path")?.into()),
            "--dsp-dump" => {
                opts.dsp_dump = Some(
                    args.next()
                        .ok_or("--dsp-dump requires a path prefix")?
                        .into(),
                )
            }
            "--survey-draws" => opts.survey_draws = true,
            "--pad" | "--pad-at" => {
                let refresh = if arg == "--pad-at" {
                    number(&args.next().ok_or("--pad-at requires a refresh number")?)?
                } else {
                    0
                };
                let state = pad_state(&args.next().ok_or("missing pad state")?)?;
                opts.pad.push((refresh, state));
            }
            "--hot-spots" => opts.hot_spots = true,
            "--frames-every" => {
                let steps = number(&args.next().ok_or("--frames-every requires a step count and a prefix")?)?;
                let prefix = args.next().ok_or("--frames-every requires a step count and a prefix")?;
                opts.frames_every = Some((steps.max(1), prefix.into()));
            }
            "--render" => {
                opts.render = true;
                opts.survey_draws = true;
            }
            "--gpu-capture" => {
                opts.gpu_capture = Some(
                    args.next()
                        .ok_or("--gpu-capture requires a path prefix")?
                        .into(),
                );
                // A capture is of a survey: it needs the run to go past the first draw.
                opts.survey_draws = true;
            }
            "--partition-offset" => {
                opts.partition = Some(number(
                    &args.next().ok_or("--partition-offset requires bytes")?,
                )?)
            }
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    if opts.probe.is_some() && opts.runtime.is_some() {
        return Err("choose either --probe or --run".into());
    }
    opts.pad.sort_by_key(|&(refresh, _)| refresh);
    Ok(opts)
}

fn prepare(exe: &Executable, bytes: &[u8]) -> Result<(Cpu, Memory), String> {
    let loaded = load_image(exe, bytes).map_err(|e| e.to_string())?;
    Ok((loaded.cpu, loaded.memory))
}

fn floating_point(cpu: &Cpu) -> String {
    // Hex strings preserve all 80/128 bits in JSON consumers that represent
    // JSON numbers using binary64. Registers are in physical x87 order;
    // TOP and the full tag word describe their logical interpretation.
    let st = cpu
        .st
        .iter()
        .map(|value| {
            quoted(&format!(
                "{:04x}{:016x}",
                value.sign_exponent, value.significand
            ))
        })
        .collect::<Vec<_>>()
        .join(",");
    let xmm = cpu
        .xmm
        .iter()
        .map(|value| quoted(&format!("{value:032x}")))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"fcw\":{},\"fsw\":{},\"ftw\":{},\"physical_registers\":[{st}],\"mxcsr\":{},\"xmm\":[{xmm}]}}",
        cpu.fcw, cpu.fsw, cpu.ftw, cpu.mxcsr
    )
}

/// What a run leaves behind besides its JSON.
struct Outputs<'a> {
    frame: Option<&'a Path>,
    dsp_dump: Option<&'a Path>,
    survey_draws: bool,
    render: bool,
    gpu_capture: Option<&'a Path>,
    hot_spots: bool,
    pad: &'a [(u64, Pad)],
    frames_every: Option<(u64, &'a Path)>,
}

fn runtime(
    bytes: &[u8],
    budget: u64,
    trace_limit: usize,
    file: &str,
    disc: Option<(&Path, u64)>,
    outputs: Outputs,
) -> Result<(String, i32), String> {
    let Outputs {
        frame,
        dsp_dump,
        survey_draws,
        render,
        gpu_capture,
        hot_spots,
        pad,
        frames_every,
    } = outputs;
    let mut machine = image::boot(bytes, file, disc)?;
    let mut changes = pad.iter();
    let mut change = changes.next();
    if change.is_some() {
        machine.memory.set_pad(Some(Default::default()));
    }
    sampler::start();
    machine.set_draw_survey(survey_draws);
    machine.set_render(render);
    if gpu_capture.is_some() {
        machine.start_gpu_capture(CAPTURE_METHODS);
    }
    let mut trace = std::collections::VecDeque::new();
    let mut iterations = 0u64;
    let mut places: std::collections::BTreeMap<u32, u64> = std::collections::BTreeMap::new();
    let reason = loop {
        if machine.steps == budget || iterations == budget {
            break StopReason::BudgetExhausted;
        }
        while let Some(&(refresh, state)) = change {
            if refresh > machine.refreshes {
                break;
            }
            machine.memory.set_pad(Some(state));
            change = changes.next();
        }
        if trace_limit != 0 {
            let cpu = &machine.kernel.cpu;
            let pc = cpu.eip;
            let code: String = (0..8)
                .map_while(|i| {
                    pc.checked_add(i)
                        .and_then(|at| machine.memory.read8(at).ok())
                })
                .map(|b| format!("{b:02x}"))
                .collect();
            let arguments = if machine.kernel_ordinal().is_some() {
                (1..=10)
                    .map(|i| {
                        cpu.regs[4]
                            .checked_add(i * 4)
                            .and_then(|at| machine.memory.read32(at).ok())
                            .map_or("null".into(), |value| value.to_string())
                    })
                    .collect::<Vec<String>>()
                    .join(",")
            } else {
                String::new()
            };
            let argument_memory_dwords = if machine.kernel_ordinal().is_some() {
                // One bounded watch word per raw argument. A mapped word is
                // diagnostic context, not a claim that the argument is a pointer.
                (1..=10)
                    .map(|i| {
                        cpu.regs[4]
                            .checked_add(i * 4)
                            .and_then(|at| machine.memory.read32(at).ok())
                            .and_then(|address| machine.memory.read32(address).ok())
                            .map_or("null".into(), |value| value.to_string())
                    })
                    .collect::<Vec<String>>()
                    .join(",")
            } else {
                String::new()
            };
            trace.push_back(format!(
                "{{\"thread\":{},\"eip\":{pc},\"bytes\":{},\"registers\":{:?},\"eflags\":{},\"fs_base\":{},\"fcw\":{},\"fsw\":{},\"arguments\":[{arguments}],\"argument_memory_dwords\":[{argument_memory_dwords}]}}",
                machine.kernel.current_thread_id().map_or("null".into(), |id| id.to_string()), quoted(&code), cpu.regs, cpu.eflags, cpu.fs_base, cpu.fcw, cpu.fsw
            ));
            if trace.len() > trace_limit {
                trace.pop_front();
            }
        }
        // Idle time skips count against the budget too, so a run whose
        // threads only wait still ends.
        iterations += 1;
        if let Some((every, prefix)) = frames_every
            && iterations.is_multiple_of(every)
        {
            let mut name = prefix.as_os_str().to_owned();
            name.push(format!("-{iterations:011}.ppm"));
            write_frame(&machine, Path::new(&name))?;
        }
        if hot_spots && iterations.is_multiple_of(4099) {
            *places.entry(machine.kernel.cpu.eip >> 4).or_default() += 1;
        }
        if let Err(reason) = machine.step_or_skip() {
            break reason;
        }
    };
    sampler::finish();
    let code = match reason {
        StopReason::Finished | StopReason::Halted => 0,
        StopReason::Cpu(_) => 2,
        StopReason::BudgetExhausted => 4,
        StopReason::Interrupt(_) => 5,
        StopReason::Kernel(_) | StopReason::DpcPending(_) => 6,
        StopReason::Gpu(_) | StopReason::Pgraph(_) => 8,
        StopReason::Idle => 7,
        StopReason::Usb(_) => 9,
        StopReason::Audio(_) => 10,
        StopReason::Apu(_) => 11,
    };
    let calls: Vec<String> = machine
        .kernel_calls
        .iter()
        .map(|(ordinal, count)| format!("{{\"ordinal\":{ordinal},\"count\":{count}}}"))
        .collect();
    let gpu_methods: Vec<String> = machine
        .gpu_methods
        .iter()
        .map(|(method, count)| format!("{{\"method\":{method},\"count\":{count}}}"))
        .collect();
    let frame = match frame {
        Some(path) => write_frame(&machine, path)?,
        None => "null".into(),
    };
    if let Some(prefix) = dsp_dump {
        write_dsp_dump(&machine, prefix)?;
    }
    if let Some(prefix) = gpu_capture {
        write_gpu_capture(&machine, prefix)?;
    }
    let hot = {
        let mut top: Vec<(u32, u64)> = places.into_iter().collect();
        top.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
        top.iter()
            .take(24)
            .map(|(place, count)| format!("{{\"eip\":{},\"count\":{count}}}", place << 4))
            .collect::<Vec<_>>()
            .join(",")
    };
    let draw_log = machine
        .draw_log()
        .iter()
        .take(200)
        .map(|draw| {
            format!(
                "{{\"primitive\":{},\"vertices\":{},\"paths\":{},\"arrays\":{},\"transform_mode\":{}}}",
                draw.primitive, draw.vertices, draw.paths, draw.arrays, draw.transform_mode
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let dsp_state = |encode: bool| {
        machine.memory.apu().map_or("null".into(), |apu| {
            let dsp = if encode { &apu.ep } else { &apu.gp };
            format!(
                "{{\"pc\":{},\"instructions\":{},\"dma_nodes\":{},\"pcm_samples\":{},\"pcm_nonzero_samples\":{},\"frames\":{}}}",
                dsp.cpu.pc,
                dsp.cpu.instructions,
                dsp.io.nodes,
                dsp.io.pcm_samples,
                dsp.io.pcm_nonzero_samples,
                apu.dsp_frames[usize::from(encode)]
            )
        })
    };
    let routines = [1u32, 3, 5, 6]
        .iter()
        .filter_map(|&level| {
            let object = machine.kernel.interrupt_object(level)?;
            let routine = machine.memory.read32(object).ok()?;
            let context = machine.memory.read32(object + 4).ok()?;
            Some(format!("{{\"level\":{level},\"routine\":{routine},\"context\":{context}}}"))
        })
        .collect::<Vec<_>>()
        .join(",");
    let threads = machine
        .kernel
        .thread_report(&machine.memory)
        .iter()
        .map(|(id, state, eip, esp, stack)| {
            format!(
                "{{\"id\":{id},\"state\":\"{state:?}\",\"eip\":{eip},\"esp\":{esp},\"stack\":{stack:?}}}"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let aci_box = |offset: u32| {
        machine.memory.aci().and_then(|aci| aci.dma_box(offset)).map_or("null".into(), |b| {
            format!(
                "{{\"bdbar\":{},\"civ\":{},\"lvi\":{},\"sr\":{},\"picb\":{},\"piv\":{},\"cr\":{}}}",
                b.bdbar, b.civ, b.lvi, b.sr, b.picb, b.piv, b.cr
            )
        })
    };
    let box_writes = machine
        .memory
        .aci()
        .map(|aci| {
            aci.box_writes
                .iter()
                .map(|(time, offset, size, value)| format!("[{time},{offset},{size},{value}]"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let aci = format!(
        "{{\"pcm_out\":{},\"spdif_out\":{},\"writes\":[{box_writes}]}}",
        aci_box(xbox::aci::PCM_OUT),
        aci_box(xbox::aci::SPDIF_OUT)
    );
    let audio = format!(
        "{{\"aci\":{aci},\"interrupt_routines\":[{routines}],\"threads\":[{threads}],\"vp_methods\":{},\"active_voices\":{},\"gp_started\":{},\"ep_started\":{},\"played_samples\":{},\"gp\":{},\"ep\":{}}}",
        machine.memory.apu().map_or(0, |apu| apu.methods),
        machine
            .memory
            .apu()
            .map_or(0, |apu| apu.active_voices.len()),
        machine.memory.apu().is_some_and(|apu| apu.gp.started),
        machine.memory.apu().is_some_and(|apu| apu.ep.started),
        machine
            .memory
            .aci()
            .map_or(0, |aci| aci.played.values().map(Vec::len).sum::<usize>()),
        dsp_state(false),
        dsp_state(true),
    );
    let display = match machine.kernel.display {
        Some(mode) => format!(
            "{{\"mode\":{},\"width\":{},\"height\":{},\"format\":{},\"pitch\":{},\"frame_buffer\":{}}}",
            mode.mode, mode.width, mode.height, mode.format, mode.pitch, mode.frame_buffer
        ),
        None => "null".into(),
    };
    let interrupts = machine
        .interrupts
        .iter()
        .map(|(level, count)| format!("{{\"level\":{level},\"count\":{count}}}"))
        .collect::<Vec<_>>()
        .join(",");
    let tls_self_pointer = machine
        .kernel
        .current_thread_id()
        .and_then(|id| machine.kernel.thread_info(id))
        .is_some_and(|thread| {
            thread.tls_data != 0
                && machine.memory.read32(thread.tls_data).ok() == thread.tls_data.checked_add(4)
        });
    let clocks = machine.kernel.clocks();
    let virtual_clocks = format!(
        "{{\"interrupt_100ns\":\"{}\",\"system_100ns\":\"{}\"}}",
        clocks.interrupt_100ns, clocks.system_100ns
    );
    let timer_count = machine.kernel.timer_count();
    let dpc_pending = machine.kernel.has_pending_dpcs();
    let filesystem = machine.kernel.filesystem();
    let guest_fs = format!(
        "{{\"nodes\":{},\"open_files\":{},\"resident_data_bytes\":{}}}",
        filesystem.node_count(),
        filesystem.open_count(),
        filesystem.resident_data_bytes()
    );
    let boot_image_path = quoted(
        &machine
            .exports
            .boot_profile
            .image_path
            .iter()
            .map(|&byte| char::from(byte))
            .collect::<String>(),
    );
    let table = machine
        .executable
        .base
        .checked_add(0x120)
        .and_then(|at| machine.memory.read32(at).ok());
    let section_runtime = machine
        .executable
        .sections
        .iter()
        .enumerate()
        .map(|(index, section)| {
            let header = table.and_then(|base| base.checked_add(index as u32 * 56));
            let word = |offset| {
                header
                    .and_then(|base| base.checked_add(offset))
                    .and_then(|at| machine.memory.read32(at).ok())
            };
            let endpoint = |offset| {
                word(offset)
                    .and_then(|at| machine.memory.read16(at).ok())
                    .map_or("null".into(), |value| value.to_string())
            };
            format!(
                "{{\"name\":{},\"references\":{},\"head_shared\":{},\"tail_shared\":{}}}",
                quoted(&section.name),
                word(24).map_or("null".into(), |value| value.to_string()),
                endpoint(28),
                endpoint(32)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let pad_reports = machine.memory.ohci().map_or(0, |usb| usb.pad_reports());
    Ok((
        format!(
            "{{\"mode\":\"partial_kernel_hle\",\"boot_image_path\":{boot_image_path},\"steps\":{},\"stop\":{},\"detail\":{},\"eip\":{},\"registers\":{:?},\"eflags\":{},\"fs_base\":{},\"floating_point\":{},\"thread_count\":{},\"live_threads\":{},\"tls_self_pointer_valid\":{tls_self_pointer},\"mapped_bytes\":{},\"kernel_calls\":[{}],\"gpu_methods\":[{}],\"gpu_clears\":{},\"gpu_color_clear_pixels\":{},\"gpu_zeta_clear_pixels\":{},\"gpu_flips\":{},\"gpu_traps\":{},\"gpu_draws\":{},\"gpu_draw_vertices\":{},\"gpu_draw_pixels\":{},\"spin_skips\":{},\"draw_log\":[{draw_log}],\"hot_spots\":[{hot}],\"refreshes\":{},\"pad_reports\":{pad_reports},\"interrupts\":[{interrupts}],\"display\":{display},\"audio\":{audio},\"frame\":{frame},\"timer_count\":{timer_count},\"dpc_pending\":{dpc_pending},\"virtual_clocks\":{virtual_clocks},\"guest_fs\":{guest_fs},\"section_runtime\":[{section_runtime}],\"trace\":[{}]}}",
            machine.steps,
            quoted(reason.name()),
            quoted(&reason.to_string()),
            machine.kernel.cpu.eip,
            machine.kernel.cpu.regs,
            machine.kernel.cpu.eflags,
            machine.kernel.cpu.fs_base,
            floating_point(&machine.kernel.cpu),
            machine.kernel.thread_count(),
            machine.kernel.live_threads(),
            machine.memory.mapped_bytes(),
            calls.join(","),
            gpu_methods.join(","),
            machine.gpu_clears,
            machine.gpu_color_clear_pixels,
            machine.gpu_zeta_clear_pixels,
            machine.gpu_flips,
            machine.gpu_traps,
            machine.gpu_draws,
            machine.gpu_draw_vertices,
            machine.gpu_draw_pixels,
            machine.spin_skips,
            machine.refreshes,
            trace.into_iter().collect::<Vec<_>>().join(",")
        ),
        code,
    ))
}

/// Writes the GPU capture: the methods PGRAPH executed (`PREFIX.methods`), the retail RAM
/// (`PREFIX.ram`) and the NV2A's instance memory (`PREFIX.pramin`), the files `replay-xbox` reads.
fn write_gpu_capture(machine: &Machine, prefix: &Path) -> Result<(), String> {
    let (methods, _cut) = machine.gpu_capture().ok_or("no capture was started")?;
    let with = |extension: &str| {
        let mut path = prefix.as_os_str().to_owned();
        path.push(extension);
        PathBuf::from(path)
    };
    std::fs::write(with(".methods"), xbox::capture::encode_methods(methods))
        .map_err(|e| e.to_string())?;
    std::fs::write(with(".ram"), xbox::capture::dump_ram(&machine.memory))
        .map_err(|e| e.to_string())?;
    let pramin = machine
        .memory
        .nv2a()
        .map_or(Vec::new(), |gpu| gpu.pramin().to_vec());
    std::fs::write(with(".pramin"), pramin).map_err(|e| e.to_string())
}

/// Writes each APU DSP's X, Y and P memories as DWORD-padded little-endian
/// 24-bit words (`PREFIX-gp.p`, `PREFIX-ep.x`, ...), the format `dsp-list` reads.
fn write_dsp_dump(machine: &Machine, prefix: &Path) -> Result<(), String> {
    let Some(apu) = machine.memory.apu() else {
        return Ok(());
    };
    for (name, dsp) in [("gp", &apu.gp), ("ep", &apu.ep)] {
        for (space, words) in [("x", &dsp.x), ("y", &dsp.y), ("p", &dsp.p)] {
            let bytes: Vec<u8> = words
                .iter()
                .flat_map(|w| (w & 0xff_ffff).to_le_bytes())
                .collect();
            let mut path = prefix.as_os_str().to_owned();
            path.push(format!("-{name}.{space}"));
            std::fs::write(&path, bytes)
                .map_err(|e| format!("{}: {e}", Path::new(&path).display()))?;
        }
    }
    Ok(())
}

/// Writes what the display scans out now (PCRTC_START in the display mode)
/// as a binary PPM, and describes it.
fn write_frame(machine: &Machine, path: &Path) -> Result<String, String> {
    let Some(mode) = machine.kernel.display else {
        return Ok("{\"written\":false,\"reason\":\"no display mode set\"}".into());
    };
    let start = machine
        .memory
        .nv2a()
        .map_or(mode.frame_buffer, |gpu| gpu.scanout_start())
        & 0x07ff_ffff;
    let mut row = vec![0u8; (mode.width * mode.bytes_per_pixel) as usize];
    let mut pixels = Vec::with_capacity((mode.width * mode.height * 3) as usize);
    let mut lit = 0u64;
    for y in 0..mode.height {
        let at = u64::from(start) + u64::from(y) * u64::from(mode.pitch);
        if at + row.len() as u64 > 64 << 20 {
            return Err(format!("scanout row {y} outside RAM at {at:#x}"));
        }
        machine
            .memory
            .read_bytes(0x8000_0000 | at as u32, &mut row)
            .map_err(|e| format!("scanout row {y}: {e}"))?;
        for x in 0..mode.width as usize {
            let rgb = match mode.bytes_per_pixel {
                4 => [row[x * 4 + 2], row[x * 4 + 1], row[x * 4]],
                _ => {
                    let v = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]);
                    if mode.format == 0x11 {
                        [
                            ((v >> 11) << 3) as u8,
                            (((v >> 5) & 0x3f) << 2) as u8,
                            ((v & 0x1f) << 3) as u8,
                        ]
                    } else {
                        [
                            (((v >> 10) & 0x1f) << 3) as u8,
                            (((v >> 5) & 0x1f) << 3) as u8,
                            ((v & 0x1f) << 3) as u8,
                        ]
                    }
                }
            };
            if rgb != [0, 0, 0] {
                lit += 1;
            }
            pixels.extend_from_slice(&rgb);
        }
    }
    let mut file = format!("P6\n{} {}\n255\n", mode.width, mode.height).into_bytes();
    file.extend_from_slice(&pixels);
    std::fs::write(path, file).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!(
        "{{\"written\":true,\"start\":{start},\"width\":{},\"height\":{},\"lit_pixels\":{lit}}}",
        mode.width, mode.height
    ))
}

fn probe(
    exe: &Executable,
    bytes: &[u8],
    budget: u64,
    trace_limit: usize,
) -> Result<(String, i32), String> {
    let (mut cpu, mut memory) = prepare(exe, bytes)?;
    let mut steps = 0u64;
    let mut trace = Vec::new();
    let (reason, detail, exit_code) = loop {
        // The original thunk table remains unresolved. Reaching an import is
        // a useful boundary, not an implementation of that kernel service.
        if cpu.eip & 0x8000_0000 != 0 && exe.kernel_imports.contains(&(cpu.eip & 0x7fff_ffff)) {
            break (
                "unresolved_kernel_import",
                format!("ordinal {}", cpu.eip & 0x7fff_ffff),
                3,
            );
        }
        if steps == budget {
            break ("budget_exhausted", String::new(), 4);
        }
        let pc = cpu.eip;
        if trace.len() < trace_limit {
            let bytes: String = (0..8)
                .map_while(|i| pc.checked_add(i).and_then(|at| memory.read8(at).ok()))
                .map(|b| format!("{b:02x}"))
                .collect();
            trace.push(format!(
                "{{\"eip\":{pc},\"bytes\":{},\"registers\":{:?}}}",
                quoted(&bytes),
                cpu.regs
            ));
        }
        match cpu.step(&mut memory) {
            Ok(outcome) => {
                steps += 1;
                match outcome {
                    StepOutcome::Continue => {}
                    StepOutcome::Halted => break ("halted", String::new(), 0),
                    StepOutcome::Interrupt(number) => {
                        break ("software_interrupt", format!("interrupt {number:#x}"), 5);
                    }
                }
            }
            Err(error) => break ("cpu_error", format!("at {pc:#010x}: {error}"), 2),
        }
    };
    Ok((
        format!(
            "{{\"mode\":\"entry_probe_without_xbox_runtime\",\"runtime_initialized\":false,\"tls_initialized\":false,\"steps\":{steps},\"stop\":{},\"detail\":{},\"eip\":{},\"registers\":{:?},\"eflags\":{},\"mapped_bytes\":{},\"trace\":[{}]}}",
            quoted(reason),
            quoted(&detail),
            cpu.eip,
            cpu.regs,
            cpu.eflags,
            memory.mapped_bytes(),
            trace.join(",")
        ),
        exit_code,
    ))
}

fn run() -> Result<i32, String> {
    let mut args = std::env::args().skip(1).peekable();
    if matches!(args.peek().map(String::as_str), Some("--help" | "-h")) {
        println!("{USAGE}");
        return Ok(0);
    }
    let opts = options(args)?;
    let (bytes, partition, image_size) = image::input(&opts.path, &opts.file, opts.partition)?;
    let exe = xbe::parse(&bytes).map_err(|e| e.to_string())?;
    let (title, title_id, region) = exe.certificate.as_ref().map_or(("", 0, 0), |c| {
        (c.title_name.as_str(), c.title_id, c.region)
    });
    let sections: Vec<String> = exe.sections.iter().map(|section| format!(
        "{{\"name\":{},\"address\":{},\"size\":{},\"raw_offset\":{},\"raw_size\":{},\"flags\":{}}}",
        quoted(&section.name), section.virtual_address, section.virtual_size, section.raw_offset, section.raw_size, section.flags
    )).collect();
    let (diagnostic, exit_code) = if let Some(budget) = opts.probe {
        probe(&exe, &bytes, budget, opts.trace)?
    } else {
        ("null".into(), 0)
    };
    let (runtime_result, exit_code) = if let Some(budget) = opts.runtime {
        let disc = partition.map(|offset| (opts.path.as_path(), offset));
        runtime(
            &bytes,
            budget,
            opts.trace,
            &opts.file,
            disc,
            Outputs {
                frame: opts.frame.as_deref(),
                dsp_dump: opts.dsp_dump.as_deref(),
                survey_draws: opts.survey_draws,
                render: opts.render,
                gpu_capture: opts.gpu_capture.as_deref(),
                hot_spots: opts.hot_spots,
                pad: &opts.pad,
                frames_every: opts.frames_every.as_ref().map(|(n, prefix)| (*n, prefix.as_path())),
            },
        )?
    } else {
        ("null".into(), exit_code)
    };
    println!(
        "{{\"input\":{},\"input_bytes\":{image_size},\"partition_offset\":{},\"xbe_bytes\":{},\"kind\":{},\"title\":{},\"title_id\":{title_id},\"region\":{region},\"base\":{},\"image_size\":{},\"entry\":{},\"stack_size\":{},\"kernel_thunk\":{},\"kernel_imports\":{:?},\"sections\":[{}],\"probe\":{diagnostic},\"runtime\":{runtime_result},\"frames\":0,\"gameplay_verified\":false}}",
        quoted(&opts.path.display().to_string()),
        partition.map_or("null".into(), |p| p.to_string()),
        bytes.len(),
        quoted(&format!("{:?}", exe.kind)),
        quoted(title),
        exe.base,
        exe.image_size,
        exe.entry,
        exe.stack_size,
        exe.kernel_thunk,
        exe.kernel_imports,
        sections.join(",")
    );
    Ok(exit_code)
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("run-xbox: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xbox::xbe::{Kind, Section};

    #[test]
    fn pad_digital_names_match_the_legacy_masks() {
        assert_eq!(pad_state("0").unwrap(), Pad::default());
        for (i, key) in ["up", "down", "left", "right", "Start", "Back", "L3", "R3"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(pad_state(key).unwrap().buttons, 1 << i);
        }
        assert_eq!(pad_state("back+right"), pad_state("40"));
        assert_eq!(pad_state("start"), pad_state("0x10"));
    }

    #[test]
    fn pressure_buttons_and_both_sticks_share_one_report() {
        let pad = pad_state(
            "a+b=1+X=2+y=3+black=4+white=5+LT=6+rt=7+left+lx=-32768+LY=32767+rx=12+ry=-34",
        )
        .unwrap();
        assert_eq!(pad.buttons, 4);
        assert_eq!(pad.analog, [255, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(pad.left, [-32768, 32767]);
        assert_eq!(pad.right, [12, -34]);
    }

    #[test]
    fn pad_schedule_is_sorted_and_each_event_resets_unspecified_controls() {
        let args = [
            "Demo.xbe", "--run", "100", "--pad-at", "12", "0", "--pad", "a+right", "--pad-at", "6",
            "lx=1200",
        ];
        let events = options(args.into_iter().map(String::from)).unwrap().pad;
        assert_eq!(events[0], (0, pad_state("A+right").unwrap()));
        assert_eq!(events[1], (6, pad_state("lx=1200").unwrap()));
        assert_eq!(events[2], (12, Pad::default()));
    }

    #[test]
    fn invalid_controls_and_out_of_range_pad_values_are_rejected() {
        for state in [
            "",
            "256",
            "0x100",
            "lx",
            "rx=32768",
            "ry=-32769",
            "lt=-1",
            "b=256",
            "x=",
            "up=1",
            "a++b",
            "bad",
        ] {
            assert!(pad_state(state).is_err(), "{state}");
        }
    }

    fn program(code: &[u8]) -> (Executable, Vec<u8>) {
        let mut bytes = vec![0; 0x200 + code.len()];
        bytes[0x200..].copy_from_slice(code);
        let exe = Executable {
            base: 0x10000,
            header_size: 0x200,
            image_size: 0x2000,
            entry: 0x11000,
            stack_size: 65536,
            kernel_thunk: 0,
            kernel_imports: vec![],
            sections: vec![Section {
                flags: xbe::SECTION_EXECUTABLE,
                virtual_address: 0x11000,
                virtual_size: 4096,
                raw_offset: 0x200,
                raw_size: code.len() as u32,
                name: ".text".into(),
            }],
            tls: None,
            certificate: None,
            kind: Kind::Retail,
        };
        (exe, bytes)
    }

    #[test]
    fn bss_has_no_file_extent_and_is_zeroed() {
        let (mut exe, bytes) = program(&[0xf4]);
        exe.image_size = 0x3000;
        exe.sections.push(Section {
            flags: xbe::SECTION_WRITABLE,
            virtual_address: 0x12000,
            virtual_size: 4096,
            raw_offset: u32::MAX,
            raw_size: 0,
            name: ".bss".into(),
        });
        let (_, memory) = prepare(&exe, &bytes).unwrap();
        assert_eq!(memory.read32(0x12000), Ok(0));
        assert_eq!(memory.read8(0x12fff), Ok(0));
    }

    #[test]
    fn entry_probe_stops_on_unresolved_kernel_call_without_faking_a_return() {
        let (mut exe, bytes) = program(&[0xb8, 42, 0, 0, 0x80, 0xff, 0xd0]);
        exe.kernel_imports = vec![42];
        let (json, code) = probe(&exe, &bytes, 20, 0).unwrap();
        assert_eq!(code, 3);
        assert!(json.contains("\"stop\":\"unresolved_kernel_import\""));
        assert!(json.contains("\"detail\":\"ordinal 42\""));
        assert!(json.contains("\"steps\":2"));
        assert!(json.contains("\"runtime_initialized\":false"));
    }

    #[test]
    fn loop_stops_at_the_work_budget() {
        let (exe, bytes) = program(&[0xeb, 0xfe]);
        let (json, code) = probe(&exe, &bytes, 10, 2).unwrap();
        assert_eq!(code, 4);
        assert!(json.contains("\"steps\":10"));
        assert!(json.contains("\"stop\":\"budget_exhausted\""));
    }

    #[test]
    fn oversized_stack_is_an_explicit_error() {
        let (mut exe, bytes) = program(&[0xf4]);
        exe.stack_size = u32::MAX;
        assert!(prepare(&exe, &bytes).is_err());
    }

    #[test]
    fn json_strings_escape_control_characters() {
        assert_eq!(quoted("a\"\\\n\u{1}"), "\"a\\\"\\\\\\n\\u0001\"");
    }
}
