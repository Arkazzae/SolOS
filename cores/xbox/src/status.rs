//! NTSTATUS conversion for statuses currently produced by the kernel HLE.
//!
//! Xbox ordinal 301's ABI is documented by nxdk; Cxbx-Reloaded forwards this
//! operation to NTDLL. Microsoft's contract requires ERROR_MR_MID_NOT_FOUND
//! when a status has no mapped system error:
//! <https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-rtlntstatustodoserror>.
//! The explicit mappings and status encodings below are independently listed
//! in ReactOS's RTL implementation and its NTDLL compatibility tests:
//! <https://github.com/reactos/reactos/blob/804d4036c26154efc370d73817288ccd0d33a6d4/sdk/lib/rtl/error.c>.
//! This is a bounded conversion table, not a complete Windows error catalogue.
//! New kernel return statuses need their corresponding verified mapping here.

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_INVALID_HANDLE: u32 = 6;
pub const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub const ERROR_MR_MID_NOT_FOUND: u32 = 317;
pub const ERROR_INVALID_ADDRESS: u32 = 487;
pub const ERROR_NO_SYSTEM_RESOURCES: u32 = 1450;

/// Convert only the status value. Xbox XAPI owns guest last-error storage;
/// this conversion does not invent a Windows TEB or modify the host's TLS.
pub fn ntstatus_to_dos_error(status: u32) -> u32 {
    // Customer-defined status values preserve their own error namespace.
    if status & 0x2000_0000 != 0 {
        return status;
    }
    // HRESULT_FROM_NT adds FACILITY_NT_BIT to the same underlying NTSTATUS.
    let status = if status >> 28 == 0xd {
        status & !0x1000_0000
    } else {
        status
    };
    match status {
        0 => ERROR_SUCCESS,
        0xc000_0003 => ERROR_INVALID_PARAMETER,
        0xc000_0004 => 24, // ERROR_BAD_LENGTH.
        0xc000_0008 => ERROR_INVALID_HANDLE,
        0xc000_000d => ERROR_INVALID_PARAMETER,
        0xc000_0011 => 38, // ERROR_HANDLE_EOF.
        0xc000_0017 => ERROR_NOT_ENOUGH_MEMORY,
        0xc000_0018 => ERROR_INVALID_ADDRESS,
        0xc000_0023 => ERROR_INSUFFICIENT_BUFFER,
        0xc000_0022 | 0xc000_00ba => 5, // ERROR_ACCESS_DENIED.
        0xc000_0024 => ERROR_INVALID_HANDLE,
        0xc000_0033 => 123, // ERROR_INVALID_NAME.
        0xc000_0034 => 2,   // ERROR_FILE_NOT_FOUND.
        0xc000_0035 => 183, // ERROR_ALREADY_EXISTS.
        0xc000_003a => 3,   // ERROR_PATH_NOT_FOUND.
        0xc000_003b => 161, // ERROR_BAD_PATHNAME.
        0xc000_0043 => 32,  // ERROR_SHARING_VIOLATION.
        0xc000_0045 => ERROR_INVALID_PARAMETER,
        0xc000_007f => 112, // ERROR_DISK_FULL.
        0xc000_009a => ERROR_NO_SYSTEM_RESOURCES,
        0xc000_00bb => 50,  // ERROR_NOT_SUPPORTED.
        0xc000_0103 => 267, // ERROR_DIRECTORY.
        // Native error wrappers already carry the DOS error in their low word.
        value if matches!(value >> 16, 0xc001 | 0x8007) => value & 0xffff,
        _ => ERROR_MR_MID_NOT_FOUND,
    }
}
