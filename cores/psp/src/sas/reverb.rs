//! Independent functional SAS effects, using integer delay/comb/all-pass filters.
//!
//! PSPSDK specifies the nine effect names, Q12 output volumes and 0..128
//! delay/feedback ranges, but not the firmware's filter coefficients. The PSX
//! SPU documentation describes reflection, comb and all-pass stages; it is a
//! topology reference, not evidence that PSP presets have identical values.
//! <https://pspdev.github.io/pspsdk/group__SAS.html>
//! <https://psx-spx.consoledev.net/soundprocessingunitspu/#spu-reverb-formula>
//!
//! These are deliberately chosen, independent presets, not bit-exact PSP IRs.
//! Echo/delay use (delay + 1) * 10 ms, echo feedback is feedback/128, and delay
//! is a single reflection. Other types use delay * 8 samples of pre-delay and
//! feedback to increase the preset decay toward 31/32. Changing type clears
//! its history; selecting the same type preserves it. Changing parameters
//! retaps existing history without allocating/resetting the tail. All buffers
//! are bounded, arithmetic is deterministic and feedback cannot exceed unity.

const SCALE: i64 = 32768;
const LIMIT: i64 = 0x7f_ffff;
const ECHO_MAX: usize = 129 * 441;

fn bounded(value: i64) -> i32 {
    value.clamp(-LIMIT, LIMIT) as i32
}

fn gain(value: i32, coefficient: i32) -> i32 {
    bounded(i64::from(value) * i64::from(coefficient) / SCALE)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Delay {
    samples: Vec<[i32; 2]>,
    position: usize,
}

impl Delay {
    fn new(length: usize) -> Self {
        Self {
            samples: vec![[0; 2]; length],
            position: 0,
        }
    }
    fn read(&self, delay: usize) -> [i32; 2] {
        self.samples[(self.position + self.samples.len() - delay) % self.samples.len()]
    }
    fn push(&mut self, sample: [i32; 2]) {
        self.samples[self.position] = sample;
        self.position = (self.position + 1) % self.samples.len();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Comb {
    line: Delay,
    filtered: [i32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Diffusion {
    predelay: Delay,
    combs: Vec<Comb>,
    allpasses: [Delay; 2],
    feedback: i32,
    damping: i32,
}

impl Diffusion {
    fn new(delays: [usize; 4], allpasses: [usize; 2], feedback: i32, damping: i32) -> Self {
        Self {
            predelay: Delay::new(1025),
            combs: delays
                .into_iter()
                .map(|length| Comb {
                    line: Delay::new(length),
                    filtered: [0; 2],
                })
                .collect(),
            allpasses: allpasses.map(Delay::new),
            feedback,
            damping,
        }
    }
    fn process(&mut self, input: [i32; 2], delay: u32, feedback: u32) -> [i32; 2] {
        let input_delay = delay as usize * 8;
        let early = if input_delay == 0 {
            input
        } else {
            self.predelay.read(input_delay)
        };
        self.predelay.push(input);
        // A little cross reflection makes a one-sided send excite both sides.
        let reflection = [
            bounded((i64::from(early[0]) * 3 + i64::from(early[1])) / 4),
            bounded((i64::from(early[1]) * 3 + i64::from(early[0])) / 4),
        ];
        let feedback = self.feedback + (31744 - self.feedback) * feedback as i32 / 128;
        let mut sum = [0i64; 2];
        for comb in &mut self.combs {
            let previous = comb.line.read(comb.line.samples.len());
            let mut next = [0; 2];
            for channel in 0..2 {
                comb.filtered[channel] = bounded(
                    i64::from(comb.filtered[channel])
                        + (i64::from(previous[channel]) - i64::from(comb.filtered[channel]))
                            * i64::from(self.damping)
                            / SCALE,
                );
                next[channel] = bounded(
                    i64::from(reflection[channel])
                        + i64::from(gain(comb.filtered[channel], feedback)),
                );
                sum[channel] += i64::from(previous[channel]);
            }
            comb.line.push(next);
        }
        let mut output = sum.map(|value| bounded(value / 4));
        for (line, coefficient) in self.allpasses.iter_mut().zip([16384, 12288]) {
            let previous = line.read(line.samples.len());
            let mut next = [0; 2];
            for channel in 0..2 {
                let value = bounded(
                    i64::from(previous[channel]) - i64::from(gain(output[channel], coefficient)),
                );
                next[channel] =
                    bounded(i64::from(output[channel]) + i64::from(gain(value, coefficient)));
                output[channel] = value;
            }
            line.push(next);
        }
        output
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Network {
    Off,
    Reflections(Box<Diffusion>),
    Echo { history: Delay, repeat: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Reverb {
    kind: i32,
    network: Network,
}

impl Default for Reverb {
    fn default() -> Self {
        Self {
            kind: -1,
            network: Network::Off,
        }
    }
}

impl Reverb {
    pub(super) fn set_type(&mut self, kind: i32) {
        if self.kind == kind {
            return;
        }
        let diffusion = match kind {
            0 => Some(([353, 439, 557, 661], [43, 97], 19000, 24000)),
            1 => Some(([239, 307, 373, 463], [31, 73], 17000, 26000)),
            2 => Some(([601, 733, 887, 997], [79, 137], 22000, 22000)),
            3 => Some(([1091, 1301, 1459, 1619], [113, 191], 24000, 20000)),
            4 => Some(([1423, 1601, 1867, 2081], [149, 233], 26000, 18000)),
            5 => Some(([2381, 2741, 3163, 3571], [211, 337], 28500, 15000)),
            8 => Some(([89, 127, 173, 211], [17, 41], 28000, 32000)),
            _ => None,
        };
        self.network = if let Some((delays, allpasses, feedback, damping)) = diffusion {
            Network::Reflections(Box::new(Diffusion::new(
                delays, allpasses, feedback, damping,
            )))
        } else if matches!(kind, 6 | 7) {
            Network::Echo {
                history: Delay::new(ECHO_MAX + 1),
                repeat: kind == 6,
            }
        } else {
            Network::Off
        };
        self.kind = kind;
    }

    pub(super) fn process(&mut self, input: [i64; 2], delay: u32, feedback: u32) -> [i32; 2] {
        let input = input.map(bounded);
        match &mut self.network {
            Network::Off => [0; 2],
            Network::Reflections(filters) => filters.process(input, delay, feedback),
            Network::Echo { history, repeat } => {
                let output = history.read((delay as usize + 1) * 441);
                let next = std::array::from_fn(|channel| {
                    let reflected = if *repeat {
                        i64::from(output[channel]) * i64::from(feedback) / 128
                    } else {
                        0
                    };
                    bounded(i64::from(input[channel]) + reflected)
                });
                history.push(next);
                output
            }
        }
    }
}
