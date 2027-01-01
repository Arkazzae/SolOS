use psp::kernel::Kernel;
use psp::mpeg::decoder::{
    AudioFrame, Codec, CodecCapabilities, Decoder, DecoderConfig, DecoderError, DecoderFactory,
    EncodedAu, Receive, SubmitStatus,
};
use psp::{Cpu, Import, Memory};
use std::{cell::RefCell, rc::Rc};

const BUFFER: u32 = 0x0881_0000;
const PCM: u32 = 0x0882_0000;
const META: u32 = 0x0883_0000;
const OWN: &[u8] = include_bytes!("fixtures/atrac-own.at3");

#[derive(Debug)]
struct MockFactory {
    packets: Rc<RefCell<Vec<Vec<u8>>>>,
}
#[derive(Debug)]
struct MockDecoder {
    packets: Rc<RefCell<Vec<Vec<u8>>>>,
    config: DecoderConfig,
    pending: Option<AudioFrame>,
    draining: bool,
}
impl DecoderFactory for MockFactory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities {
            h264: false,
            atrac3: true,
            atrac3_plus: true,
        }
    }
    fn open(&mut self, config: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        Ok(Box::new(MockDecoder {
            packets: self.packets.clone(),
            config,
            pending: None,
            draining: false,
        }))
    }
}
impl Decoder for MockDecoder {
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.pending.is_some() {
            return Ok(SubmitStatus::NeedOutput);
        }
        self.packets.borrow_mut().push(au.bytes.to_vec());
        let channels = self.config.channels.unwrap();
        let frames = if self.config.codec == Codec::Atrac3 {
            1024
        } else {
            2048
        };
        self.pending = Some(AudioFrame {
            samples: vec![au.id as i16 + 10; frames * channels as usize],
            channels,
            sample_rate: self.config.sample_rate.unwrap(),
            pts: None,
        });
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        Ok(self
            .pending
            .take()
            .map(Receive::Audio)
            .unwrap_or(if self.draining {
                Receive::Drained
            } else {
                Receive::NeedInput
            }))
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.draining = true;
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.pending = None;
        self.draining = false;
        Ok(())
    }
}
fn attach_mock(kernel: &mut Kernel) -> Rc<RefCell<Vec<Vec<u8>>>> {
    let packets = Rc::new(RefCell::new(Vec::new()));
    kernel
        .atrac
        .attach_decoder(Box::new(MockFactory {
            packets: packets.clone(),
        }))
        .unwrap();
    packets
}

fn decode(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, id: u32, pcm: u32) -> u32 {
    // Poison the o32 stack-home position: PSP argument5 must use r8.
    memory.write_u32(cpu.r[29] + 16, 0xdead_bee1).unwrap();
    call(
        kernel,
        cpu,
        memory,
        0x6a8c_3cd5,
        &[id, pcm, META, META + 4, META + 8],
    )
}

fn runtime() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(&mut cpu, &mut memory, &[], 0).unwrap();
    (kernel, cpu, memory)
}

fn call(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    for (index, &value) in args.iter().enumerate() {
        if index < 8 {
            cpu.r[4 + index] = value;
        } else {
            memory
                .write_u32(cpu.r[29] + (index as u32 - 8) * 4, value)
                .unwrap();
        }
    }
    kernel
        .invoke(
            &Import {
                library: "sceAtrac3plus".into(),
                nid,
                stub: 0x0880_1000,
            },
            cpu,
            memory,
        )
        .unwrap();
    cpu.r[2]
}

fn available(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, codec: u32) -> Vec<u32> {
    let mut ids = Vec::new();
    for _ in 0..7 {
        let id = call(kernel, cpu, memory, 0x780f_88d1, &[codec]);
        if id == 0x8063_0003 {
            break;
        }
        assert!(id < 6, "unexpected ID/error: {id:08x}");
        ids.push(id);
    }
    for &id in &ids {
        assert_eq!(call(kernel, cpu, memory, 0x61eb_33f5, &[id]), 0);
    }
    ids
}

// Hardware IDs and nontransactional error side effects: pinned ids.expected.
// https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/ids.expected
#[test]
fn default_and_reconfigured_pools_match_hardware_ids() {
    let (mut k, mut c, mut m) = runtime();
    for (at3, plus, expected_plus, expected_at3) in [
        (2, 2, vec![0, 1], vec![2, 3]),
        (3, 1, vec![0], vec![1, 2, 3]),
        (0, 3, vec![0, 1, 2], vec![]), // Real Tekken request.
        (6, 0, vec![], vec![0, 1, 2, 3, 4, 5]),
        (0, 0, vec![], vec![]),
        (0, u32::MAX, vec![], vec![]),
    ] {
        assert_eq!(call(&mut k, &mut c, &mut m, 0x132f_1eca, &[at3, plus]), 0);
        assert_eq!(available(&mut k, &mut c, &mut m, 0x1000), expected_plus);
        assert_eq!(available(&mut k, &mut c, &mut m, 0x1001), expected_at3);
    }
}

#[test]
fn oversize_reinit_keeps_the_prefix_that_fitted_despite_no_memory_error() {
    let (mut k, mut c, mut m) = runtime();
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x132f_1eca, &[999, 0]),
        0x8000_0022
    );
    assert_eq!(available(&mut k, &mut c, &mut m, 0x1000), Vec::<u32>::new());
    assert_eq!(
        available(&mut k, &mut c, &mut m, 0x1001),
        vec![0, 1, 2, 3, 4, 5]
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x132f_1eca, &[0, 999]),
        0x8000_0022
    );
    assert_eq!(available(&mut k, &mut c, &mut m, 0x1000), vec![0, 1, 2]);
    assert_eq!(available(&mut k, &mut c, &mut m, 0x1001), Vec::<u32>::new());
}

