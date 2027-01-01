//! Exercise the public PGRAPH interface using the same two triangles on
//! software and GLES. The synthetic texture includes alpha and pitch padding.

use xbox::memory::Memory;
use xbox::nv2a::{Method, ObjectBinding, PRAMIN_BASE};
use xbox::pgraph::{Blit, Effect, Pgraph, Renderer, RendererStats};

const BASE: u32 = 0x10000;
const TEXTURE: u32 = 0x80000;
const PITCH: u32 = 3072;
const HEIGHT: u32 = 480;
const WIDTH: u32 = 720;
const SIDE: u32 = 256;
const DMA: u32 = 0x400;

struct Rig {
    graph: Pgraph,
    memory: Memory,
    side: u32,
}

impl Rig {
    fn new() -> Self {
        let mut memory = Memory::new();
        memory.enable_nv2a();
        let size = TEXTURE + PITCH * HEIGHT;
        memory.map_zeroed(0x8000_0000 + BASE, size).unwrap();
        for (offset, value) in [(0, 0xb03d), (4, size - 1), (8, BASE | 3)] {
            memory.write32(PRAMIN_BASE + DMA + offset, value).unwrap();
        }
        let mut bytes = vec![0; (PITCH * HEIGHT) as usize];
        let mut state = 0x1234_5678u32;
        for byte in &mut bytes {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (state >> 24) as u8;
        }
        // At (168,155) with the 1/32 bias this footprint gives blue
        // 154.499977... in exact arithmetic but 154.5 through the f32
        // sampler. A plain fixed-point round would write 154 instead of 155.
        for (x, y, blue) in [(473, 291, 161), (474, 291, 142), (473, 292, 56), (474, 292, 4)] {
            bytes[(y * PITCH + 4 * x) as usize] = blue;
        }
        memory.write_bytes(0x8000_0000 + BASE + TEXTURE, &bytes).unwrap();
        let mut rig = Self { graph: Pgraph::new(), memory, side: SIDE };
        rig.graph.set_render(true);
        // Color starts four bytes into a page. Also check the words just
        // outside the destination when comparing the results.
        for (method, value) in [
            (0, 0xa097), (0x0194, DMA), (0x0188, DMA),
            (0x0208, 0x0808_0228), (0x0200, SIDE << 16), (0x0204, SIDE << 16),
            (0x020c, 4 * SIDE), (0x0210, 4),
            (0x1b00, TEXTURE), (0x1b04, 0x11222), (0x1b08, 0x10303),
            (0x1b0c, 1 << 30), (0x1b10, PITCH << 16), (0x1b14, 0x0202_2000),
            (0x1b1c, WIDTH << 16 | HEIGHT), (0x1e70, 1),
            (0x1e60, 1), (0x0ac0, 0x2008), (0x0260, 0x1814_0000),
            (0x1e40, 0xc00), (0x0aa0, 0xc00), (0x0288, 0xc), (0x028c, 0x1c80),
            (0x0304, 1), (0x0344, 0x8003), (0x0348, 0x8004), (0x0350, 0x8006),
            (0x034c, 0xffff_ffff), (0x0358, 0x0101_0101), (0x1e94, 6), (0x1e9c, 0),
        ] {
            rig.send(method, value);
        }
        // Vertex program passes position, diffuse and texcoord 0 through.
        for (input, output) in [(0, 0), (3, 3), (9, 9)] {
            rig.send(0x0b00, 0);
            rig.send(0x0b04, 1 << 21 | input << 9 | 0x1b);
            rig.send(0x0b08, 2 << 26);
            rig.send(0x0b0c, 0xf800 | output << 3 | u32::from(input == 9));
        }
        rig
    }

    fn send(&mut self, method: u16, parameter: u32) -> Effect {
        let command = Method {
            channel: 0, subchannel: 0, method, parameter,
            object: Some(ObjectBinding {
                handle: 0xa097, instance: 0x300, class: 0x97, context: [0x97, 0, 0, 0],
            }),
            resolved_parameter: match method {
                0 => Some(0x300),
                0x0194 | 0x0188 => Some(DMA),
                _ => None,
            },
        };
        self.graph.execute(&command, &mut self.memory).unwrap()
    }

    fn strip(&mut self, bias: f32, span: u32) -> Effect {
        self.send(0x17fc, 6);
        for (u, v) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            self.send(0x1590, ((u * WIDTH) as f32).to_bits());
            self.send(0x1594, ((v * HEIGHT) as f32).to_bits());
            self.send(0x1500, ((u * span) as f32 + bias).to_bits());
            self.send(0x1504, ((v * span) as f32 + bias).to_bits());
            self.send(0x1508, 0);
        }
        self.send(0x17fc, 0)
    }

    fn render(&mut self, bias: f32) -> Vec<u8> {
        assert_eq!(self.strip(bias, self.side), Effect::Draw {
            primitive: 6, vertices: 4, pixels: u64::from(self.side * self.side),
        });
        let mut bytes = vec![0; (4 * self.side * self.side + 8) as usize];
        self.memory.read_bytes(0x8000_0000 + BASE, &mut bytes).unwrap();
        bytes
    }
}

