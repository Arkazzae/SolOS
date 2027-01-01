//! Firmware utility-module registration, separate from guest-loaded PRXs.
//! Loading a provider changes its registration state, never fabricates code or
//! makes an unimplemented codec/network function a successful syscall.
//!
//! IDs/NIDs: https://github.com/pspdev/pspsdk/tree/master/src/utility
//! AV prerequisites: psputility_avmodules.h in that SDK.
//! General prerequisites/error codes cross-check:
//! https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceUtility.cpp
//! https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/ErrorCodes.h

use super::Kernel;
use crate::{Cpu, Import};
use std::collections::BTreeSet;

const LOAD: u32 = 0x2a2b_3de0;
const UNLOAD: u32 = 0xe49b_fe92;
const LOAD_AV: u32 = 0xc629_af26;
const UNLOAD_AV: u32 = 0xf7d8_d092;
/// The older net module calls, with IDs 1 (common) to 7 (SSL) for the general 0x100 to 0x106.
const LOAD_NET: u32 = 0x1579_a159;
const UNLOAD_NET: u32 = 0x64d5_0c56;
const GENERAL_ERRORS: u32 = 0x8011_1100;
const AV_ERRORS: u32 = 0x8011_0f00;
const MISSING_LIBRARY: u32 = 0x8002_013c;
const NOT_IMPLEMENTED: u32 = 0x8002_0002;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct UtilityModules {
    loaded: BTreeSet<u32>,
}

struct Provider {
    libraries: &'static [&'static str],
    dependencies: &'static [u32],
}

// This bounded catalog follows SDK identifiers. These are provider names for
// import lookup, not a list of implemented functions. Function support remains
// the responsibility of the corresponding HLE service or real PRX export.
fn provider(id: u32) -> Option<Provider> {
    let (libraries, dependencies): (&[_], &[_]) = match id {
        0x100 => (&["sceNet"], &[]),
        0x101 => (
            &["sceNetAdhoc", "sceNetAdhocctl", "sceNetAdhocMatching"],
            &[],
        ),
        0x102 => (&["sceNetInet", "sceNetResolver"], &[]),
        0x103 => (&["sceParseUri"], &[]),
        0x104 => (&["sceParseHttp"], &[]),
        0x105 => (&["sceHttp"], &[0x102, 0x103, 0x104]),
        0x106 => (&["sceSsl"], &[0x102]),
        0x200 => (&["sceUsbPspcm"], &[]),
        0x201 => (&["sceUsbMic"], &[]),
        0x202 => (&["sceUsbCam"], &[]),
        0x203 => (&["sceUsbGps"], &[]),
        0x300 => (&["sceAudiocodec", "sceVideocodec", "sceJpeg"], &[]),
        0x301 => (&["sceSasCore"], &[]),
        0x302 => (&["sceATRAC3plus_Library", "sceAtrac3plus"], &[0x300]),
        0x303 => (&["sceMpeg", "sceMpegbase"], &[0x300]),
        0x304 => (&["sceMp3"], &[]),
        0x305 => (&["sceVaudio"], &[]),
        0x306 => (&["sceAac"], &[]),
        0x307 => (&["sceG729"], &[]),
        0x400 => (&["sceNp"], &[]),
        0x401 => (&["sceNpService"], &[]),
        0x402 => (&["sceNpMatching2"], &[]),
        0x500 => (&["scePspNpDrm_user"], &[]),
        // The SDK defines this ID, but gives no user import-library name.
        0x600 => (&[], &[]),
        _ => return None,
    };
    Some(Provider {
        libraries,
        dependencies,
    })
}

impl UtilityModules {
    pub fn new() -> Self {
        Self::default()
    }

    /// Canonical general IDs, shared with legacy AV IDs 0..7.
    pub fn loaded(&self) -> impl Iterator<Item = u32> + '_ {
        self.loaded.iter().copied()
    }

    pub fn is_loaded(&self, id: u32) -> bool {
        self.loaded.contains(&id)
    }

    pub fn library_loaded(&self, name: &str) -> bool {
        self.loaded
            .iter()
            .any(|&id| provider(id).is_some_and(|p| p.libraries.contains(&name)))
    }

    fn invoke(&mut self, nid: u32, id: u32) -> u32 {
        let (loading, av, net) = match nid {
            LOAD => (true, false, false),
            UNLOAD => (false, false, false),
            LOAD_AV => (true, true, false),
            UNLOAD_AV => (false, true, false),
            LOAD_NET => (true, false, true),
            UNLOAD_NET => (false, false, true),
            _ => return NOT_IMPLEMENTED,
        };
        let errors = if av { AV_ERRORS } else { GENERAL_ERRORS };
        if (av && id > 7) || (net && !(1..=7).contains(&id)) {
            return errors + 1;
        }
        let canonical = if av {
            0x300 + id
        } else if net {
            0x100 + id - 1
        } else {
            id
        };
        let Some(provider) = provider(canonical) else {
            return errors + 1;
        };
        if loading {
            if self.loaded.contains(&canonical) {
                return errors + 2;
            }
            if provider
                .dependencies
                .iter()
                .any(|id| !self.loaded.contains(id))
            {
                return MISSING_LIBRARY;
            }
            self.loaded.insert(canonical);
        } else if !self.loaded.remove(&canonical) {
            return errors + 3;
        }
        // PSP prerequisites are checked when loading. Do not invent reference
        // counts or deny unloading a provider just because a dependent remains.
        0
    }
}