#[test]
fn any_open_id_makes_reinit_busy_before_changing_the_pool() {
    let (mut k, mut c, mut m) = runtime();
    let id = call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]);
    assert_eq!(id, 2);
    for args in [[1, 0], [0, 0], [999, 999], [u32::MAX, 0]] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, 0x132f_1eca, &args),
            0x8000_0021
        );
    }
    assert_eq!(call(&mut k, &mut c, &mut m, 0x61eb_33f5, &[id]), 0);
    assert_eq!(available(&mut k, &mut c, &mut m, 0x1000), vec![0, 1]);
    assert_eq!(available(&mut k, &mut c, &mut m, 0x1001), vec![2, 3]);
}

#[test]
fn released_lowest_id_is_reused_and_invalid_codec_precedes_exhaustion() {
    let (mut k, mut c, mut m) = runtime();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x132f_1eca, &[6, 0]), 0);
    for id in 0..5 {
        assert_eq!(call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]), id);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, 0x61eb_33f5, &[3]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]), 3);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]), 5);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]),
        0x8063_0003
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1002]),
        0x8063_0004
    );
    for id in [6, u32::MAX] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, 0x61eb_33f5, &[id]),
            0x8063_0005
        );
    }
}

#[test]
fn full_buffer_trims_real_priming_counts_samples_and_uses_psp_eabi_fifth_register() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    m.load(BUFFER, OWN).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x7a20_e7af,
        &[BUFFER, OWN.len() as u32],
    );
    assert_eq!(id, 2);
    assert_eq!(
        packets.borrow().len(),
        1,
        "SetData primes one complete codec frame"
    );
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
    assert_eq!(m.read_u32(META).unwrap(), 955);
    assert_eq!(m.read_u32(META + 4).unwrap(), 0);
    assert_eq!(m.read_u32(META + 8).unwrap(), u32::MAX);
    assert_eq!(m.read_u16(PCM).unwrap(), 11);
    let mut samples = 955;
    let mut calls = 1;
    while m.read_u32(META + 4).unwrap() == 0 {
        assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
        samples += m.read_u32(META).unwrap();
        calls += 1;
        assert!(calls <= 32);
    }
    assert_eq!(samples, 31675);
    assert_eq!(calls, 31);
    assert_eq!(packets.borrow().len(), 32);
    m.write_u32(META + 8, 0x1234_5678).unwrap();
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0x8063_0024);
    assert_eq!(m.read_u32(META).unwrap(), 0);
    assert_eq!(m.read_u32(META + 4).unwrap(), 1);
    assert_eq!(m.read_u32(META + 8).unwrap(), 0x1234_5678);
    // After EOS, remaining is neither dereferenced nor written; a caller's
    // unused invalid pointer must not replace the guest EOF result with a fault.
    c.r[4..9].copy_from_slice(&[id, PCM, META, META + 4, 0xdead_bee1]);
    k.invoke(
        &Import {
            library: "sceAtrac3plus".into(),
            nid: 0x6a8c_3cd5,
            stub: 0x0880_1000,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    assert_eq!(c.r[2], 0x8063_0024);
    assert_eq!(m.read_u32(META).unwrap(), 0);
    assert_eq!(m.read_u32(META + 4).unwrap(), 1);
    assert_eq!(m.read_u32(META + 8).unwrap(), 0x1234_5678);
}

#[test]
fn halfway_refill_handles_need_data_partial_bytes_and_transition_to_full() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    let initial = 76 + 384;
    m.load(BUFFER, &OWN[..initial]).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x0fae_370e,
        &[BUFFER, initial as u32, OWN.len() as u32],
    );
    assert_eq!(id, 2);
    m.write_u32(META + 8, 99).unwrap();
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0x8063_0023);
    assert_eq!(m.read_u32(META).unwrap(), 0);
    assert_eq!(m.read_u32(META + 4).unwrap(), 0);
    assert_eq!(m.read_u32(META + 8).unwrap(), 99);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x5d26_8707,
            &[id, META, META + 4, META + 8]
        ),
        0
    );
    assert_eq!(m.read_u32(META).unwrap(), BUFFER + initial as u32);
    assert_eq!(m.read_u32(META + 8).unwrap(), initial as u32);
    let rest = OWN.len() - initial;
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, rest as u32 + 1]),
        0x8063_0018
    );
    m.load(BUFFER + initial as u32, &OWN[initial..]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, 1]), 0);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, rest as u32 - 1]),
        0
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, 0]),
        0x8063_0009
    );
    assert_eq!(
        decode(&mut k, &mut c, &mut m, id, 0),
        0,
        "NULL PCM still consumes a real decoded frame"
    );
    assert_eq!(m.read_u32(META).unwrap(), 955);
    assert_eq!(m.read_u32(META + 8).unwrap(), u32::MAX);
    assert_eq!(packets.borrow().len(), 2);
}

