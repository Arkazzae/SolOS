# Savedata cryptography and host console inputs

Native AUTOLOAD/AUTOSAVE and interactive LOAD/SAVE/LISTLOAD/LISTSAVE use the PSP
chnnlsv file and PARAM.SFO transformations. LIST/SIZES remain metadata operations.
Multi-call secure data modes 13/15/17 are explicitly unsupported in this stage.

The common request size, compiled SDK, secureVersion and game key select the
profile. A zero secureVersion does **not** mean plaintext:

| Request | secureVersion | SDK before 2.70 | SDK 2.70 and later | Game key |
| --- | --- | --- | --- | --- |
| 1480/1500 bytes | absent | mode 1 | mode 1 | absent |
| 1536 bytes | 0 | mode 3 | mode 5 | required |
| 1536 bytes | 1 | mode 1 | mode 1 | ignored |
| 1536 bytes | 2 | mode 3 | mode 3 | required |
| 1536 bytes | 3 | mode 1 | mode 5 | required, even for the older mode 1 |

Versions above 3 and missing required game keys give the PSP SAVE_PARAM/LOAD_PARAM
errors. Selection is checked against the PSP hardware secureversion test output;
the exact SDK threshold also appears in PPSSPP's GetSDKMainVersion helper.

A data file stores a 16-byte encrypted nonce header followed by exactly the
plaintext length of ciphertext. The file MAC covers the header and ciphertext
zero-padded to 16 bytes, with the game key when required. The 99-entry SFO file
list stores the selected file MAC and preserves entries for other files in the
slot. SFO hashes are generated in order at SAVEDATA_PARAMS +0x20, +0x70 (modes
3/5) and +0x10; its first byte is 01, 21 or 41. No hashes are placeholders.
Loads authenticate SFO and data before any guest payload write. Writes validate
and prepare the full batch before FileSystem::replace_files atomically commits
it. A plain local save is never silently overwritten or migrated by native mode.

## Host API

Kernel owns ConsoleCrypto. Psp::attach_console_crypto installs an implementation
of console_crypto::Host, which supplies OS-quality random bytes and the virtual
console's effective AES key for KIRK commands 5/8 (per-console service seed 1).
The host backend is outside FileSystem. The pure AES/CBC/CMAC/SHA-1 implementation
is shared with authenticated PRX loading; selected numeric KIRK global keys live
in the shared internal kirk_keys module. Future amctrl/PGD can reuse these inputs
and primitives without a second RNG or crypto implementation.

The example Unix backend reads /dev/urandom and persists a generated 16-byte
virtual key in a sibling of the configured Memory Stick directory, named
<stick-directory>.console-key. It uses create_new and mode 0600, rejects invalid
lengths and symlink/hardlink identity files, and refuses an identity inside the
guest-visible stick root. The key is redacted from Debug. This file represents a
modeled virtual console, **not** a PSP fuse dump or a host hardware identity.
Keep it when preserving the same virtual console. Host applications may supply
a different audited backend through the same API.

A native save without a backend stops with ConsoleCrypto::Unavailable before
storage mutation. An entropy/backend failure cannot silently produce a plain
save. Portable/unbound loads verify the global SFO hashes and file MAC without
the saving console's private key. The opaque per-console hash is covered by the
global hash. The low-level verifier can additionally check a supplied console
binding key; this stage does not claim complete utility bind/protected-save ABI
support or physical PSP interchange testing.

## Earlier local plaintext extension

Savedata::local_plain is an explicit emulator extension retained for functional
filesystem/dialog tests. Its files are not the firmware disk format, including
1480/1500-byte requests. Native mode is the default. Existing local plaintext
files need an explicit migration tool or separate stick; native code does not
pretend that their missing MACs are valid.

## Evidence and limits

The Rust transformations were independently expressed from the published uOFW
chnnlsv procedures and KIRK ROM behavior. Test-only execution of the original
procedures over Apple's CommonCrypto AES generated 108 MAC and 24 encrypted-file
vectors, plus byte-exact SFO and end-to-end synthetic file fixtures. All committed
fixtures contain generated test patterns, names, keys and nonces; none are ROMs,
third-party saves or console dumps. The oracle mocks only kernel plumbing and
supplies synthetic crypto inputs. Nonce-header generation is checked separately
against the documented transformation because the uOFW mode-1 generation path
contains a questionable pointer reconstruction. These are independent software
oracle vectors, not newly captured hardware crypto vectors.

A private authorized FFI run also wrote 85,204 bytes as an 85,220-byte secure data
file, reloaded it, and matched the exact guest plaintext with independent uOFW
MAC checks/decryption. That evidence does not establish every game's secure mode,
console binding behavior, or physical PSP save interchange.

Sources:

- [PSPSDK Savedata ABI](https://github.com/pspdev/pspsdk/blob/master/src/utility/psputility_savedata.h)
- [PSP hardware secureVersion tests](https://github.com/hrydgard/pspautotests/blob/master/tests/utility/savedata/secureversion.expected)
- [uOFW chnnlsv](https://github.com/uofw/uofw/blob/master/src/kd/chnnlsv/chnnlsv.c)
- [uOFW KIRK ROM, per-console commands 5/8 and AES key selection](https://github.com/uofw/uofw/blob/master/src/kirk/kirk-rom.c)
- [Published libkirk numeric key vault](https://github.com/hrydgard/ppsspp/blob/master/ext/libkirk/kirk_engine.c)
- [PPSSPP Savedata integration/profile comparison](https://github.com/hrydgard/ppsspp/blob/master/Core/Dialog/SavedataParam.cpp)
- [NIST SP 800-38A CBC test vectors](https://nvlpubs.nist.gov/nistpubs/Legacy/SP/nistspecialpublication800-38a.pdf)
