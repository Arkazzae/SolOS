// PGRAPH objects beyond Kelvin's clears: latched state, the transform
// constant memory, semaphore release, NV039 memory-to-memory copies and NV09F
// image blits through NV062 surfaces.
use xbox::memory::Memory;
use xbox::nv2a::{Method, ObjectBinding, PRAMIN_BASE};
use xbox::pgraph::{Effect, Error, Pgraph};

const KELVIN: u32 = 0x300;
const M2MF: u32 = 0x310;
const SURFACES: u32 = 0x320;
const BLIT: u32 = 0x330;
const DMA: u32 = 0x400;
const RAM: u32 = 0x10000;

fn dma(memory: &mut Memory, instance: u32, class: u32, base: u32, limit: u32) {
    for (offset, value) in [(0, 0xb000 | class), (4, limit), (8, base | 3)] {
        memory
            .write32(PRAMIN_BASE + instance + offset, value)
            .unwrap();
    }
}

fn command(subchannel: u8, class: u16, instance: u32, method: u16, parameter: u32) -> Method {
    Method {
        channel: 0,
        subchannel,
        method,
        parameter,
        object: Some(ObjectBinding {
            handle: 0x1000 + instance,
            instance,
            class,
            context: [u32::from(class), 0, 0, 0],
        }),
        resolved_parameter: None,
    }
}

struct Gpu {
    graph: Pgraph,
    memory: Memory,
}

impl Gpu {
    fn new() -> Self {
        let mut memory = Memory::new();
        memory.enable_nv2a();
        memory.map_zeroed(0x8000_0000 + RAM, 0x4000).unwrap();
        dma(&mut memory, DMA, 0x3d, RAM, 0x3fff);
        Self {
            graph: Pgraph::new(),
            memory,
        }
    }

    fn bind(&mut self, subchannel: u8, class: u16, instance: u32) {
        let mut set = command(subchannel, class, instance, 0, 0x1000 + instance);
        set.resolved_parameter = Some(instance);
        assert_eq!(
            self.graph.execute(&set, &mut self.memory),
            Ok(Effect::ObjectBound)
        );
    }

    fn send(
        &mut self,
        subchannel: u8,
        class: u16,
        instance: u32,
        method: u16,
        parameter: u32,
    ) -> Result<Effect, Error> {
        let mut cmd = command(subchannel, class, instance, method, parameter);
        if (0x180..0x200).contains(&method) {
            cmd.resolved_parameter = Some(parameter);
        }
        self.graph.execute(&cmd, &mut self.memory)
    }
}

#[test]
fn kelvin_latches_state_and_loads_transform_constants_through_their_pointer() {
    let mut gpu = Gpu::new();
    gpu.bind(0, 0x97, KELVIN);
    assert_eq!(
        gpu.send(0, 0x97, KELVIN, 0x0a50, 0x3f80_0000),
        Ok(Effect::StateChanged)
    );
    assert_eq!(gpu.graph.kelvin_state(0, KELVIN, 0x0a50), Some(0x3f80_0000));
    gpu.send(0, 0x97, KELVIN, 0x1ea4, 60).unwrap();
    for (index, word) in (0..6u32).enumerate() {
        gpu.send(0, 0x97, KELVIN, 0x0b80 + index as u16 * 4, word)
            .unwrap();
    }
    assert_eq!(
        gpu.graph.transform_constant(0, KELVIN, 60),
        Some([0, 1, 2, 3])
    );
    assert_eq!(
        gpu.graph.transform_constant(0, KELVIN, 61),
        Some([4, 5, 0, 0])
    );
    assert_eq!(
        gpu.send(0, 0x97, KELVIN, 0x0110, 0),
        Ok(Effect::NoOperation)
    );
}

#[test]
fn kelvin_releases_a_semaphore_into_its_dma_object() {
    let mut gpu = Gpu::new();
    gpu.bind(0, 0x97, KELVIN);
    gpu.send(0, 0x97, KELVIN, 0x01a4, DMA).unwrap();
    gpu.send(0, 0x97, KELVIN, 0x1d6c, 0x40).unwrap();
    assert_eq!(
        gpu.send(0, 0x97, KELVIN, 0x1d70, 5),
        Ok(Effect::SemaphoreReleased {
            address: RAM + 0x40,
            value: 5
        })
    );
    assert_eq!(gpu.memory.read32(0x8000_0000 + RAM + 0x40), Ok(5));
}

