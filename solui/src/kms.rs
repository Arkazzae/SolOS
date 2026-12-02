//! KMS output: the HDMI connector, the CRTC that drives it and the mode.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use drm::control::{Device as ControlDevice, Mode, connector, crtc};

/// The DRM device node.
pub struct Card(File);

impl Card {
    pub fn open(path: &str) -> io::Result<Card> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Card(file))
    }

    /// The DRM device that drives the display: the first one with connectors. On the Zero 2 W that is vc4, which
    /// also draws; on the Pi 5 drawing is a render-only v3d device of its own, which may come first.
    pub fn open_display() -> io::Result<Card> {
        for i in 0..8 {
            let Ok(card) = Card::open(&format!("/dev/dri/card{i}")) else { continue };
            if card.resource_handles().is_ok_and(|res| !res.connectors().is_empty()) {
                return Ok(card);
            }
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "no DRM device with display connectors"))
    }
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl ControlDevice for Card {}

pub struct Output {
    pub connector: connector::Handle,
    pub crtc: crtc::Handle,
    /// Which HDMI it is: 1 for HDMI-A-1 (the Pi 5 has two).
    pub port: u32,
}

/// A connected HDMI connector and a CRTC its encoder can drive: the first
/// with a display that answered (an EDID), else the first connected. The
/// kernel line forces HDMI-A-1 connected, so the console draws even with the
/// TV off; a Pi 5 with the TV on its other port finds it there by its EDID.
/// Connectors are probed, as the DRM master: the EDID (the TV's, or the one
/// the kernel is given with drm.edid_firmware when the TV gives none) is
/// read before the mode is set, and with it whether the sink takes HDMI
/// (with sound) rather than DVI.
pub fn find_hdmi(card: &impl ControlDevice) -> io::Result<Output> {
    let res = card.resource_handles()?;
    let mut first = None;
    for &conn in res.connectors() {
        let info = card.get_connector(conn, true)?;
        if info.interface() != connector::Interface::HDMIA
            || info.state() != connector::State::Connected
        {
            continue;
        }
        for &enc in info.encoders() {
            let enc = card.get_encoder(enc)?;
            if let Some(&crtc) = res.filter_crtcs(enc.possible_crtcs()).first() {
                let output = Output { connector: conn, crtc, port: info.interface_id() };
                if has_edid(card, conn) {
                    return Ok(output);
                }
                first.get_or_insert(output);
                break;
            }
        }
    }
    first.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no connected HDMI output"))
}

/// Whether the connector holds an EDID: its EDID property names a blob.
fn has_edid(card: &impl ControlDevice, conn: connector::Handle) -> bool {
    let Ok(props) = card.get_properties(conn) else { return false };
    let (handles, values) = props.as_props_and_values();
    handles.iter().zip(values).any(|(&prop, &value)| {
        value != 0 && card.get_property(prop).is_ok_and(|info| info.name().to_bytes() == b"EDID")
    })
}

/// CEA-861 1920x1080 at 60 Hz (VIC 16), the timing TVs expect. It is set
/// explicitly, so the output does not depend on the EDID: with none, the
/// kernel only offers fallback modes up to 1024x768.
pub fn cea_1080p60() -> Mode {
    cea("1920x1080", 148_500, [1920, 2008, 2052, 2200], [1080, 1084, 1089, 1125])
}

/// CEA-861 1280x720 at 60 Hz (VIC 4), for a TV with such a panel
/// (Ustawienia › Obraz › Rozdzielczość).
pub fn cea_720p60() -> Mode {
    cea("1280x720", 74_250, [1280, 1390, 1430, 1650], [720, 725, 730, 750])
}

/// A CEA-861 mode at 60 Hz with positive syncs: its pixel clock in kHz, and
/// across and down the visible size, the sync's start and end and the total.
fn cea(label: &str, clock: u32, [hdisplay, hsync_start, hsync_end, htotal]: [u16; 4], [vdisplay, vsync_start, vsync_end, vtotal]: [u16; 4]) -> Mode {
    let mut name = [0; 32];
    for (dst, src) in name.iter_mut().zip(label.bytes()) {
        *dst = src as _;
    }
    Mode::from(drm_ffi::drm_mode_modeinfo {
        clock,
        hdisplay,
        hsync_start,
        hsync_end,
        htotal,
        hskew: 0,
        vdisplay,
        vsync_start,
        vsync_end,
        vtotal,
        vscan: 0,
        vrefresh: 60,
        flags: drm_ffi::DRM_MODE_FLAG_PHSYNC | drm_ffi::DRM_MODE_FLAG_PVSYNC,
        type_: drm_ffi::DRM_MODE_TYPE_USERDEF,
        name,
    })
}
