//! Typed Xbox kernel DATA imports, kept separate from callable ordinals.
//!
//! Names/ordinals and layouts follow nxdk's CC0 `lib/xboxkrnl/xboxkrnl.exe.def`
//! and `lib/xboxkrnl/xboxkrnl.h`:
//! <https://github.com/XboxDev/nxdk/tree/master/lib/xboxkrnl>.
//! This exposes an explicit emulated hardware profile, not console key material
//! or a claim to have authenticated/dumped a particular retail kernel.

use crate::kernel::{Kernel, KernelError, ObjectKind};
use crate::memory::{Memory, MemoryError};
use crate::xbe::Executable;

const DATA_PAGE_SIZE: u32 = 4096;
const MAX_IMPORTS: usize = 4096;
pub const HAL_DISK_CACHE_PARTITION_COUNT: u32 = 40;
pub const EX_EVENT_OBJECT_TYPE: u32 = 16;
pub const PS_THREAD_OBJECT_TYPE: u32 = 259;
pub const KE_TICK_COUNT: u32 = 156;
pub const HAL_BOOT_SMC_VIDEO_MODE: u32 = 356;
/// The AV pack (video cable) the SMC reports: 1 is the HDTV component pack,
/// the one that offers 480p, 720p and 1080i.
pub const AV_PACK_HDTV: u32 = 1;
pub const LAUNCH_DATA_PAGE: u32 = 164;
pub const XBOX_HARDWARE_INFO: u32 = 322;
pub const XBOX_KRNL_VERSION: u32 = 324;
pub const XE_IMAGE_FILE_NAME: u32 = 326;
/// This fresh-launch profile bounds the complete native path to 520 bytes
/// including its NUL terminator (the Xbox launch-path storage convention).
pub const MAX_BOOT_PATH_BYTES: usize = 519;
const BOOT_PATH_OFFSET: u32 = 32;
const OPTICAL_PREFIX: &[u8] = b"\\Device\\CdRom0\\";

/// Explicit guest boot identity. This contains no host filesystem path and
/// supplies no persisted launch transition, console keys or authentication.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BootProfile {
    /// Counted single-byte guest-native path, without its NUL terminator.
    /// Public construction is allowed; bind_with_boot revalidates it atomically.
    pub image_path: Vec<u8>,
}

impl BootProfile {
    pub fn native(image_path: impl AsRef<[u8]>) -> Result<Self, ExportError> {
        let image_path = image_path.as_ref();
        if image_path.len() > MAX_BOOT_PATH_BYTES {
            return Err(ExportError::Invalid(
                "boot image path exceeds the profile bound",
            ));
        }
        let profile = Self {
            image_path: image_path.to_vec(),
        };
        profile.validate()?;
        Ok(profile)
    }

    /// A path within the guest optical volume. Leading volume-root separators
    /// are removed and '/' becomes guest '\\'. Drive prefixes and dot
    /// components fail. This path is never used for a host filesystem lookup.
    pub fn optical(file_path: impl AsRef<[u8]>) -> Result<Self, ExportError> {
        let file_path = file_path.as_ref();
        let first = file_path
            .iter()
            .position(|byte| !matches!(byte, b'/' | b'\\'))
            .unwrap_or(file_path.len());
        let file_path = &file_path[first..];
        if file_path.is_empty() {
            return Err(ExportError::Invalid("optical image path has no file"));
        }
        if file_path.len() > MAX_BOOT_PATH_BYTES.saturating_sub(OPTICAL_PREFIX.len()) {
            return Err(ExportError::Invalid(
                "boot image path exceeds the profile bound",
            ));
        }
        let mut image_path = OPTICAL_PREFIX.to_vec();
        image_path.extend(
            file_path
                .iter()
                .map(|byte| if *byte == b'/' { b'\\' } else { *byte }),
        );
        Self::native(image_path)
    }

    /// Explicit emulated optical fresh launch, also used by the legacy bind.
    pub fn emulated_optical() -> Self {
        Self {
            image_path: b"\\Device\\CdRom0\\default.xbe".to_vec(),
        }
    }