#[test]
fn ring_streaming_wraps_guest_ram_and_submits_each_actual_file_block_once() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    let capacity = 4096;
    let initial = 2048;
    m.load(BUFFER, &OWN[..initial]).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x0fae_370e,
        &[BUFFER, initial as u32, capacity],
    );
    assert_eq!(id, 2);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x5d26_8707,
            &[id, META, META + 4, META + 8]
        ),
        0
    );
    assert_eq!(m.read_u32(META).unwrap(), BUFFER + 2048);
    assert_eq!(m.read_u32(META + 4).unwrap(), 1868); // 76+floor((4096-76)/384)*384 -2048.
    assert_eq!(m.read_u32(META + 8).unwrap(), 2048);
    let mut total = 0;
    let mut refills = 0;
    for _ in 0..64 {
        let status = decode(&mut k, &mut c, &mut m, id, PCM);
        if status == 0x8063_0023 {
            assert_eq!(
                call(
                    &mut k,
                    &mut c,
                    &mut m,
                    0x5d26_8707,
                    &[id, META, META + 4, META + 8]
                ),
                0
            );
            let pointer = m.read_u32(META).unwrap();
            let available = m.read_u32(META + 4).unwrap() as usize;
            let offset = m.read_u32(META + 8).unwrap() as usize;
            assert!(available > 0);
            m.load(pointer, &OWN[offset..offset + available]).unwrap();
            assert_eq!(
                call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, available as u32]),
                0
            );
            refills += 1;
        } else {
            assert_eq!(status, 0);
            total += m.read_u32(META).unwrap();
            if m.read_u32(META + 4).unwrap() != 0 {
                break;
            }
        }
    }
    assert_eq!(total, 31675);
    assert!(refills >= 3);
    assert_eq!(
        &*packets.borrow(),
        &OWN[76..]
            .chunks_exact(384)
            .map(<[u8]>::to_vec)
            .collect::<Vec<_>>()
    );
    assert_eq!(m.read_u32(META + 8).unwrap(), 0xffff_fffe);
}

#[test]
fn reset_warms_required_history_and_preserves_guest_sample_positions() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    m.load(BUFFER, OWN).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x7a20_e7af,
        &[BUFFER, OWN.len() as u32],
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 1000, 0, 0]),
        0
    );
    assert_eq!(call(&mut k, &mut c, &mut m, 0xe23e_3a35, &[id, META]), 0);
    assert_eq!(m.read_u32(META).unwrap(), 1000);
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
    assert_eq!(m.read_u32(META).unwrap(), 979);
    assert_eq!(m.read_u16(PCM).unwrap(), 12);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 0, 0, 0]), 0);
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
    assert_eq!(m.read_u32(META).unwrap(), 955);
    assert_eq!(m.read_u16(PCM).unwrap(), 11);
    assert!(packets.borrow().len() >= 6);
}

#[test]
fn id_state_and_codec_precedence_preserve_outputs_and_missing_backend_is_explicit() {
    let (mut k, mut c, mut m) = runtime();
    m.load(BUFFER, OWN).unwrap();
    m.load(META, &[0xa5; 12]).unwrap();
    assert_eq!(decode(&mut k, &mut c, &mut m, 999, PCM + 1), 0x8063_0005);
    let id = call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]);
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM + 1), 0x8063_0010);
    assert_eq!(m.read(META, 12).unwrap(), [0xa5; 12]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x0e2a_73ab, &[999, 0, 0]),
        0x8063_0005
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x0e2a_73ab, &[id, BUFFER, 0]),
        0x8063_0011
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x0e2a_73ab,
            &[0, BUFFER, OWN.len() as u32]
        ),
        0x8063_0005
    );
    let plus = call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1000]);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x0e2a_73ab,
            &[plus, BUFFER, OWN.len() as u32]
        ),
        0x8063_0007
    );
    let import = Import {
        library: "sceAtrac3plus".into(),
        nid: 0x0e2a_73ab,
        stub: 0x0880_1000,
    };
    c.r[4..8].copy_from_slice(&[id, BUFFER, OWN.len() as u32, 0]);
    assert!(matches!(
        k.invoke(&import, &mut c, &mut m),
        Err(psp::kernel::KernelError::Atrac(
            psp::atrac::AtracError::Decoder(DecoderError::Unavailable(Codec::Atrac3))
        ))
    ));
    assert_eq!(m.read(META, 12).unwrap(), [0xa5; 12]);
}

#[test]
fn fact_limits_zero_offset_normalization_and_first_sample_counts_match_hardware_rules() {
    // headerfields.expected: an offset0 means a whole frame for the length
    // limit, but offset0 and0x400 both yield955 first AT3 samples;0x200 yields443.
    for (offset, first_samples) in [(0_u32, 955), (0x400, 955), (0x200, 443)] {
        let (mut k, mut c, mut m) = runtime();
        attach_mock(&mut k);
        let mut bytes = OWN.to_vec();
        let limit = 70 * 1024 - 69 - if offset == 0 { 1024 } else { offset };
        bytes[60..64].copy_from_slice(&limit.to_le_bytes());
        bytes[64..68].copy_from_slice(&offset.to_le_bytes());
        bytes[72..76].copy_from_slice(&(70_u32 * 384).to_le_bytes());
        // The declared data can exceed the initially provided real bytes.
        m.load(BUFFER, &bytes).unwrap();
        let id = call(
            &mut k,
            &mut c,
            &mut m,
            0x7a20_e7af,
            &[BUFFER, bytes.len() as u32],
        );
        assert_eq!(id, 2);
        assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
        assert_eq!(m.read_u32(META).unwrap(), first_samples);
        assert_eq!(call(&mut k, &mut c, &mut m, 0x61eb_33f5, &[id]), 0);
        bytes[60..64].copy_from_slice(&(limit + 1).to_le_bytes());
        m.load(BUFFER, &bytes).unwrap();
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                0x7a20_e7af,
                &[BUFFER, bytes.len() as u32]
            ),
            0x8063_0008
        );
        assert_eq!(
            call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]),
            2,
            "failed SetDataAndGetID must release its ID"
        );
    }
}