fn compare(cpu: &mut Rig, gpu: &mut Rig, bias: f32) {
    let a = cpu.render(bias);
    let b = gpu.render(bias);
    if let Some(i) = a.iter().zip(&b).position(|(a, b)| a != b) {
        panic!("different color surface at byte {i}: software {}, device {}", a[i], b[i]);
    }
}

#[test]
#[ignore = "needs GLES 3.1, e.g. LIBGL_ALWAYS_SOFTWARE=1 on Mesa"]
fn gles_matches_software_including_rounding_and_reuse() {
    let mut cpu = Rig::new();
    let mut gpu = Rig::new();
    let renderer = xbox_gl::Renderer::new().unwrap();
    eprintln!("NV2A on {}", renderer.name());
    gpu.graph.set_renderer(Box::new(renderer));
    compare(&mut cpu, &mut gpu, 1.0 / 32.0);
    let (_, _, rgb) = gpu.graph.read_color_surface(&gpu.memory).unwrap();
    assert_eq!(rgb[3 * (155 * SIDE as usize + 168) + 2], 155);
    // A dependent software draw must see the GPU result immediately. Then
    // feed the updated texture back into the same renderer at two sizes.
    for rig in [&mut cpu, &mut gpu] {
        rig.memory.write32(0x8000_0000 + BASE + TEXTURE, 0x1200_3423).unwrap();
        rig.send(0x034c, 0x7fff_ffff);
    }
    compare(&mut cpu, &mut gpu, 0.0);
    for rig in [&mut cpu, &mut gpu] {
        rig.send(0x034c, 0xffff_ffff);
    }
    compare(&mut cpu, &mut gpu, -1.0 / 32.0);
    for rig in [&mut cpu, &mut gpu] {
        rig.side = 128;
        rig.send(0x0208, 0x0707_0228);
        rig.send(0x0200, 128 << 16);
        rig.send(0x0204, 128 << 16);
        rig.send(0x020c, 128 * 4);
    }
    compare(&mut cpu, &mut gpu, 0.0);
    assert_eq!(gpu.graph.renderer_stats(), RendererStats {
        draws: 3, pixels: 2 * 65536 + 16384, fallbacks: 1, failures: 0,
    });
}

struct Reject;

impl Renderer for Reject {
    fn blit(&mut self, mut job: Blit) -> Result<Blit, String> {
        job.output().fill(0xcd);
        Err("device lost".into())
    }
}

#[test]
fn unsupported_draws_and_failed_readback_preserve_software_results() {
    let mut cpu = Rig::new();
    let mut device = Rig::new();
    device.graph.set_renderer(Box::new(Reject));
    let unsupported = [
        (0x034c, 0x7fff_ffff, 0xffff_ffff), // blend depends on previous color
        (0x0358, 0x0001_0101, 0x0101_0101), // masked alpha
        (0x1b14, 0x0101_0000, 0x0202_2000), // nearest filtering
        (0x1b00, 4, TEXTURE), // source aliases the destination
        (0x1b04, 0x11e22, 0x11222), // XRGB source
        (0x0208, 0x0808_0223, 0x0808_0228), // RGB565 target
        (0x0208, 0x0128, 0x0808_0228), // pitched target
        (0x1e60, 2, 1), // extra combiner stage
        (0x0ac0, 0x0804_0000, 0x2008), // RGB inputs
        (0x0260, 0, 0x1814_0000), // alpha inputs
        (0x1e40, 0, 0xc00), // RGB outputs
        (0x0aa0, 0, 0xc00), // alpha outputs
        (0x0288, 0, 0xc), // final combiner, first word
        (0x028c, 0, 0x1c80), // final combiner, second word
        (0x156c, 0x7fff_ffff, 0xffff_ffff), // diffuse alpha
    ];
    for (method, value, restore) in unsupported {
        cpu.send(method, value);
        device.send(method, value);
        compare(&mut cpu, &mut device, 0.0);
        cpu.send(method, restore);
        device.send(method, restore);
    }
    compare(&mut cpu, &mut device, 0.02); // subpixel bias outside the exact grid
    assert_eq!(device.strip(0.0, 0), Effect::Draw { primitive: 6, vertices: 4, pixels: 0 });
    device.send(0x17fc, 6);
    assert_eq!(device.send(0x17fc, 0), Effect::Draw { primitive: 6, vertices: 0, pixels: 0 });
    let fallbacks = unsupported.len() as u64 + 3;
    assert_eq!(device.graph.renderer_stats(), RendererStats {
        fallbacks, ..RendererStats::default()
    });
    let mut restored = Rig::new();
    restored.graph.reconnect_renderer(&mut device.graph);
    assert_eq!(device.graph.renderer_stats(), RendererStats::default());
    compare(&mut cpu, &mut restored, 1.0 / 32.0);
    compare(&mut cpu, &mut restored, 0.0);
    assert_eq!(restored.graph.renderer_stats(), RendererStats {
        draws: 0, pixels: 0, fallbacks: fallbacks + 2, failures: 1,
    });
}
