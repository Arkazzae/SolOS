//! Host-supplied virtual physical inputs. All are disconnected/off at boot.
//! SDK describes each getter as returning 0 for absent/off, 1 for present/on:
//! https://github.com/pspdev/pspsdk/blob/master/src/wlan/pspwlan.h
//! https://github.com/pspdev/pspsdk/blob/master/src/hprm/psphprm.h
//! NIDs are from the corresponding sceWlanDrv.S and sceHprm.S import tables.
use super::{Devices, Import};

/// Separate physical inputs: the WLAN switch is not a network link, and the
/// radio power input is not inferred from the switch. Hosts can model power-up
/// and power-down transitions without connecting a network or loading a driver.
/// Headset presence also does not imply a host audio/microphone backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeripheralState {
    pub wlan_switch_on: bool,
    pub wlan_power_on: bool,
    pub headphone_present: bool,
    pub remote_present: bool,
    pub microphone_present: bool,
}

impl PeripheralState {
    fn value(self, import: &Import) -> Option<u32> {
        let value = match (import.library.as_str(), import.nid) {
            ("sceWlanDrv", 0xd776_3699) => self.wlan_switch_on,
            ("sceWlanDrv", 0x9344_0b11) => self.wlan_power_on,
            ("sceHprm", 0x7e69_eda4) => self.headphone_present,
            ("sceHprm", 0x208d_b1bd) => self.remote_present,
            ("sceHprm", 0x219c_58f1) => self.microphone_present,
            _ => return None,
        };
        Some(u32::from(value))
    }
}

pub(super) fn supports(import: &Import) -> bool {
    PeripheralState::default().value(import).is_some() || remote_call(import).is_some()
}

/// The headphone remote's callbacks and keys (Soulcalibur: Broken Destiny registers one): a callback is
/// taken, and never notified, as the remote sends no key; its keys are none held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteCall {
    Register,
    Unregister,
    PeekKeys,
}

pub(super) fn remote_call(import: &Import) -> Option<RemoteCall> {
    match (import.library.as_str(), import.nid) {
        ("sceHprm", 0xc715_4136) => Some(RemoteCall::Register),
        ("sceHprm", 0x444e_d0b7) => Some(RemoteCall::Unregister),
        ("sceHprm", 0x1910_b327) => Some(RemoteCall::PeekKeys),
        _ => None,
    }
}

impl Devices {
    /// Applies host hardware inputs atomically. No HPRM notification is
    /// fabricated: a registered callback is never notified.
    pub fn set_peripheral_state(&mut self, state: PeripheralState) {
        self.peripherals = state;
    }

    pub fn peripheral_state(&self) -> PeripheralState {
        self.peripherals
    }

    pub(super) fn peripheral_value(&self, import: &Import) -> Option<u32> {
        self.peripherals.value(import)
    }
}