#[test]
fn normal_metadata_queries_are_real_and_unimplemented_modes_are_not_advertised() {
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    let mut bytes = OWN.to_vec();
    bytes[4..8].copy_from_slice(&1_u32.to_le_bytes()); // Hardware ignores RIFF size.
    m.load(BUFFER, &bytes).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x7a20_e7af,
        &[BUFFER, bytes.len() as u32],
    );
    assert_eq!(id, 2);
    for (nid, expected) in [
        (0x3166_8baa, 2),
        (0xb3b5_d042, 2),
        (0xd6a5_f2f7, 1024),
        (0x36fa_abfb, 955),
        (0xa554_a158, 132),
        (0xe23e_3a35, 0),
    ] {
        assert_eq!(call(&mut k, &mut c, &mut m, nid, &[id, META]), 0);
        assert_eq!(m.read_u32(META).unwrap(), expected);
    }
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0xa2bb_a8be,
            &[id, META, META + 4, META + 8]
        ),
        0
    );
    assert_eq!(m.read_u32(META).unwrap(), 31674);
    assert_eq!(m.read_u32(META + 4).unwrap(), u32::MAX);
    assert_eq!(m.read_u32(META + 8).unwrap(), u32::MAX);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x8681_20b5, &[id, 0]),
        0x8063_0021
    );
    for nid in [
        0x231f_c6b7,
        0x5622_b7c1,
        0xf683_7a1a,
        0x1575_d64b,
    ] {
        assert!(!Kernel::supports(&Import {
            library: "sceAtrac3plus".into(),
            nid,
            stub: 0
        }));
    }
}

#[test]
fn invalid_output_faults_do_not_consume_codec_packets_and_bad_ids_win() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    m.load(BUFFER, OWN).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x7a20_e7af,
        &[BUFFER, OWN.len() as u32],
    );
    let consumed = packets.borrow().len();
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM + 1), 0x8063_0014);
    assert_eq!(packets.borrow().len(), consumed);
    c.r[4..8].copy_from_slice(&[id, 0x09ff_fffe, META, META + 4]);
    c.r[8] = META + 8;
    m.write_u32(c.r[29] + 16, 0xdead_bee1).unwrap();
    let import = Import {
        library: "sceAtrac3plus".into(),
        nid: 0x6a8c_3cd5,
        stub: 0x0880_1000,
    };
    assert!(matches!(
        k.invoke(&import, &mut c, &mut m),
        Err(psp::kernel::KernelError::Atrac(
            psp::atrac::AtracError::Memory(_)
        ))
    ));
    assert_eq!(packets.borrow().len(), consumed);
    assert_eq!(decode(&mut k, &mut c, &mut m, 999, 1), 0x8063_0005);
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
    assert_eq!(m.read_u32(META).unwrap(), 955);
}

#[test]
fn format_and_slot_error_precedence_matches_firmware_entry_order() {
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    let plus = call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1000]);
    let at3 = call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]);
    let mut bytes = OWN.to_vec();
    bytes[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
    m.load(BUFFER, &bytes).unwrap();
    // Parser recognizes the codec before SetBuffer validates fact sample count.
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x0e2a_73ab,
            &[plus, BUFFER, bytes.len() as u32]
        ),
        0x8063_0007
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x0e2a_73ab,
            &[at3, BUFFER, bytes.len() as u32]
        ),
        0x8063_0008
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x3f6e_26b5, &[at3, 0, 12, 1]),
        0x8063_0013
    );
    assert_eq!(call(&mut k, &mut c, &mut m, 0x780f_88d1, &[0x1001]), 3);
    // AndGetID allocates after format parsing, before validating fact against data.
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x7a20_e7af,
            &[BUFFER, bytes.len() as u32]
        ),
        0x8063_0003
    );
    m.fill(BUFFER, 12, 0).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x7a20_e7af, &[BUFFER, 12]),
        0x8063_0006
    );
}

#[test]
fn enormous_odd_chunk_lengths_are_checked_without_arm32_usize_overflow() {
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    let mut bytes = OWN.to_vec();
    bytes[72..76].copy_from_slice(&u32::MAX.to_le_bytes());
    m.load(BUFFER, &bytes).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x7a20_e7af,
            &[BUFFER, bytes.len() as u32]
        ),
        0x8063_0008
    );
    bytes = OWN.to_vec();
    bytes[8..12].copy_from_slice(b"JUNK");
    bytes[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    m.load(BUFFER, &bytes).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x7a20_e7af,
            &[BUFFER, bytes.len() as u32]
        ),
        0x8063_0008
    );
}

