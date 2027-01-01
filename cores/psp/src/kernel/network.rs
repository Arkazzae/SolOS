//! Offline Ethernet helpers and a synthetic WLAN interface identity.
//!
//! NIDs and ABI:
//! https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/net/sceNet.S
//! https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/wlan/pspwlan.h
//! Exact valid conversions and incidental void-return register values:
//! https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/net/primary/ether.expected
//!
//! Malformed/short strings have memory-dependent hardware results and remain
//! explicit unsupported cases. Non-NULL invalid buffers raise MemoryError, a
//! core boundary rather than an invented PSP error code. Conversion overlaps
//! are also unsupported, including aliases of the same physical storage.
//! sceNetInit and sceNetTerm keep the library's pool and its statistics (as PPSSPP and the
//! pspautotests net/inet offline results give them) without a network stack: the console is offline
//! and reports no live link.

use super::{Kernel, KernelError};
use crate::{Cpu, Import, Memory};

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn disjoint(
    memory: &Memory,
    input: u32,
    input_len: u32,
    output: u32,
    output_len: u32,
) -> Result<(), KernelError> {
    // These buffers are at most 18 bytes. Comparing safe one-byte views also
    // detects cached/uncached and translated VRAM aliases without duplicating
    // the bus mapper or using unsafe memory access.
    for i in 0..input_len {
        let source = memory.read(input + i, 1)?.as_ptr();
        for j in 0..output_len {
            if source == memory.read(output + j, 1)?.as_ptr() {
                return Err(KernelError::State(
                    "overlapping Ethernet conversion buffers are unsupported",
                ));
            }
        }
    }
    Ok(())
}

