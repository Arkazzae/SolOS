//! Satellaview DCD-BSA receiver. Both streams have separate status and
//! payload cursors. The BIOS can read many statuses, then all the data.
//! See fullsnes, Receiver Data Streams, Packet Headers and Time Channel.

use savestate::state;

const QUEUE: u8 = 127;
const HZ: u64 = 21_477_272;

#[derive(Clone)]
struct Stream {
    channel: u16,
    armed: u8,
    summary: u8,
    overflow: bool,
    queue: Vec<u8>,
    tail: u8,
    statuses: u8,
    frames: u8,
    byte: u8,
}

state!(Stream {
    channel,
    armed,
    summary,
    overflow,
    queue,
    tail,
    statuses,
    frames,
    byte
});

impl Stream {
    fn new() -> Self {
        Self {
            channel: 0,
            armed: 0,
            summary: 0,
            overflow: false,
            queue: vec![0; usize::from(QUEUE) * 23],
            tail: 0,
            statuses: 0,
            frames: 0,
            byte: 0,
        }
    }

    fn valid(&self) -> bool {
        self.tail < QUEUE
            && self.statuses <= QUEUE
            && self.frames <= QUEUE
            && self.byte < 22
            && (self.frames > 0 || self.byte == 0)
            && self.armed < 4
    }

    fn receive(&mut self, status: u8, data: &[u8; 22]) -> bool {
        if self.armed != 3 || self.overflow {
            return false;
        }
        if self.frames.max(self.statuses) == QUEUE {
            self.overflow = true;
            return false;
        }
        let base = usize::from(self.tail) * 23;
        self.queue[base] = status;
        self.queue[base + 1..base + 23].copy_from_slice(data);
        self.tail = (self.tail + 1) % QUEUE;
        self.statuses += 1;
        self.frames += 1;
        true
    }

    fn peek(&self, port: usize) -> u8 {
        let start = |left| usize::from((self.tail + QUEUE - left) % QUEUE) * 23;
        match port {
            0 => self.channel as u8,
            1 => (self.channel >> 8) as u8,
            2 => self.statuses | u8::from(self.overflow) << 7,
            3 if self.statuses != 0 => self.queue[start(self.statuses)],
            4 if self.frames != 0 => self.queue[start(self.frames) + 1 + usize::from(self.byte)],
            5 => self.summary,
            _ => 0,
        }
    }

    fn read(&mut self, port: usize) -> u8 {
        let b = self.peek(port);
        match port {
            3 if self.statuses != 0 => {
                self.statuses -= 1;
                self.summary |= b;
            }
            4 if self.frames != 0 => {
                self.byte += 1;
                if self.byte == 22 {
                    self.byte = 0;
                    self.frames -= 1;
                }
            }
            5 => self.summary = 0,
            _ => {}
        }
        b
    }

    fn write(&mut self, port: usize, value: u8) {
        match port {
            0 => self.channel = self.channel & 0xff00 | u16::from(value),
            1 => self.channel = self.channel & 0xff | u16::from(value) << 8,
            3 => {
                self.statuses = 0;
                self.summary = 0;
                self.overflow = false;
                self.armed = (self.armed & 2) | (value & 1);
            }
            4 => {
                self.frames = 0;
                self.byte = 0;
                self.armed = (self.armed & 1) | ((value & 1) << 1);
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
pub(in crate::cart) struct Receiver {
    streams: [Stream; 2],
    control: [u8; 6],
    seconds: u64,
    fraction: u64,
    now: u64,
}

state!(Receiver {
    streams,
    control,
    seconds,
    fraction,
    now
});

impl Receiver {
    pub fn new() -> Self {
        Self {
            streams: [Stream::new(), Stream::new()],
            control: [0; 6],
            seconds: 946_684_800,
            fraction: 0,
            now: 0,
        }
    }

    pub fn valid(&self) -> bool {
        self.fraction < HZ && self.streams.iter().all(Stream::valid)
    }

    pub fn set_clock(&mut self, seconds: u64, now: u64) {
        self.seconds = seconds;
        self.fraction = 0;
        self.now = now;
    }

    pub fn pass_time(&mut self, seconds: u64) {
        self.seconds = self.seconds.saturating_add(seconds);
    }

    pub fn sync(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.now);
        self.now = now;
        let ticks = self.fraction + elapsed % HZ;
        self.fraction = ticks % HZ;
        let count = elapsed / HZ + ticks / HZ;
        // A stopped frontend cannot build up more than one queue of frames.
        for n in 1..=count.min(u64::from(QUEUE) + 1) {
            for s in &mut self.streams {
                if s.armed != 3 {
                    continue;
                }
                match s.channel {
                    // Local time on channel zero for offline broadcasts.
                    0 => {
                        s.receive(0x90, &time_packet(self.seconds.saturating_add(n)));
                    }
                    // Receiver presence test. The base ignores the payload.
                    0x121 => {
                        s.receive(0x90, &[0; 22]);
                    }
                    _ => {}
                }
            }
        }
        self.pass_time(count);
    }

    pub fn receive(&mut self, channel: u16, status: u8, data: &[u8; 22]) -> bool {
        let mut accepted = false;
        for stream in &mut self.streams {
            if stream.channel == channel {
                accepted |= stream.receive(status, data);
            }
        }
        accepted
    }

    pub fn peek(&self, port: usize) -> u8 {
        match port {
            0..=11 => self.streams[port / 6].peek(port % 6),
            14 => 0,                      // no hardware fault
            16 => self.control[4] | 0x80, // serial ready
            17 => self.control[5] & 0x7f,
            _ => self.control[port - 12],
        }
    }

    pub fn read(&mut self, port: usize) -> u8 {
        if port < 12 {
            self.streams[port / 6].read(port % 6)
        } else {
            self.peek(port)
        }
    }

    pub fn write(&mut self, port: usize, value: u8) {
        if port < 12 {
            self.streams[port / 6].write(port % 6, value);
        } else if port != 14 {
            self.control[port - 12] = value;
        }
    }
}

fn time_packet(seconds: u64) -> [u8; 22] {
    let days = (seconds / 86400) as i64;
    let (year, month, day) = crate::rtc::civil(days);
    let mut packet = [0; 22];
    packet[4..7].copy_from_slice(&[13, 1, 1]);
    packet[10..16].copy_from_slice(&[
        (seconds % 60) as u8,
        (seconds / 60 % 60) as u8,
        (seconds / 3600 % 24) as u8,
        ((days + 3) % 7 + 1) as u8,
        day,
        month,
    ]);
    packet[16..18].copy_from_slice(&(year as u16).to_le_bytes());
    packet
}