#[test]
fn pcm_result_overlap_is_rejected_through_every_ram_alias_before_consumption() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    m.load(BUFFER, OWN).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x7a20_e7af,
        &[BUFFER, OWN.len() as u32],
    );
    let before = packets.borrow().len();
    let bytes = 955 * 4;
    let import = Import {
        library: "sceAtrac3plus".into(),
        nid: 0x6a8c_3cd5,
        stub: 0x0880_1000,
    };
    for pcm_offset in [0, 2] {
        for pcm_alias in [0, 0x4000_0000, 0x8000_0000, 0xc000_0000] {
            for result_alias in [0, 0x4000_0000, 0x8000_0000, 0xc000_0000] {
                for result in 0..3 {
                    for offset in [0, 4, bytes as u32 - 4] {
                        m.fill(PCM, bytes + 2, 0xa5).unwrap();
                        m.fill(META, 12, 0x5a).unwrap();
                        let mut outputs = [META, META + 4, META + 8];
                        outputs[result] = (PCM + offset) | result_alias;
                        c.r[4..9].copy_from_slice(&[
                            id,
                            (PCM + pcm_offset) | pcm_alias,
                            outputs[0],
                            outputs[1],
                            outputs[2],
                        ]);
                        m.write_u32(c.r[29] + 16, 0xdead_bee1).unwrap();
                        assert!(matches!(
                            k.invoke(&import, &mut c, &mut m),
                            Err(psp::kernel::KernelError::Atrac(
                                psp::atrac::AtracError::Unsupported(
                                    "PCM and result-pointer aliasing"
                                )
                            ))
                        ));
                        assert_eq!(packets.borrow().len(), before);
                        assert!(
                            m.read_copy(PCM, bytes + 2)
                                .unwrap()
                                .iter()
                                .all(|&b| b == 0xa5)
                        );
                        assert_eq!(m.read(META, 12).unwrap(), [0x5a; 12]);
                    }
                }
            }
        }
    }
    // Distinct physical memory remains legal even when both ends use aliases.
    c.r[4..9].copy_from_slice(&[
        id,
        (PCM + 2) | 0x8000_0000,
        META | 0x4000_0000,
        (META + 4) | 0xc000_0000,
        (META + 8) | 0x8000_0000,
    ]);
    k.invoke(&import, &mut c, &mut m).unwrap();
    assert_eq!(c.r[2], 0);
    assert_eq!(m.read_u16(PCM + 2).unwrap(), 11);
    assert_eq!(m.read_u16(PCM + 4).unwrap(), 11);
    assert_eq!(m.read_u32(META).unwrap(), 955);
    assert_eq!(packets.borrow().len(), before + 1);
}

#[test]
fn pcm_overlap_uses_translated_vram_backing_and_leaves_valid_vram_output_usable() {
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    m.load(BUFFER, OWN).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        0x7a20_e7af,
        &[BUFFER, OWN.len() as u32],
    );
    let import = Import {
        library: "sceAtrac3plus".into(),
        nid: 0x6a8c_3cd5,
        stub: 0x0880_1000,
    };
    let before = packets.borrow().len();
    // View2 is a direct mirror; view1 translates offset0x2040 to physical0
    // with the existing default 1024-byte EDRAM translation width.
    for result in [0x0440_0000, 0x0420_2040] {
        m.fill(0x0400_0000, 955 * 4, 0xa5).unwrap();
        c.r[4..9].copy_from_slice(&[id, 0x0400_0000, result, META + 4, META + 8]);
        assert!(matches!(
            k.invoke(&import, &mut c, &mut m),
            Err(psp::kernel::KernelError::Atrac(
                psp::atrac::AtracError::Unsupported("PCM and result-pointer aliasing")
            ))
        ));
        assert_eq!(packets.borrow().len(), before);
        assert!(
            m.read_copy(0x0400_0000, 955 * 4)
                .unwrap()
                .iter()
                .all(|&b| b == 0xa5)
        );
    }
    assert_eq!(decode(&mut k, &mut c, &mut m, id, 0x0420_0000), 0);
    assert_eq!(m.read_u16(0x0420_0000).unwrap(), 11);
    assert_eq!(packets.borrow().len(), before + 1);
}

#[test]
fn next_decode_position_tracks_file_progress_across_ring_wraps_and_need_data() {
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    m.load(BUFFER, &OWN[..4096]).unwrap();
    let id = call(&mut k, &mut c, &mut m, 0x0fae_370e, &[BUFFER, 4096, 4096]);
    let mut position = 0;
    let mut refills = 0;
    for _ in 0..128 {
        assert_eq!(call(&mut k, &mut c, &mut m, 0xe23e_3a35, &[id, META]), 0);
        assert_eq!(m.read_u32(META).unwrap(), position);
        let result = decode(&mut k, &mut c, &mut m, id, PCM);
        if result == 0x8063_0023 {
            assert_eq!(
                call(
                    &mut k,
                    &mut c,
                    &mut m,
                    0x5d26_8707,
                    &[id, META, META + 4, META + 8]
                ),
                0
            );
            let pointer = m.read_u32(META).unwrap();
            let bytes = m.read_u32(META + 4).unwrap() as usize;
            let file = m.read_u32(META + 8).unwrap() as usize;
            assert!(bytes > 0);
            m.load(pointer, &OWN[file..file + bytes]).unwrap();
            assert_eq!(
                call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, bytes as u32]),
                0
            );
            refills += 1;
        } else {
            assert_eq!(result, 0);
            position += m.read_u32(META).unwrap();
            if m.read_u32(META + 4).unwrap() != 0 {
                break;
            }
        }
    }
    assert_eq!(position, 31675);
    assert!(refills >= 2);
    m.write_u32(META, 0xdead_beef).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0xe23e_3a35, &[id, META]),
        0x8063_0024
    );
    assert_eq!(m.read_u32(META).unwrap(), 0xdead_beef);
}

/// OWN with a `smpl` chunk before `data` looping file samples 1024 + start ..= 1024 + end (OWN's first
/// sample offset is one frame).
fn looped(start: u32, end: u32) -> Vec<u8> {
    let mut at = 12;
    while &OWN[at..at + 4] != b"data" {
        at += 8 + u32::from_le_bytes(OWN[at + 4..at + 8].try_into().unwrap()) as usize;
    }
    let mut chunk = b"smpl".to_vec();
    chunk.extend(60_u32.to_le_bytes());
    let mut body = [0_u32; 15];
    body[7] = 1;
    body[11] = 1024 + start;
    body[12] = 1024 + end;
    chunk.extend(body.iter().flat_map(|word| word.to_le_bytes()));
    [&OWN[..at], &chunk, &OWN[at..]].concat()
}