impl Kernel {
    pub(crate) fn utility_module_supports(import: &Import) -> bool {
        import.library == "sceUtility"
            && matches!(import.nid, LOAD | UNLOAD | LOAD_AV | UNLOAD_AV | LOAD_NET | UNLOAD_NET)
    }

    pub(crate) fn utility_module_invoke(&mut self, import: &Import, cpu: &Cpu) -> u32 {
        let value = self.utility_modules.invoke(import.nid, cpu.r[4]);
        if value == 0 {
            self.module_imports_dirty = true;
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn av_and_general_share_registration_but_return_their_own_errors() {
        let mut state = UtilityModules::new();
        assert_eq!(state.invoke(LOAD_AV, 0), 0);
        assert_eq!(state.invoke(LOAD, 0x300), GENERAL_ERRORS + 2);
        assert_eq!(state.invoke(LOAD_AV, 0), AV_ERRORS + 2);
        assert_eq!(state.invoke(UNLOAD, 0x300), 0);
        assert_eq!(state.invoke(UNLOAD_AV, 0), AV_ERRORS + 3);
        assert_eq!(state.invoke(UNLOAD, 0x300), GENERAL_ERRORS + 3);
    }

    #[test]
    fn missing_dependencies_leave_state_unchanged() {
        let mut state = UtilityModules::new();
        assert_eq!(state.invoke(LOAD_AV, 2), MISSING_LIBRARY);
        assert_eq!(state.invoke(LOAD, 0x303), MISSING_LIBRARY);
        assert_eq!(state.loaded().count(), 0);
        assert_eq!(state.invoke(LOAD, 0x300), 0);
        assert_eq!(state.invoke(LOAD_AV, 2), 0);
        assert!(state.library_loaded("sceATRAC3plus_Library"));
        assert_eq!(state.invoke(UNLOAD, 0x300), 0);
        assert!(state.is_loaded(0x302));
        assert!(!state.library_loaded("sceAudiocodec"));
    }

    #[test]
    fn http_and_ssl_require_their_actual_prerequisites() {
        let mut state = UtilityModules::new();
        assert_eq!(state.invoke(LOAD, 0x105), MISSING_LIBRARY);
        assert_eq!(state.invoke(LOAD, 0x106), MISSING_LIBRARY);
        for id in [0x102, 0x103] {
            assert_eq!(state.invoke(LOAD, id), 0);
        }
        assert_eq!(state.invoke(LOAD, 0x106), 0);
        assert_eq!(state.invoke(LOAD, 0x105), MISSING_LIBRARY);
        assert_eq!(state.invoke(LOAD, 0x104), 0);
        assert_eq!(state.invoke(LOAD, 0x105), 0);
        assert!(state.library_loaded("sceHttp"));
    }

    #[test]
    fn invalid_ids_are_not_truncated_or_registered() {
        let mut state = UtilityModules::new();
        for id in [8, 0x300, u32::MAX] {
            assert_eq!(state.invoke(LOAD_AV, id), AV_ERRORS + 1);
            assert_eq!(state.invoke(UNLOAD_AV, id), AV_ERRORS + 1);
        }
        for id in [0, 1, 0xff, 0x108, 0x308, u32::MAX] {
            assert_eq!(state.invoke(LOAD, id), GENERAL_ERRORS + 1);
            assert_eq!(state.invoke(UNLOAD, id), GENERAL_ERRORS + 1);
        }
        assert_eq!(state.loaded().count(), 0);
    }

    #[test]
    fn legacy_net_modules_share_registration_and_usb_ones_are_not_placeholders() {
        let mut state = UtilityModules::new();
        // LEGO Star Wars II loads the common net module this way.
        assert_eq!(state.invoke(LOAD_NET, 1), 0);
        assert!(state.is_loaded(0x100) && state.library_loaded("sceNet"));
        assert_eq!(state.invoke(LOAD, 0x100), GENERAL_ERRORS + 2);
        assert_eq!(state.invoke(LOAD_NET, 6), MISSING_LIBRARY, "HTTP needs inet, URI and HTTP parsing");
        assert_eq!(state.invoke(LOAD_NET, 0), GENERAL_ERRORS + 1);
        assert_eq!(state.invoke(LOAD_NET, 8), GENERAL_ERRORS + 1);
        assert_eq!(state.invoke(UNLOAD_NET, 1), 0);
        assert_eq!(state.invoke(UNLOAD_NET, 1), GENERAL_ERRORS + 3);
        for nid in [0x0d5b_c6d2, 0xf649_10f0] {
            assert_eq!(state.invoke(nid, 1), NOT_IMPLEMENTED);
        }
        assert_eq!(state.loaded().count(), 0);
    }
}
