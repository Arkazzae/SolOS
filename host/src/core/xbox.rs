//! Original Xbox. The core owns the DVD reader and draws into shared physical RAM.
//! Each refresh takes its picture from PCRTC_START, independent of GPU flips.
use std::path::Path;
use std::time::{Duration, Instant};

use solui::input::{Action, PLAYERS};
use xbox::machine::{Machine, StopReason};
use xbox::ohci::Pad;

use super::{Core, buttons};

pub struct Xbox {
    machine: Machine,
    size: (usize, usize),
    picture: Vec<u16>,
    sound: Vec<i16>,
    visible: bool,
    stopped: Option<Result<(), String>>,
    pad: Option<Pad>,
    latched: u32,
}

impl Xbox {
    pub fn new(path: &Path) -> Result<Self, String> {
        let pad = std::env::var("SOLHOST_XBOX_PAD").as_deref() != Ok("0");
        let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut machine = xbox::image::open(file)?;
        if std::env::var("SOL_XBOX_JIT").as_deref() == Ok("1") {
            if machine.set_jit(true) {
                eprintln!("solhost: Xbox AArch64 recompiler enabled");
            } else {
                eprintln!("solhost: Xbox recompiler unavailable, using interpreter");
            }
        }
        if std::env::var("SOL_XBOX_GPU").as_deref() == Ok("1") {
            match xbox_gl::Renderer::new() {
                Ok(renderer) => {
                    eprintln!("solhost: Xbox GLES blits on {}", renderer.name());
                    machine.set_renderer(Box::new(renderer));
                }
                Err(error) => eprintln!("solhost: Xbox software rendering, GLES unavailable: {error}"),
            }
        }
        Ok(Self::from_machine(machine, pad))
    }

    fn from_machine(machine: Machine, pad: bool) -> Self {
        Self {
            machine,
            size: (720, 480),
            picture: vec![0; 720 * 480],
            sound: Vec::new(),
            visible: false,
            stopped: None,
            pad: pad.then(Pad::default),
            latched: 0,
        }
    }

    fn input(&mut self, held: u32) {
        use Action::*;
        let Some(pad) = &mut self.pad else { return };
        // A tap between two slices of a slow frame lasts through the refresh.
        self.latched |= held;
        pad.buttons = buttons(
            self.latched,
            &[(Up, 1), (Down, 2), (Left, 4), (Right, 8), (Menu, 16), (View, 32)],
        );
        // XID pressure bytes. Black and white go on the right and left bumpers.
        pad.analog = [Accept, Back, X, Y, NextTab, PrevTab, PrevPage, NextPage]
            .map(|action| if self.latched & action.bit() != 0 { 255 } else { 0 });
        self.machine.memory.set_pad(Some(*pad));
    }

    fn finish_frame(&mut self) -> Result<(), String> {
        self.latched = 0;
        self.machine.drain_audio(&mut self.sound);
        if let Some(size) = self.machine.scanout(&mut self.picture)? {
            self.size = size;
            self.visible |= self.picture.iter().any(|&pixel| pixel != 0);
        }
        Ok(())
    }
}

impl Core for Xbox {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn square_aspect(&self) -> f64 {
        1.0
    }

    fn lettered(&self) -> bool {
        // The host's external Xbox pad already matches both positions and letters.
        false
    }

    fn takes_stick(&self) -> bool {
        true
    }

    fn sticks(&mut self, left: [(f32, f32); PLAYERS], right: [(f32, f32); PLAYERS]) {
        let axis = |v: f32| (v * 32768.0).round() as i16;
        let stick = |(x, y): (f32, f32)| [axis(x), axis(-y)];
        if let Some(pad) = &mut self.pad {
            pad.left = stick(left[0]);
            pad.right = stick(right[0]);
        }
    }

    fn motors(&self) -> [bool; PLAYERS] {
        let mut motors = [false; PLAYERS];
        motors[0] = self.machine.memory.ohci().is_some_and(|usb| usb.rumble() != [0, 0]);
        motors
    }

    fn run_frame(&mut self, pad: u32) {
        while !self.run_slice([pad, 0, 0, 0]) {}
    }

    fn run_slice(&mut self, pads: [u32; PLAYERS]) -> bool {
        self.input(pads[0]);
        let refresh = self.machine.refreshes;
        let start = Instant::now();
        while self.stopped.is_none() {
            if let Err(reason) = self.machine.run_until_refresh(4096) {
                self.stopped = Some(match reason {
                    StopReason::Finished => Ok(()),
                    _ => Err(format!(
                        "Xbox stopped at {:#010x}: {reason}",
                        self.machine.kernel.cpu.eip
                    )),
                });
                return true;
            }
            if self.machine.refreshes != refresh {
                if let Err(error) = self.finish_frame() {
                    self.stopped = Some(Err(error));
                }
                return true;
            }
            if start.elapsed() >= Duration::from_millis(40) {
                return false;
            }
        }
        true
    }

    fn startup_note(&self) -> Option<String> {
        (!self.visible).then(|| {
            let label = if solui::model::english() {
                "Starting Xbox"
            } else {
                "Uruchamianie Xbox"
            };
            let steps = self.machine.steps;
            format!("{label} · x86 {}.{:02} M", steps / 1_000_000, steps / 10_000 % 100)
        })
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.stopped.clone()
    }