#[test]
fn set_loop_num_replays_the_loop_then_ends_and_infinite_loops_never_end() {
    for (loops, passes) in [(1_i32, 2_u32), (2, 3)] {
        let (mut k, mut c, mut m) = runtime();
        attach_mock(&mut k);
        let bytes = looped(2000, 5000);
        m.load(BUFFER, &bytes).unwrap();
        let id = call(&mut k, &mut c, &mut m, 0x7a20_e7af, &[BUFFER, bytes.len() as u32]);
        assert_eq!(id, 2);
        assert_eq!(call(&mut k, &mut c, &mut m, 0xa2bb_a8be, &[id, META, META + 4, META + 8]), 0);
        assert_eq!((m.read_u32(META + 4).unwrap(), m.read_u32(META + 8).unwrap()), (2000, 5000));
        assert_eq!(call(&mut k, &mut c, &mut m, 0x8681_20b5, &[id, loops as u32]), 0);
        let (mut samples, mut calls, mut wrapped) = (0, 0, false);
        loop {
            let before = call(&mut k, &mut c, &mut m, 0xe23e_3a35, &[id, META + 12]);
            let position = m.read_u32(META + 12).unwrap();
            assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
            samples += m.read_u32(META).unwrap();
            calls += 1;
            assert!(calls < 100);
            if before == 0 && position + m.read_u32(META).unwrap() == 5001 && !wrapped {
                // The pass that reaches the loop's end stops on its last sample, and the next starts at its
                // first: block 3 holds sample 2000 (1024 + 69 + 2000 = 3093), so the mock answers 3 + 10.
                assert_eq!(call(&mut k, &mut c, &mut m, 0xe23e_3a35, &[id, META + 12]), 0);
                assert_eq!(m.read_u32(META + 12).unwrap(), 2000);
                assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
                assert_eq!(m.read_u32(META).unwrap(), 1024 - 21);
                assert_eq!(m.read_u16(PCM).unwrap(), 13);
                samples += 1024 - 21;
                wrapped = true;
            } else if m.read_u32(META).unwrap() != 0 && position < 2000 {
                wrapped = false;
            }
            if m.read_u32(META + 4).unwrap() != 0 {
                break;
            }
        }
        assert_eq!(samples, 31675 + (passes - 1) * 3001, "{loops} loops");
        assert_eq!(call(&mut k, &mut c, &mut m, 0xfaa4_f89b, &[id, META, META + 4]), 0);
        assert_eq!(m.read_u32(META).unwrap(), 0);
    }
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    let bytes = looped(2000, 5000);
    m.load(BUFFER, &bytes).unwrap();
    let id = call(&mut k, &mut c, &mut m, 0x7a20_e7af, &[BUFFER, bytes.len() as u32]);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x8681_20b5, &[id, u32::MAX]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0xeca3_2a99, &[id]), 0, "resident data needs no second buffer");
    assert_eq!(call(&mut k, &mut c, &mut m, 0xeca3_2a99, &[5]), 0x8063_0005, "an ID not allocated");
    let mut samples = 0;
    for _ in 0..200 {
        assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
        assert_eq!(m.read_u32(META + 4).unwrap(), 0);
        samples += m.read_u32(META).unwrap();
    }
    assert!(samples > 31675 * 4);
}

#[test]
fn a_streamed_loop_to_the_files_end_refills_from_the_loops_start_and_decodes_it_again() {
    // The loop runs from play sample 2000 to the last one (31674), so it needs no second buffer.
    let bytes = looped(2000, 31674);
    let data_offset = bytes.len() as u32 - (OWN.len() as u32 - 76);
    for (loops, passes) in [(1_i32, 2_u32), (-1, 0)] {
        let (mut k, mut c, mut m) = runtime();
        let packets = attach_mock(&mut k);
        let (capacity, initial) = (4096, 2048);
        m.load(BUFFER, &bytes[..initial]).unwrap();
        let id = call(&mut k, &mut c, &mut m, 0x0fae_370e, &[BUFFER, initial as u32, capacity]);
        assert_eq!(id, 2);
        assert_eq!(call(&mut k, &mut c, &mut m, 0x8681_20b5, &[id, loops as u32]), 0);
        assert_eq!(call(&mut k, &mut c, &mut m, 0xeca3_2a99, &[id]), 0);
        let (mut total, mut wrapped_at) = (0, None);
        for _ in 0..400 {
            let status = decode(&mut k, &mut c, &mut m, id, PCM);
            if status == 0x8063_0023 {
                assert_eq!(call(&mut k, &mut c, &mut m, 0x5d26_8707, &[id, META, META + 4, META + 8]), 0);
                let (pointer, available, offset) =
                    (m.read_u32(META).unwrap(), m.read_u32(META + 4).unwrap(), m.read_u32(META + 8).unwrap());
                assert!(available > 0 && offset as usize + available as usize <= bytes.len());
                m.load(pointer, &bytes[offset as usize..(offset + available) as usize]).unwrap();
                assert_eq!(call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, available]), 0);
                continue;
            }
            assert_eq!(status, 0);
            let samples = m.read_u32(META).unwrap();
            if wrapped_at.is_none() && total + samples == 31675 {
                wrapped_at = Some(packets.borrow().len());
            } else if wrapped_at.is_some_and(|at| packets.borrow().len() == at + 3) && total < 31675 + 1003 {
                // The loop's first block is block 3 (1024 + 69 + 2000 = 3093), after blocks 1 and 2 of history,
                // all loaded again from the file.
                assert_eq!(m.read_u16(PCM).unwrap(), 13);
                assert_eq!(samples, 1024 - 21);
            }
            total += samples;
            if m.read_u32(META + 4).unwrap() != 0 {
                break;
            }
        }
        let at = wrapped_at.expect("the loop came round");
        let block = |n: u32| bytes[(data_offset + n * 384) as usize..(data_offset + (n + 1) * 384) as usize].to_vec();
        assert_eq!(packets.borrow()[at..at + 3], [block(1), block(2), block(3)]);
        if passes == 0 {
            assert!(total > 31675 + 2 * 29675, "a loop for ever never ends");
        } else {
            assert_eq!(total, 31675 + (passes - 1) * 29675, "{loops} loop");
        }
    }
}