#[test]
fn memory_to_memory_copies_lines_with_their_own_pitches() {
    let mut gpu = Gpu::new();
    gpu.bind(1, 0x39, M2MF);
    let data: Vec<u8> = (0..64).collect();
    gpu.memory.write_bytes(0x8000_0000 + RAM, &data).unwrap();
    for (method, value) in [(0x0184, DMA), (0x0188, DMA)] {
        gpu.send(1, 0x39, M2MF, method, value).unwrap();
    }
    // Two lines of 4 bytes, pitch 16 in, 8 out, to RAM + 0x1000.
    for (method, value) in [
        (0x030c, 0),
        (0x0310, 0x1000),
        (0x0314, 16),
        (0x0318, 8),
        (0x031c, 4),
        (0x0320, 2),
    ] {
        assert_eq!(
            gpu.send(1, 0x39, M2MF, method, value),
            Ok(Effect::StateChanged)
        );
    }
    assert_eq!(
        gpu.send(1, 0x39, M2MF, 0x0328, 0),
        Ok(Effect::Copy { bytes: 8 })
    );
    let mut out = [0; 12];
    gpu.memory.read_bytes(0x8000_1000 + RAM, &mut out).unwrap();
    assert_eq!(out, [0, 1, 2, 3, 0, 0, 0, 0, 16, 17, 18, 19]);
    // A notification request is not implemented yet.
    assert_eq!(
        gpu.send(1, 0x39, M2MF, 0x0328, 1),
        Err(Error::UnsupportedMethod { method: 0x0328 })
    );
}

#[test]
fn image_blit_copies_a_rectangle_between_surfaces() {
    let mut gpu = Gpu::new();
    gpu.bind(3, 0x62, SURFACES);
    gpu.bind(2, 0x9f, BLIT);
    for (method, value) in [(0x0184, DMA), (0x0188, DMA)] {
        gpu.send(3, 0x62, SURFACES, method, value).unwrap();
    }
    // 16-bit pixels, pitch 32 both ways, source at 0, destination at 0x800.
    for (method, value) in [
        (0x0300, 4),
        (0x0304, (32 << 16) | 32),
        (0x0308, 0),
        (0x030c, 0x800),
    ] {
        gpu.send(3, 0x62, SURFACES, method, value).unwrap();
    }
    for y in 0..4u32 {
        for x in 0..16u32 {
            gpu.memory
                .write16(0x8000_0000 + RAM + y * 32 + x * 2, (y * 16 + x) as u16)
                .unwrap();
        }
    }
    gpu.send(2, 0x9f, BLIT, 0x019c, SURFACES).unwrap();
    for (method, value) in [(0x02fc, 3), (0x0300, (1 << 16) | 2), (0x0304, 0)] {
        gpu.send(2, 0x9f, BLIT, method, value).unwrap();
    }
    // 3 x 2 pixels from (2, 1) to (0, 0).
    assert_eq!(
        gpu.send(2, 0x9f, BLIT, 0x0308, (2 << 16) | 3),
        Ok(Effect::Copy { bytes: 12 })
    );
    let pixel = |x: u32, y: u32| {
        gpu.memory
            .read16(0x8000_0000 + RAM + 0x800 + y * 32 + x * 2)
            .unwrap()
    };
    assert_eq!(
        [pixel(0, 0), pixel(2, 0), pixel(0, 1), pixel(2, 1)],
        [18, 20, 34, 36]
    );
    // Other operations are not implemented yet.
    gpu.send(2, 0x9f, BLIT, 0x02fc, 1).unwrap();
    assert!(gpu.send(2, 0x9f, BLIT, 0x0308, (2 << 16) | 3).is_err());
}

#[test]
fn unknown_classes_and_methods_outside_a_class_stop() {
    let mut gpu = Gpu::new();
    let mut set = command(4, 0x5f, 0x340, 0, 0x1340);
    set.resolved_parameter = Some(0x340);
    assert_eq!(
        gpu.graph.execute(&set, &mut gpu.memory),
        Err(Error::UnsupportedClass { class: 0x5f })
    );
    gpu.bind(3, 0x62, SURFACES);
    assert_eq!(
        gpu.send(3, 0x62, SURFACES, 0x0400, 0),
        Err(Error::UnsupportedMethod { method: 0x0400 })
    );
}