impl Kernel {
    /// Sets a synthetic locally administered unicast MAC for this console.
    /// Group bit 0x01 must be clear and Local bit 0x02 set (RFC 7042 section 2.1).
    /// No host hardware identity is queried or incorporated.
    pub fn set_network_mac(&mut self, mac: [u8; 6]) -> Result<(), &'static str> {
        if mac[0] & 3 != 2 {
            return Err("synthetic MAC must be locally administered and unicast");
        }
        self.network_mac = mac;
        Ok(())
    }

    pub fn network_mac(&self) -> [u8; 6] {
        self.network_mac
    }

    pub(crate) fn network_supports(import: &Import) -> bool {
        matches!(
            (import.library.as_str(), import.nid),
            ("sceNet", 0x8936_0950 | 0xd279_61c9 | 0x39af_39a6 | 0x2819_28a9 | 0xcc39_3e48 | 0x0bf0_a3ae
                | 0x5064_7530 | 0xad68_44c6)
                | ("sceNetAdhoc", 0xe1d6_21d7 | 0xa62c_6f57)
                | ("sceNetAdhocctl", 0xe26f_226e | 0x9d68_9e13 | 0x75ec_d386 | 0x20b3_17a0 | 0x6402_490b)
                | ("sceWlanDrv", 0x0c62_2081)
        )
    }

    pub(crate) fn network_invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        let (input, output) = (cpu.r[4], cpu.r[5]);
        match (import.library.as_str(), import.nid) {
            // sceNetInit(pool, callout priority, callout stack, interrupt priority, interrupt stack).
            ("sceNet", 0x39af_39a6) => {
                let priorities = (cpu.r[5], cpu.r[7]);
                if input == 0 {
                    Ok(0x8002_00d2)
                } else if !(0x08..=0x77).contains(&priorities.0) || !(0x08..=0x77).contains(&priorities.1) {
                    Ok(0x8002_0193)
                } else {
                    self.net_pool = Some(input);
                    Ok(0)
                }
            }
            ("sceNet", 0x2819_28a9) => {
                self.net_pool = None;
                Ok(0)
            }
            // sceNetGetMallocStat: the pool less its 0x20-byte header, all of it free.
            ("sceNet", 0xcc39_3e48) => {
                if memory.check_range(input, 12).is_err() {
                    return Ok(0x8041_0103);
                }
                let pool = self.net_pool.map_or(0, |pool| pool.saturating_sub(0x20));
                for (i, value) in [pool, if pool == 0 { 0 } else { 0x4050 }, pool].into_iter().enumerate() {
                    memory.write_u32(input + 4 * i as u32, value)?;
                }
                Ok(0)
            }
            ("sceNet", 0x0bf0_a3ae) => {
                memory.check_range(input, 6)?;
                memory.load(input, &self.network_mac)?;
                Ok(0)
            }
            ("sceNet", 0x5064_7530 | 0xad68_44c6) => Ok(0),
            // Ad hoc play initializes, as games do at start, and never finds anyone (after PPSSPP's errors).
            ("sceNetAdhoc", 0xe1d6_21d7) => Ok(if std::mem::replace(&mut self.adhoc.0, true) { 0x8041_0713 } else { 0 }),
            ("sceNetAdhoc", 0xa62c_6f57) => {
                self.adhoc.0 = false;
                Ok(0)
            }
            ("sceNetAdhocctl", 0xe26f_226e) => Ok(if self.adhoc.1 {
                0x8041_0b07
            } else if (input as i32) < 0xc00 {
                0x8041_0b13
            } else if !(0x01..=0x7e).contains(&(output as i32)) {
                0x8002_0193
            } else {
                self.adhoc.1 = true;
                0
            }),
            ("sceNetAdhocctl", 0x9d68_9e13) => {
                self.adhoc.1 = false;
                Ok(0)
            }
            // AddHandler: the lowest free ID of at most four (pspautotests net/adhoc/adhocctl, after PPSSPP).
            ("sceNetAdhocctl", 0x20b3_17a0) => Ok(if !self.adhoc.1 {
                0x8041_0b08
            } else if memory.check_range(input, 4).is_err() {
                0x8041_0b04
            } else if self.adhoc_handlers.len() >= 4 {
                0x8041_0b12
            } else {
                let id = (0..).find(|id| !self.adhoc_handlers.contains_key(id)).unwrap();
                self.adhoc_handlers.insert(id, (input, output));
                id
            }),
            ("sceNetAdhocctl", 0x6402_490b) => {
                self.adhoc_handlers.remove(&input);
                Ok(0)
            }
            // The control state: 0, disconnected.
            ("sceNetAdhocctl", 0x75ec_d386) => {
                if !self.adhoc.1 {
                    return Ok(0x8041_0b08);
                }
                if memory.check_range(input, 4).is_err() {
                    return Ok(0x8041_0b04);
                }
                memory.write_u32(input, 0)?;
                Ok(0)
            }
            ("sceWlanDrv", 0x0c62_2081) => {
                // The SDK requires 8 accessible bytes, while only 6 are written.
                memory.check_range(input, 8)?;
                memory.load(input, &self.network_mac)?;
                Ok(0)
            }
            ("sceNet", 0x8936_0950) => {
                if input == 0 || output == 0 {
                    // Hardware's NULL tests produce no formatted output, with
                    // already-zeroed buffers. Model this as a no-write call.
                    // The SDK declares void: preserve v0 rather than copying
                    // the test's incidental runtime address as an error code.
                    return Ok(cpu.r[2]);
                }
                memory.check_range(input, 6)?;
                memory.check_range(output, 18)?;
                disjoint(memory, input, 6, output, 18)?;
                let mac = memory.read_copy(input, 6)?;
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let mut text = [0; 18];
                for (i, byte) in mac.into_iter().enumerate() {
                    text[i * 3] = HEX[usize::from(byte >> 4)];
                    text[i * 3 + 1] = HEX[usize::from(byte & 15)];
                    if i < 5 {
                        text[i * 3 + 2] = b':';
                    }
                }
                memory.load(output, &text)?;
                Ok(17) // Hardware's observed sprintf result, despite void ABI.
            }
            ("sceNet", 0xd279_61c9) => {
                if input == 0 {
                    if output == 0 {
                        return Ok(cpu.r[2]); // No measured return for both NULL.
                    }
                    memory.check_range(output, 6)?;
                    // Return 0 is measured for NULL input and an already-zero
                    // destination. Our bounded model leaves it untouched.
                    return Ok(0);
                }
                memory.check_range(output, 6)?;
                // Bounded valid-format model: 17 characters plus accessible
                // terminator/trailing byte. Trailing text is ignored, as on PSP.
                memory.check_range(input, 18)?;
                disjoint(memory, input, 18, output, 6)?;
                let text = memory.read_copy(input, 18)?;
                let mut mac = [0; 6];
                for (i, byte) in mac.iter_mut().enumerate() {
                    let Some(high) = hex_digit(text[i * 3]) else {
                        return Err(KernelError::State("malformed Ethernet text is unsupported"));
                    };
                    let Some(low) = hex_digit(text[i * 3 + 1]) else {
                        return Err(KernelError::State("malformed Ethernet text is unsupported"));
                    };
                    if i < 5 && text[i * 3 + 2] == 0 {
                        return Err(KernelError::State("short Ethernet text is unsupported"));
                    }
                    *byte = (high << 4) | low;
                }
                memory.load(output, &mac)?;
                Ok(u32::from(mac[5])) // Stable valid-format hardware result.
            }
            _ => Err(KernelError::State("unsupported network operation")),
        }
    }
}