#[test]
fn a_streamed_loop_with_data_after_it_plays_its_passes_from_the_ring_then_the_rest_from_the_second_buffer() {
    // The loop ends at play sample 5000, in block 5 (1024 + 69 + 5000 = 6093), and blocks 6 to 31 follow it:
    // firmware's loop with a trailer, which the ring holds only up to the loop's end.
    let bytes = looped(2000, 5000);
    let data_offset = bytes.len() as u32 - (OWN.len() as u32 - 76);
    let loop_end = data_offset + 6 * 384;
    let trailer = 26 * 384;
    let block = |n: u32| bytes[(data_offset + n * 384) as usize..(data_offset + (n + 1) * 384) as usize].to_vec();
    let second = 0x0884_0000;
    for (initial, second_size, loops) in [(2048, trailer, 1_i32), (3072, trailer, 0), (2048, 3 * 384 + 100, 1)] {
        let (mut k, mut c, mut m) = runtime();
        let packets = attach_mock(&mut k);
        let capacity = 4096;
        m.load(BUFFER, &bytes[..initial]).unwrap();
        let id = call(&mut k, &mut c, &mut m, 0x0fae_370e, &[BUFFER, initial as u32, capacity]);
        assert_eq!(id, 2);
        assert_eq!(call(&mut k, &mut c, &mut m, 0xeca3_2a99, &[id]), 1, "a second buffer is needed");
        assert_eq!(call(&mut k, &mut c, &mut m, 0x83e8_5ea0, &[id, META, META + 4]), 0);
        assert_eq!((m.read_u32(META).unwrap(), m.read_u32(META + 4).unwrap()), (loop_end, trailer));
        assert_eq!(call(&mut k, &mut c, &mut m, 0x83bf_7afd, &[id, second, 2 * 384]), 0x8063_0011, "too small");
        let start = loop_end as usize;
        m.load(second, &bytes[start..start + second_size as usize]).unwrap();
        assert_eq!(call(&mut k, &mut c, &mut m, 0x83bf_7afd, &[id, second, second_size]), 0);
        assert_eq!(call(&mut k, &mut c, &mut m, 0x8681_20b5, &[id, loops as u32]), 0);
        let (mut total, mut on_memory) = (0, false);
        let mut loads = Vec::new();
        for _ in 0..400 {
            let status = decode(&mut k, &mut c, &mut m, id, PCM);
            if status == 0x8063_0023 {
                assert_eq!(call(&mut k, &mut c, &mut m, 0x5d26_8707, &[id, META, META + 4, META + 8]), 0);
                let (pointer, available, offset) =
                    (m.read_u32(META).unwrap(), m.read_u32(META + 4).unwrap(), m.read_u32(META + 8).unwrap());
                assert!(available > 0 && offset as usize + available as usize <= bytes.len());
                m.load(pointer, &bytes[offset as usize..(offset + available) as usize]).unwrap();
                assert_eq!(call(&mut k, &mut c, &mut m, 0x7db3_1251, &[id, available]), 0);
                loads.push((offset, available));
                continue;
            }
            assert_eq!(status, 0);
            total += m.read_u32(META).unwrap();
            if packets.borrow().len() == 7 + 5 * loops as usize && second_size == trailer {
                // The first block after the loop came from the second buffer, which holds all the rest.
                assert_eq!(call(&mut k, &mut c, &mut m, 0x9ae8_49a7, &[id, META + 12]), 0);
                assert_eq!(m.read_u32(META + 12).unwrap() as i32, -2);
                on_memory = true;
            }
            if m.read_u32(META + 4).unwrap() != 0 {
                break;
            }
        }
        assert_eq!(total, 31675 + loops as u32 * 3001, "{loops} loop");
        assert_eq!(on_memory, second_size == trailer);
        // Block 0 primes; each pass after the first takes blocks 1 and 2 of history before the loop's first
        // block (3); the last pass goes on past the loop's end into the trailer.
        let mut expected: Vec<_> = (0..6).collect();
        for _ in 0..loops {
            expected.extend(1..6);
        }
        expected.extend(6..32);
        let expected: Vec<_> = expected.into_iter().map(block).collect();
        assert!(*packets.borrow() == expected, "{initial} {second_size} {loops}");
        // Before the trailer the ring loads only the file up to the loop's end; what the second buffer does
        // not hold is loaded after it.
        let resumed = loop_end + second_size;
        for &(offset, available) in &loads {
            assert!(offset + available <= loop_end || offset >= resumed, "{offset:#x}+{available:#x}");
        }
        assert_eq!(loads.iter().any(|&(offset, _)| offset == resumed), second_size != trailer);
    }
}

/// GetBufferInfoForResetting's first buffer: (pointer, writable, minimum, file offset).
fn reset_info(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32, sample: u32) -> (u32, u32, u32, u32) {
    assert_eq!(call(k, c, m, 0xca3c_a3d2, &[id, sample, META + 0x40]), 0);
    let word = |n: u32| m.read_u32(META + 0x40 + n * 4).unwrap();
    assert_eq!((word(5), word(6), word(7)), (0, 0, 0), "the second buffer is never written for a reset");
    (word(0), word(1), word(2), word(3))
}