    fn picture(&self, out: &mut [u16]) {
        out.copy_from_slice(&self.picture);
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data)?;
        self.stopped = None;
        self.latched = 0;
        self.sound.clear();
        // A state may be taken while the game is still setting up its display.
        self.size = self.machine.scanout(&mut self.picture)?.unwrap_or_else(|| {
            self.picture.clear();
            self.picture.resize(720 * 480, 0);
            (720, 480)
        });
        self.visible = self.picture.iter().any(|&pixel| pixel != 0);
        Ok(())
    }

    // The host keeps one persistent E: volume per game in the profile.
    // Fresh boots load this alone. A full snapshot also restores open files and caches.
    fn sram(&self) -> Option<Vec<u8>> {
        self.machine.kernel.filesystem().save_data_volume()
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(error) = self.try_load_sram(data) {
            eprintln!("solhost: {error}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.kernel.restore_data_volume(data).map_err(|e| format!("Xbox E: {e}"))
    }
}

#[cfg(test)]
#[path = "../../../cores/xbox/tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;
    use xbox::aci::{PCM_OUT, SPDIF_OUT};

    fn test_core() -> Xbox {
        Xbox::from_machine(Machine::load_xbe(&common::executable(&[0xf4], &[])).unwrap(), true)
    }

    #[test]
    fn data_volume_survives_cold_boot_and_resume() {
        use xbox::vfs::*;
        let mut original = test_core();
        assert!(original.sram().is_none());
        let mut fs = original.machine.kernel.filesystem().clone();
        let file = fs.open(OpenRequest {
            root: Root::Namespace,
            path: br"\Device\Harddisk0\Partition1\UDATA\test.sav",
            case_insensitive: true,
            desired_access: GENERIC_READ | GENERIC_WRITE,
            share_access: 0,
            options: FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE,
            disposition: Disposition::Create,
            file_attributes: 0,
        }).unwrap().id;
        fs.write(file, None, b"record").unwrap();
        fs.close(file).unwrap();
        original.machine.kernel.configure_filesystem(fs).unwrap();
        let saved = original.sram().unwrap();
        let mut next = test_core();
        next.try_load_sram(&saved).unwrap();
        assert!(next.supports_states() && next.state_has_sram());
        assert_eq!(next.sram().as_ref(), Some(&saved));
        assert!(next.try_load_sram(&saved[..saved.len() - 1]).is_err());
        assert_eq!(next.sram().as_ref(), Some(&saved));

        let state = original.save_state();
        let mut resumed = test_core();
        resumed.sound.push(41);
        resumed.latched = Action::Menu.bit();
        resumed.load_state(&state).unwrap();
        assert_eq!(resumed.sram(), Some(saved));
        assert!(resumed.sound.is_empty());
        assert_eq!(resumed.latched, 0);
    }

    #[test]
    fn the_pad_holds_taps_until_a_refresh_and_inverts_the_y_axes() {
        let mut core = test_core();
        core.sticks([(-1.0, 0.5); PLAYERS], [(1.0, -1.0); PLAYERS]);
        core.input(Action::Menu.bit() | Action::NextTab.bit() | Action::PrevPage.bit());
        core.input(Action::Accept.bit() | Action::Up.bit());
        let pad = core.pad.unwrap();
        assert_eq!(pad.buttons, 17);
        assert_eq!(pad.left, [-32768, -16384]);
        assert_eq!(pad.right, [32767, 32767]);
        assert_eq!(pad.analog, [255, 0, 0, 0, 255, 0, 255, 0]);
        core.finish_frame().unwrap();
        core.input(0);
        assert_eq!(core.pad.unwrap().buttons, 0);
        assert_eq!(core.pad.unwrap().analog, [0; 8]);
    }

    #[test]
    fn active_encode_dsp_takes_precedence_and_no_samples_are_replayed() {
        let mut core = test_core();
        let aci = core.machine.memory.aci_mut().unwrap();
        aci.played.insert(PCM_OUT, vec![1, -2, 3, -4]);
        aci.played.insert(SPDIF_OUT, vec![255, -255]);
        core.finish_frame().unwrap();
        assert_eq!(core.audio(), ([1, -2, 3, -4].as_slice(), true));
        assert!(core.machine.memory.aci().unwrap().played[&SPDIF_OUT].is_empty());
        core.machine.memory.apu_mut().unwrap().ep.io.pcm.extend([42, -42]);
        core.machine
            .memory
            .aci_mut()
            .unwrap()
            .played
            .insert(PCM_OUT, vec![0, 0]);
        core.finish_frame().unwrap();
        assert_eq!(core.audio(), ([42, -42].as_slice(), true));
        core.finish_frame().unwrap();
        assert!(core.audio().0.is_empty());
    }

    #[test]
    fn scanout_follows_flips_and_blanking_and_rejects_an_overflowing_pitch() {
        let mut core = test_core();
        core.machine.kernel.display = Some(xbox::kernel::DisplayMode {
            mode: 0x0802_021a,
            width: 720,
            height: 480,
            format: 0x11,
            bytes_per_pixel: 2,
            pitch: 1440,
            frame_buffer: 0,
        });
        let memory = &mut core.machine.memory;
        memory.map_zeroed(0x8010_0000, 720 * 480 * 2).unwrap();
        memory.write16(0x8010_0000, 0xf800).unwrap();
        memory.write32(xbox::nv2a::reg::PCRTC_START, 0x10_0000).unwrap();
        assert!(core.startup_note().is_some());
        core.finish_frame().unwrap();
        assert_eq!(core.picture[0], 0xf800);
        let mut restored = test_core();
        restored.load_state(&core.save_state()).unwrap();
        assert_eq!(restored.picture[0], 0xf800);
        assert!(restored.startup_note().is_none());
        assert!(core.startup_note().is_none());
        core.machine.kernel.encoder.blank = true;
        core.finish_frame().unwrap();
        assert_eq!(core.picture[0], 0);
        core.machine.kernel.encoder.blank = false;
        core.machine.kernel.display.as_mut().unwrap().pitch = 0xffff_fff8;
        assert!(core.finish_frame().unwrap_err().contains("outside RAM"));
    }

}
