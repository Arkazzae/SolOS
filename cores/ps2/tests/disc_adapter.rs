use ps2::disc_fs::{Disc, DiscError};
use ps2::host::runtime_disc::SectorInput;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

const BLOCK: usize = 2048;

#[derive(Default)]
struct State {
    seeks: Vec<SeekFrom>,
    reads: Vec<(u64, usize, usize)>,
    max_read: Option<usize>,
    visible_length: Option<usize>,
    fail_read_at: Option<u64>,
    fail_seek_to: Option<u64>,
}

struct Input {
    bytes: Cursor<Vec<u8>>,
    state: Arc<Mutex<State>>,
}

impl Input {
    fn new(bytes: Vec<u8>, position: u64) -> (Self, Arc<Mutex<State>>) {
        let state = Arc::new(Mutex::new(State::default()));
        let mut bytes = Cursor::new(bytes);
        bytes.set_position(position);
        (
            Self {
                bytes,
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let position = self.bytes.position();
        let mut state = self.state.lock().unwrap();
        if state.fail_read_at.is_some_and(|at| position >= at) {
            state.reads.push((position, out.len(), 0));
            return Err(io::Error::other("injected sector read failure"));
        }
        let length = state
            .visible_length
            .unwrap_or(self.bytes.get_ref().len())
            .min(self.bytes.get_ref().len());
        let available = u64::try_from(length)
            .unwrap()
            .saturating_sub(position)
            .min(usize::MAX as u64) as usize;
        let before_error = state
            .fail_read_at
            .map(|at| at.saturating_sub(position).min(usize::MAX as u64) as usize)
            .unwrap_or(usize::MAX);
        let limit = out
            .len()
            .min(available)
            .min(state.max_read.unwrap_or(usize::MAX))
            .min(before_error);
        let read = self.bytes.read(&mut out[..limit])?;
        state.reads.push((position, out.len(), read));
        Ok(read)
    }
}

impl Seek for Input {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let mut state = self.state.lock().unwrap();
        state.seeks.push(from);
        if matches!(from, SeekFrom::Start(offset) if state.fail_seek_to == Some(offset)) {
            return Err(io::Error::other("injected sector seek failure"));
        }
        self.bytes.seek(from)
    }
}

fn image() -> Vec<u8> {
    (0..3 * BLOCK)
        .map(|index| ((index / BLOCK) * 53 + index % 251) as u8)
        .collect()
}

#[test]
fn capacity_probe_preserves_position_and_random_reads_fetch_only_the_selected_sector() {
    let bytes = image();
    let (input, state) = Input::new(bytes.clone(), 37);
    let mut disc = SectorInput::new(input).unwrap();
    assert_eq!(disc.sector_count(), Some(3));
    {
        let state = state.lock().unwrap();
        assert!(state.reads.is_empty());
        assert_eq!(
            state.seeks,
            [SeekFrom::Current(0), SeekFrom::End(0), SeekFrom::Start(37)]
        );
    }
    let mut output = [0; BLOCK];
    for lba in [2, 0, 1] {
        disc.read_sector(lba, &mut output).unwrap();
        let start = lba as usize * BLOCK;
        assert_eq!(&output, &bytes[start..start + BLOCK]);
    }
    let state = state.lock().unwrap();
    assert_eq!(
        state.reads,
        [
            (4096, BLOCK, BLOCK),
            (0, BLOCK, BLOCK),
            (2048, BLOCK, BLOCK)
        ]
    );
    assert_eq!(
        &state.seeks[3..],
        [
            SeekFrom::Start(4096),
            SeekFrom::Start(0),
            SeekFrom::Start(2048)
        ]
    );
}

#[test]
fn invalid_lba_neither_moves_the_source_nor_changes_the_output() {
    let (input, state) = Input::new(image(), 0);
    let mut disc = SectorInput::new(input).unwrap();
    let mut output = [0xa5; BLOCK];
    let before = state.lock().unwrap().seeks.len();
    for lba in [3, u32::MAX] {
        assert!(matches!(
            disc.read_sector(lba, &mut output),
            Err(DiscError::Invalid(_))
        ));
        assert_eq!(output, [0xa5; BLOCK]);
    }
    let state = state.lock().unwrap();
    assert_eq!(state.seeks.len(), before);
    assert!(state.reads.is_empty());
}

#[test]
fn empty_and_partial_sector_images_are_rejected_without_payload_reads() {
    for length in [0, 1, BLOCK - 1, BLOCK + 1] {
        let (input, state) = Input::new(vec![0; length], 17);
        assert!(matches!(
            SectorInput::new(input),
            Err(DiscError::Invalid(_))
        ));
        let state = state.lock().unwrap();
        assert!(state.reads.is_empty());
        assert_eq!(state.seeks.last(), Some(&SeekFrom::Start(17)));
    }
}

#[test]
fn short_backend_reads_are_completed_without_crossing_sector_boundaries() {
    let bytes = image();
    let (input, state) = Input::new(bytes.clone(), 0);
    state.lock().unwrap().max_read = Some(37);
    let mut disc = SectorInput::new(input).unwrap();
    let mut output = [0; BLOCK];
    disc.read_sector(1, &mut output).unwrap();
    assert_eq!(&output, &bytes[BLOCK..2 * BLOCK]);
    let state = state.lock().unwrap();
    assert_eq!(
        state.reads.iter().map(|entry| entry.2).sum::<usize>(),
        BLOCK
    );
    assert!(state.reads.len() > 1);
    for &(position, requested, read) in &state.reads {
        assert!(position >= BLOCK as u64);
        assert!(position + requested as u64 <= (2 * BLOCK) as u64);
        assert!(read <= 37);
    }
}

#[test]
fn partial_read_failure_and_later_truncation_keep_the_callers_sector_intact() {
    let (input, state) = Input::new(image(), 0);
    let mut disc = SectorInput::new(input).unwrap();
    state.lock().unwrap().fail_read_at = Some((BLOCK + 13) as u64);
    let mut output = [0xa5; BLOCK];
    let error = disc.read_sector(1, &mut output).unwrap_err();
    assert!(
        matches!(error, DiscError::Backend(ref message) if message.contains("injected sector read failure"))
    );
    assert_eq!(output, [0xa5; BLOCK]);
    {
        let mut state = state.lock().unwrap();
        state.fail_read_at = None;
        state.visible_length = Some(BLOCK + 100);
    }
    assert!(matches!(
        disc.read_sector(1, &mut output),
        Err(DiscError::Backend(_))
    ));
    assert_eq!(output, [0xa5; BLOCK]);
}

#[test]
fn seek_failure_is_reported_before_any_sector_read() {
    let (input, state) = Input::new(image(), 0);
    let mut disc = SectorInput::new(input).unwrap();
    state.lock().unwrap().fail_seek_to = Some(BLOCK as u64);
    let mut output = [0xa5; BLOCK];
    assert!(matches!(
        disc.read_sector(1, &mut output),
        Err(DiscError::Backend(ref message)) if message.contains("injected sector seek failure")
    ));
    assert!(state.lock().unwrap().reads.is_empty());
    assert_eq!(output, [0xa5; BLOCK]);
}

struct SparseInput {
    position: u64,
    length: u64,
    last_seek: Arc<Mutex<u64>>,
}

impl Read for SparseInput {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = (self.length - self.position).min(out.len() as u64) as usize;
        for (index, byte) in out[..available].iter_mut().enumerate() {
            *byte = (self.position / BLOCK as u64).wrapping_add(index as u64) as u8;
        }
        self.position += available as u64;
        Ok(available)
    }
}

impl Seek for SparseInput {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
        }
        .ok_or_else(|| io::Error::other("invalid sparse seek"))?;
        *self.last_seek.lock().unwrap() = self.position;
        Ok(self.position)
    }
}

#[test]
fn sector_offsets_remain_64_bit_at_the_largest_addressable_lba() {
    let last_seek = Arc::new(Mutex::new(0));
    let mut disc = SectorInput::new(SparseInput {
        position: 17,
        length: (u64::from(u32::MAX) + 1) * BLOCK as u64,
        last_seek: Arc::clone(&last_seek),
    })
    .unwrap();
    assert_eq!(disc.sector_count(), Some(u64::from(u32::MAX) + 1));
    let mut output = [0; BLOCK];
    disc.read_sector(u32::MAX, &mut output).unwrap();
    assert_eq!(
        *last_seek.lock().unwrap(),
        u64::from(u32::MAX) * BLOCK as u64
    );
    assert_eq!(output[0], 0xff);
    assert_eq!(output[1], 0);
    assert_eq!(output[BLOCK - 1], 0xfe);
}