/// Decodes to the end, loading what GetStreamDataInfo asks for: the samples decoded.
fn play_out(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32, bytes: &[u8]) -> u32 {
    let mut total = 0;
    for _ in 0..400 {
        let status = decode(k, c, m, id, PCM);
        if status == 0x8063_0023 {
            assert_eq!(call(k, c, m, 0x5d26_8707, &[id, META, META + 4, META + 8]), 0);
            let (pointer, available, offset) =
                (m.read_u32(META).unwrap(), m.read_u32(META + 4).unwrap(), m.read_u32(META + 8).unwrap());
            assert!(available > 0);
            m.load(pointer, &bytes[offset as usize..(offset + available) as usize]).unwrap();
            assert_eq!(call(k, c, m, 0x7db3_1251, &[id, available]), 0);
            continue;
        }
        assert_eq!(status, 0);
        total += m.read_u32(META).unwrap();
        if m.read_u32(META + 4).unwrap() != 0 {
            return total;
        }
    }
    panic!("no end");
}

#[test]
fn a_streamed_reset_takes_the_data_the_game_writes_at_the_buffers_start_and_rejects_too_little() {
    let block = 384;
    let data_offset = 76;
    let (mut k, mut c, mut m) = runtime();
    let packets = attach_mock(&mut k);
    m.load(BUFFER, &OWN[..2048]).unwrap();
    let id = call(&mut k, &mut c, &mut m, 0x0fae_370e, &[BUFFER, 2048, 4096]);
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
    // Sample 10000 is in block 10 (1024 + 69 + 10000 = 11093) with one block of history before it.
    let (pointer, writable, minimum, offset) = reset_info(&mut k, &mut c, &mut m, id, 10000);
    assert_eq!((pointer, writable, minimum, offset), (BUFFER, 10 * block, 2 * block, data_offset + 9 * block));
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 10000, 0, 0]), 0x8063_0016, "nothing written");
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 10000, writable + 1, 0]), 0x8063_0016);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 10000, minimum, 1]), 0x8063_0017);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 40000, minimum, 0]), 0x8063_0015);
    m.load(BUFFER, &OWN[offset as usize..(offset + writable) as usize]).unwrap();
    let before = packets.borrow().len();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 10000, writable, 0]), 0);
    assert_eq!(packets.borrow().len(), before + 1, "the history block is decoded at once");
    assert_eq!(call(&mut k, &mut c, &mut m, 0xe23e_3a35, &[id, META]), 0);
    assert_eq!(m.read_u32(META).unwrap(), 10000);
    assert_eq!(decode(&mut k, &mut c, &mut m, id, PCM), 0);
    assert_eq!((m.read_u32(META).unwrap(), m.read_u16(PCM).unwrap()), (1024 - 853, 20), "block 10's tail");
    let total = 171 + play_out(&mut k, &mut c, &mut m, id, OWN);
    assert_eq!(total, 31675 - 10000);
    let block_at = |n: u32| OWN[(data_offset + n * block) as usize..(data_offset + (n + 1) * block) as usize].to_vec();
    let expected: Vec<_> = (9..32).map(block_at).collect();
    assert!(packets.borrow()[before..] == expected[..]);

    // A halfway buffer asks for the rest of the file after what it holds, at least up to the seek's block.
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    m.load(BUFFER, &OWN[..2048]).unwrap();
    let id = call(&mut k, &mut c, &mut m, 0x0fae_370e, &[BUFFER, 2048, OWN.len() as u32]);
    let (pointer, writable, minimum, offset) = reset_info(&mut k, &mut c, &mut m, id, 20000);
    let needed = data_offset + 21 * block;
    assert_eq!((pointer, writable, minimum, offset), (BUFFER + 2048, OWN.len() as u32 - 2048, needed - 2048, 2048));
    m.load(BUFFER + 2048, &OWN[2048..]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 20000, writable, 0]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x9ae8_49a7, &[id, META + 12]), 0);
    assert_eq!(m.read_u32(META + 12).unwrap() as i32, -1, "all of it is loaded now");
    assert_eq!(play_out(&mut k, &mut c, &mut m, id, OWN), 31675 - 20000);

    // A loop with a trailer: a reset needs the second buffer, and loads no further than the loop's end.
    let bytes = looped(2000, 5000);
    let data_offset = bytes.len() as u32 - (OWN.len() as u32 - 76);
    let (mut k, mut c, mut m) = runtime();
    attach_mock(&mut k);
    m.load(BUFFER, &bytes[..2048]).unwrap();
    let id = call(&mut k, &mut c, &mut m, 0x0fae_370e, &[BUFFER, 2048, 4096]);
    assert_eq!(call(&mut k, &mut c, &mut m, 0xca3c_a3d2, &[id, 0, META + 0x40]), 0x8063_0012);
    let trailer = 26 * block;
    let second = 0x0884_0000;
    let loop_end = (data_offset + 6 * block) as usize;
    m.load(second, &bytes[loop_end..loop_end + trailer as usize]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x83bf_7afd, &[id, second, trailer]), 0);
    let (pointer, writable, minimum, offset) = reset_info(&mut k, &mut c, &mut m, id, 0);
    assert_eq!((pointer, writable, minimum, offset), (BUFFER, 6 * block, 2 * block, data_offset));
    m.load(BUFFER, &bytes[offset as usize..(offset + writable) as usize]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x644e_5607, &[id, 0, writable, 0]), 0);
    assert_eq!(play_out(&mut k, &mut c, &mut m, id, &bytes), 31675);
}