    fn validate(&self) -> Result<(), ExportError> {
        let path = &self.image_path;
        if path.len() > MAX_BOOT_PATH_BYTES
            || path.len() + 1 > (DATA_PAGE_SIZE - BOOT_PATH_OFFSET) as usize
        {
            return Err(ExportError::Invalid(
                "boot image path exceeds the profile bound",
            ));
        }
        let Some(prefix) = path.get(..8) else {
            return Err(ExportError::Invalid(
                "boot image path is not in the guest Device namespace",
            ));
        };
        if !prefix.eq_ignore_ascii_case(b"\\Device\\") {
            return Err(ExportError::Invalid(
                "boot image path is not in the guest Device namespace",
            ));
        }
        if path.iter().any(|byte| {
            *byte < 0x20 || matches!(byte, b'/' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|')
        }) {
            return Err(ExportError::Invalid("invalid byte in boot image path"));
        }
        let components = path[8..].split(|byte| *byte == b'\\').collect::<Vec<_>>();
        if components.len() < 2
            || components
                .iter()
                .any(|part| part.is_empty() || *part == b"." || *part == b"..")
        {
            return Err(ExportError::Invalid(
                "boot image path needs a device and a file without dot components",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KernelVersion {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub qfe: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HardwareProfile {
    pub hardware_flags: u32,
    pub gpu_revision: u8,
    pub mcp_revision: u8,
    pub reserved: [u8; 2],
    pub kernel_version: KernelVersion,
    pub initial_tick_count: u32,
    /// HalBootSMCVideoMode: the AV pack found at boot (0 SCART, 1 HDTV,
    /// 2 VGA, 3 RFU, 4 S-Video, 6 composite, 7 none).
    pub av_pack: u32,
}

impl HardwareProfile {
    /// Deliberate emulated retail 1.1 identity. Only the documented hardware
    /// flags are selected (none); no unknown Cxbx hardware flag bits are copied.
    /// GPU/kernel values: Cxbx-Reloaded EmuKrnlXbox.cpp; MCP: devices/Xbox.cpp.
    /// These fields do not implement the corresponding GPU/MCP hardware.
    pub const fn emulated_retail() -> Self {
        Self {
            hardware_flags: 0,
            gpu_revision: 0xd3,
            mcp_revision: 0xd4,
            reserved: [0; 2],
            kernel_version: KernelVersion {
                major: 1,
                minor: 0,
                build: 5838,
                qfe: 1,
            },
            initial_tick_count: 0,
            // Sol OS drives an HDMI TV: the HDTV pack's modes are its modes.
            av_pack: AV_PACK_HDTV,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DataBinding {
    pub ordinal: u32,
    pub address: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Bindings {
    pub profile: HardwareProfile,
    pub boot_profile: BootProfile,
    pub data_page: Option<u32>,
    /// Distinct supported DATA imports in their first-occurrence order.
    pub bound_data: Vec<DataBinding>,
    /// Distinct known DATA imports for which no implementation exists.
    /// Their thunk entries remain raw ordinals and are not mapped as RAM.
    pub unresolved_data: Vec<u32>,
    /// Callable imports in thunk order, excluding all known DATA ordinals.
    pub function_imports: Vec<u32>,
}

impl Bindings {
    pub fn address(&self, ordinal: u32) -> Option<u32> {
        self.bound_data
            .iter()
            .find(|binding| binding.ordinal == ordinal)
            .map(|binding| binding.address)
    }

    /// Publish elapsed virtual milliseconds modulo 2^32. The caller must
    /// supply virtual time; this module never equates CPU steps with time.
    /// No work is needed when the title does not import KeTickCount.
    pub fn update_tick_ms(&self, memory: &mut Memory, tick_ms: u32) -> Result<(), ExportError> {
        if let Some(address) = self.address(KE_TICK_COUNT) {
            memory.write32(address, tick_ms)?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExportError {
    Memory(MemoryError),
    Kernel(KernelError),
    Invalid(&'static str),
    ThunkMismatch {
        address: u32,
        expected: u32,
        actual: u32,
    },
}

impl From<MemoryError> for ExportError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl From<KernelError> for ExportError {
    fn from(value: KernelError) -> Self {
        Self::Kernel(value)
    }
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "kernel DATA guest memory: {error}"),
            Self::Kernel(error) => write!(f, "kernel DATA allocation: {error}"),
            Self::Invalid(reason) => write!(f, "invalid kernel import binding: {reason}"),
            Self::ThunkMismatch {
                address,
                expected,
                actual,
            } => write!(
                f,
                "kernel thunk at {address:#010x}: expected {expected:#010x}, found {actual:#010x}"
            ),
        }
    }
}

impl std::error::Error for ExportError {}

/// All DATA exports in nxdk's kernel export definition. Unsupported exports
/// still need to be classified so the CPU cannot dispatch them as functions.
pub fn data_name(ordinal: u32) -> Option<&'static str> {
    Some(match ordinal {
        16 => "ExEventObjectType",
        22 => "ExMutantObjectType",
        30 => "ExSemaphoreObjectType",
        31 => "ExTimerObjectType",
        40 => "HalDiskCachePartitionCount",
        41 => "HalDiskModelNumber",
        42 => "HalDiskSerialNumber",
        64 => "IoCompletionObjectType",
        70 => "IoDeviceObjectType",
        71 => "IoFileObjectType",
        88 => "KdDebuggerEnabled",
        89 => "KdDebuggerNotPresent",
        102 => "MmGlobalData",
        120 => "KeInterruptTime",
        154 => "KeSystemTime",
        156 => "KeTickCount",
        157 => "KeTimeIncrement",
        162 => "KiBugCheckData",
        164 => "LaunchDataPage",
        240 => "ObDirectoryObjectType",
        245 => "ObpObjectHandleTable",
        249 => "ObSymbolicLinkObjectType",
        259 => "PsThreadObjectType",
        321 => "XboxEEPROMKey",
        322 => "XboxHardwareInfo",
        323 => "XboxHDKey",
        324 => "XboxKrnlVersion",
        325 => "XboxSignatureKey",
        326 => "XeImageFileName",
        353 => "XboxLANKey",
        354 => "XboxAlternateSignatureKeys",
        355 => "XePublicKeyData",
        356 => "HalBootSMCVideoMode",
        357 => "IdexChannelObject",
        _ => return None,
    })
}

pub fn is_data(ordinal: u32) -> bool {
    data_name(ordinal).is_some()
}

fn slot(executable: &Executable, index: usize) -> Result<u32, ExportError> {
    let offset = u32::try_from(index)
        .ok()
        .and_then(|index| index.checked_mul(4))
        .ok_or(ExportError::Invalid("thunk index overflow"))?;
    executable
        .kernel_thunk
        .checked_add(offset)
        .filter(|address| address.checked_add(4).is_some())
        .ok_or(ExportError::Invalid("thunk address overflow"))
}

fn data_layout(ordinal: u32) -> Option<(u32, u32)> {
    match ordinal {
        XBOX_HARDWARE_INFO => Some((0, 8)),
        XBOX_KRNL_VERSION => Some((8, 8)),
        KE_TICK_COUNT => Some((16, 4)),
        LAUNCH_DATA_PAGE => Some((20, 4)),
        XE_IMAGE_FILE_NAME => Some((24, 8)),
        // After the longest boot path (BOOT_PATH_OFFSET + 519 + NUL).
        HAL_DISK_CACHE_PARTITION_COUNT => Some((0x400, 4)),
        HAL_BOOT_SMC_VIDEO_MODE => Some((0x404, 4)),
        // OBJECT_TYPE structures (seven DWORDs: allocate, free, close, delete
        // and parse procedures, default object, pool tag). A title passes
        // their addresses to the Ob* services; none of it is read by it, so
        // they are zero and only their identity counts.
        EX_EVENT_OBJECT_TYPE => Some((0x440, 28)),
        PS_THREAD_OBJECT_TYPE => Some((0x460, 28)),
        _ => None,
    }
}

pub struct Exports;

impl Exports {
    /// Preflight every loaded thunk and its terminator before allocating or
    /// patching anything. A second bind of a patched table is an explicit error.
    /// Only supported DATA slots are patched; function dispatch remains HLE.
    pub fn bind(
        executable: &Executable,
        memory: &mut Memory,
        kernel: &mut Kernel,
        profile: HardwareProfile,
    ) -> Result<Bindings, ExportError> {
        Self::bind_with_boot(
            executable,
            memory,
            kernel,
            profile,
            BootProfile::emulated_optical(),
        )
    }

    /// Fresh launch with a caller-selected guest-native image path. Validate
    /// the entire profile and IAT before consuming the kernel arena or patching.
    pub fn bind_with_boot(
        executable: &Executable,
        memory: &mut Memory,
        kernel: &mut Kernel,
        profile: HardwareProfile,
        boot_profile: BootProfile,
    ) -> Result<Bindings, ExportError> {
        boot_profile.validate()?;
        if executable.kernel_imports.len() > MAX_IMPORTS {
            return Err(ExportError::Invalid("too many kernel imports"));
        }
        if executable.kernel_thunk == 0 {
            if !executable.kernel_imports.is_empty() {
                return Err(ExportError::Invalid("imports without a thunk table"));
            }
        } else {
            if executable.kernel_thunk & 3 != 0 {
                return Err(ExportError::Invalid("unaligned thunk table"));
            }
            for (index, ordinal) in executable.kernel_imports.iter().copied().enumerate() {
                if !(1..=511).contains(&ordinal) {
                    return Err(ExportError::Invalid("kernel ordinal is outside 1..511"));
                }
                let address = slot(executable, index)?;
                let expected = 0x8000_0000 | ordinal;
                let actual = memory.read32(address)?;
                if actual != expected {
                    return Err(ExportError::ThunkMismatch {
                        address,
                        expected,
                        actual,
                    });
                }
                if data_layout(ordinal).is_some() {
                    memory.check_write(address, 4)?;
                }
            }
            let address = slot(executable, executable.kernel_imports.len())?;
            let actual = memory.read32(address)?;
            if actual != 0 {
                return Err(ExportError::ThunkMismatch {
                    address,
                    expected: 0,
                    actual,
                });
            }
        }

        let mut result = Bindings {
            profile,
            boot_profile,
            data_page: None,
            bound_data: Vec::new(),
            unresolved_data: Vec::new(),
            function_imports: Vec::new(),
        };
        if executable
            .kernel_imports
            .iter()
            .any(|&ordinal| data_layout(ordinal).is_some())
        {
            let page = kernel.reserve(memory, DATA_PAGE_SIZE)?;
            result.data_page = Some(page);
            // XBOX_HARDWARE_INFO is ULONG, UCHAR, UCHAR, UCHAR[2].
            memory.write32(page, profile.hardware_flags)?;
            memory.write_bytes(
                page + 4,
                &[
                    profile.gpu_revision,
                    profile.mcp_revision,
                    profile.reserved[0],
                    profile.reserved[1],
                ],
            )?;
            let version = profile.kernel_version;
            for (index, value) in [version.major, version.minor, version.build, version.qfe]
                .into_iter()
                .enumerate()
            {
                memory.write16(page + 8 + index as u32 * 2, value)?;
            }
            // nxdk declares volatile DWORD, not KSYSTEM_TIME.
            memory.write32(page + 16, profile.initial_tick_count)?;
            // LaunchDataPage is an exported pointer variable, initially NULL
            // for this fresh launch with no persisted title-to-title payload.
            // nxdk hal/xbox.c and Cxbx EmuKrnlMm.cpp: LaunchDataPage.
            memory.write32(page + 20, 0)?;
            // XeImageFileName is the STRING itself, not a pointer to a STRING.
            // Cxbx EmuKrnlXe.cpp and init/CxbxKrnl.cpp initialize a native path.
            let path = &result.boot_profile.image_path;
            memory.write16(page + 24, path.len() as u16)?;
            memory.write16(page + 26, (path.len() + 1) as u16)?;
            memory.write32(page + 28, page + BOOT_PATH_OFFSET)?;
            memory.write_bytes(page + BOOT_PATH_OFFSET, path)?;
            memory.write8(page + BOOT_PATH_OFFSET + path.len() as u32, 0)?;
            // The retail disk's three game cache partitions, X/Y/Z
            // (Partition3..5); disk::PARTITIONS has their extents.
            memory.write32(page + 0x400, 3)?;
            memory.write32(page + 0x404, profile.av_pack)?;
        }
        for (index, ordinal) in executable.kernel_imports.iter().copied().enumerate() {
            if let Some((offset, size)) = data_layout(ordinal) {
                // The page exists because supported imports were counted above.
                let address = result
                    .data_page
                    .ok_or(ExportError::Invalid("missing DATA page"))?
                    + offset;
                memory.write32(slot(executable, index)?, address)?;
                match ordinal {
                    EX_EVENT_OBJECT_TYPE => kernel.register_object_type(address, ObjectKind::Event),
                    PS_THREAD_OBJECT_TYPE => {
                        kernel.register_object_type(address, ObjectKind::Thread)
                    }
                    _ => {}
                }
                if result.address(ordinal).is_none() {
                    result.bound_data.push(DataBinding {
                        ordinal,
                        address,
                        size,
                    });
                }
            } else if is_data(ordinal) {
                if !result.unresolved_data.contains(&ordinal) {
                    result.unresolved_data.push(ordinal);
                }
            } else {
                result.function_imports.push(ordinal);
            }
        }
        Ok(result)
    }
}
