use super::*;

struct Bytes(Vec<u8>);

impl MsuReader for Bytes {
    fn byte_len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, out: &mut [u8]) -> bool {
        let start = offset as usize;
        out.copy_from_slice(&self.0[start..start + out.len()]);
        true
    }
}

// A synthetic 4 GiB image allows testing every address byte on 32-bit hosts.
struct Media;
impl MsuReader for Media {
    fn byte_len(&self) -> u64 {
        1 << 32
    }

    fn read_at(&self, offset: u64, out: &mut [u8]) -> bool {
        assert!(out.len() <= 16 * 1024);
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = ((offset + i as u64) as u32)
                .to_le_bytes()
                .iter()
                .fold(0, |a, b| a ^ b);
        }
        true
    }
}

impl MsuMedia for Media {
    fn data(&self) -> &dyn MsuReader {
        self
    }

    fn track(&self, number: u16) -> Option<Arc<dyn MsuReader>> {
        let mut bytes = b"MSU1".to_vec();
        let (frames, point): (usize, u32) = match number {
            1 => (5000, 0),
            2 => (4, 2),
            3 => (1, 1),
            4 => (0, 0),
            5 => return Some(Arc::new(Bytes(vec![0; 20]))),
            6 => return Some(Arc::new(Bytes(b"MSU1abcdefghi".to_vec()))),
            0x1212 => (1, 0),
            _ => return None,
        };
        bytes.extend(point.to_le_bytes());
        for i in 0..frames {
            let n = 320 * (i as i16 % 99 + 1);
            bytes.extend(n.to_le_bytes());
            bytes.extend((-n).to_le_bytes());
        }
        Some(Arc::new(Bytes(bytes)))
    }
}

fn select(msu: &mut Msu1, number: u16) {
    msu.write(0x2004, number as u8);
    msu.write(0x2005, (number >> 8) as u8);
}

fn playing(number: u16) -> Msu1 {
    let mut m = Msu1::new(Media);
    select(&mut m, number);
    m.write(0x2006, 255);
    m.write(0x2007, 1);
    m
}

#[test]
fn seek_commits_on_high_byte_and_read_position_is_independent() {
    let mut m = Msu1::new(Media);
    for (port, v) in [(0x2000, 0xfe), (0x2001, 0xff), (0x2002, 0xff)] {
        m.write(port, v);
    }
    assert_eq!(m.read(0x2001), 0);
    assert_eq!(m.read(0x2001), 1);
    m.write(0x2003, 0xff);
    assert_eq!(m.peek(0x2001), 1);
    for expected in [1, 0, 0, 1] {
        assert_eq!(m.read(0x2001), expected);
    }
    m.write(0x2003, 0x12);
    assert_eq!(m.read(0x2001), 0xec);
}

#[test]
fn invalid_pcm_and_missing_tracks_signal_error_until_a_valid_selection() {
    let mut m = playing(1);
    for n in [4, 5, 6, 99] {
        select(&mut m, n);
        m.write(0x2007, 3);
        assert_eq!(m.read(0x2000), 0x0a);
        let mut pcm = [3, 4];
        m.mix(&mut pcm);
        assert_eq!(pcm, [3, 4]);
    }
    m.write(0x2004, 0x12);
    assert_eq!(m.read(0x2000), 0x0a);
    m.write(0x2005, 0x12);
    assert_eq!(m.read(0x2000), 2);
    m.write(0x2007, 1);
    assert_eq!(m.read(0x2000), 0x12);
    let mut pcm = [0; 4];
    m.mix(&mut pcm);
    assert_eq!(pcm, [320, -320, 0, 0]);
    assert_eq!(m.read(0x2000), 2);
}

#[test]
fn interpolation_preserves_rate_across_windows_and_volume_saturates() {
    let mut m = playing(1);
    let mut pcm = [0; 8];
    m.mix(&mut pcm);
    assert_eq!(pcm, [320, -320, 761, -761, 1202, -1202, 1643, -1643]);
    m.mix(&mut vec![0; 2 * (3200 - 4)]);
    assert_eq!(m.regs.position.frame, 4410);
    assert_eq!(m.regs.position.phase, 0);
    m.write(0x2006, 0);
    let mut pair = [100, 200];
    m.mix(&mut pair);
    assert_eq!(pair, [100, 200]);
    assert_eq!(m.regs.position.frame, 4411);
    m.write(0x2006, 128);
    let mut pair = [32400, -32400];
    m.mix(&mut pair);
    assert_eq!(pair, [32767, -32768]);
}

#[test]
fn loop_uses_sample_index_and_handles_single_sample_and_invalid_loop_point() {
    let mut m = playing(2);
    m.write(0x2007, 3);
    let mut pcm = [0; 10];
    m.mix(&mut pcm);
    assert_eq!(
        pcm,
        [320, -320, 761, -761, 1202, -1202, 1003, -1003, 1116, -1116]
    );
    assert_eq!(m.read(0x2000), 0x32);
    select(&mut m, 3);
    m.write(0x2007, 3);
    m.mix(&mut [0; 6400]);
    let mut pcm = [0; 2];
    m.mix(&mut pcm);
    assert_eq!(pcm, [320, -320]);
}

#[test]
fn bookmark_survives_track_change_and_snapshot_then_is_consumed_once() {
    let mut m = playing(1);
    m.mix(&mut [0; 14]);
    let mut expected = [0; 18];
    m.clone().mix(&mut expected);
    m.write(0x2007, 4);
    select(&mut m, 2);
    m.write(0x2007, 1);
    m.mix(&mut [0; 6]);
    m.write(0x2004, 1);
    let mut state = vec![];
    m.save(&mut state);
    let mut copy = Msu1::new(Media);
    copy.load(&mut state.as_slice()).unwrap();
    copy.write(0x2005, 0);
    copy.write(0x2007, 1);
    let mut actual = [0; 18];
    copy.mix(&mut actual);
    assert_eq!(actual, expected);
    select(&mut copy, 1);
    copy.write(0x2007, 1);
    let mut first = [0; 2];
    copy.mix(&mut first);
    assert_eq!(first, [320, -320]);
}

#[test]
fn corrupt_phase_position_or_media_shape_is_refused() {
    for case in 0..4 {
        let mut m = playing(1);
        match case {
            0 => m.regs.position.phase = PHASES,
            1 => m.regs.position.frame = 5000,
            2 => m.regs.selected = Some(2),
            _ => m.regs.selected = Some(99),
        }
        let mut state = vec![];
        m.save(&mut state);
        assert_eq!(Msu1::new(Media).load(&mut state.as_slice()), Err(BadState));
    }
}
