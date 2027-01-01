//! Fingerprints from read-only DiscFs/CHD/ISO inspection of the user-supplied
//! Ace Combat 5, Over the Hedge and Shadow of the Colossus discs. Contains no
//! firmware code. SHA-256 was independently checked with host shasum -a 256.
//! These are exact identities, not a claim that all exports are implemented.
use super::{FirmwareEntry, FirmwareManifest, NativeFirmwareProfile};
const fn hash(hex: &str) -> [u8; 32] {
    let bytes = hex.as_bytes();
    assert!(bytes.len() == 64);
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (digit(bytes[i * 2]) << 4) | digit(bytes[i * 2 + 1]);
        i += 1;
    }
    out
}
const fn digit(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => panic!("invalid manifest hash"),
    }
}
const MODULES_280: [FirmwareEntry; 16] = [
    FirmwareEntry {
        name: "SYSMEM",
        version: 0x0201,
        bytes: 5305,
        sha256: hash("69a2aec0d04cc20e7d7f7c2e9ea3e121ae9f8d6e67ddfc9b5ae267cb115f8d09"),
    },
    FirmwareEntry {
        name: "LOADCORE",
        version: 0x0205,
        bytes: 10433,
        sha256: hash("116a3c273db0cd2bdb0a7c2fab897a5b935aa70d5bd8002eb8c1b812e9fca004"),
    },
    FirmwareEntry {
        name: "SIFCMD",
        version: 0x0208,
        bytes: 10529,
        sha256: hash("b3ac3f96cc9412afd2c0a2caec9cda97d1d581cf5ba25ae78e41f78edeccc9b6"),
    },
    FirmwareEntry {
        name: "SIFMAN",
        version: 0x0203,
        bytes: 5969,
        sha256: hash("652c0f3bef0108c4e1f1ed3c013b65c8e969a63ce3984ee1933dc327c7a74917"),
    },
    FirmwareEntry {
        name: "THREADMAN",
        version: 0x0203,
        bytes: 39405,
        sha256: hash("42e3e3520400ce4bb7972e72a7f07f7dac80dd3154efb67001626266e3f7d27f"),
    },
    FirmwareEntry {
        name: "IOMAN",
        version: 0x0203,
        bytes: 12545,
        sha256: hash("c088d3ed1735c8b3da07d23d6dbc0e051118f7d0e3a5c7d588c55a63b2fea2b1"),
    },
    FirmwareEntry {
        name: "MODLOAD",
        version: 0x0208,
        bytes: 18533,
        sha256: hash("4569182f67d2f6966791fdcc9c347808bd272ff53b466210d5ff9854bedac06b"),
    },
    FirmwareEntry {
        name: "FILEIO",
        version: 0x0210,
        bytes: 17909,
        sha256: hash("bc214c0e29e39e0819836fdc5bf85326caf8bc874dd9afd150f257d5ddaded90"),
    },
    FirmwareEntry {
        name: "CDVDMAN",
        version: 0x0223,
        bytes: 80773,
        sha256: hash("e6a6fa32fd069f0201de326ebe6c45f6c0d228413b298ffd8903f3e2a6dba12f"),
    },
    FirmwareEntry {
        name: "CDVDFSV",
        version: 0x0223,
        bytes: 31981,
        sha256: hash("c0ff9e9939251a252a9e6592d165a6f9d35ab8e25da2440ca646cd5c663b027a"),
    },
    FirmwareEntry {
        name: "LOADFILE",
        version: 0x0202,
        bytes: 10505,
        sha256: hash("7cf0566ae6ae93cca46b401ccaa7afc3201af2db57d3147adbe85f7f3a303725"),
    },
    FirmwareEntry {
        name: "TIMEMANI",
        version: 0x0202,
        bytes: 6085,
        sha256: hash("0508f1ebd875289fe06634aa9dea45875dd9ad7793fd0ac381312ea1bf964f3d"),
    },
    FirmwareEntry {
        name: "ROMDRV",
        version: 0x0201,
        bytes: 3881,
        sha256: hash("714e30b421be3a6e8599d4fccbe964da8ac6d3e24f0f6b4e07255ac465d250e2"),
    },
    FirmwareEntry {
        name: "EESYNC",
        version: 0x0201,
        bytes: 1545,
        sha256: hash("2038bc95a708b5dba677cbe855e88641f9356c87fbdbf21d0bed49cc45463277"),
    },
    FirmwareEntry {
        name: "SYSCLIB",
        version: 0x0203,
        bytes: 10045,
        sha256: hash("75792deb7be23184c6ff4cc81892c68a38e085cc97a41213df9c0b61eab039c2"),
    },
    FirmwareEntry {
        name: "STDIO",
        version: 0x0203,
        bytes: 3377,
        sha256: hash("c15c0974d9cb967ed2728fb2c4d8c496f1b5c62dd8264a084ff9fbe850da3b1c"),
    },
];
const MODULES_300: [FirmwareEntry; 16] = [
    FirmwareEntry {
        name: "SYSMEM",
        version: 0x0203,
        bytes: 6041,
        sha256: hash("78951a48a2e1179e41b7141a30812c73991040e716a4d04ef76782166947ec1b"),
    },
    FirmwareEntry {
        name: "LOADCORE",
        version: 0x0206,
        bytes: 10433,
        sha256: hash("f78836df50893f625746b1bc8ff0ff964c44c29e1019dcb23c0b9d1dc50b2e38"),
    },
    FirmwareEntry {
        name: "SIFCMD",
        version: 0x0208,
        bytes: 10529,
        sha256: hash("7874b008124038a4bfb70d4069c037f4ded2d0a452133233cf67df8b0066cc47"),
    },
    FirmwareEntry {
        name: "SIFMAN",
        version: 0x0203,
        bytes: 5969,
        sha256: hash("bf3a269a17f13a3eb90224ecb307a4292916eff7254a90a7aab6483d5e61fee6"),
    },
    FirmwareEntry {
        name: "THREADMAN",
        version: 0x0203,
        bytes: 39405,
        sha256: hash("d9b5c8c30173338554e637a269680c4d13c8972f6406666e386ad524ca8593d6"),
    },
    FirmwareEntry {
        name: "IOMAN",
        version: 0x0203,
        bytes: 12545,
        sha256: hash("2194e7d0eaefaea9d4e4c0c3d2e129cec08481c6c990df9e57048607847aa0d1"),
    },
    FirmwareEntry {
        name: "MODLOAD",
        version: 0x0209,
        bytes: 18565,
        sha256: hash("8a70343332d45654e4995fa6f75b5c309ef3cd37cc58db2d372f488b00e9acde"),
    },
    FirmwareEntry {
        name: "FILEIO",
        version: 0x0212,
        bytes: 19661,
        sha256: hash("270c6408794d7817c5e016dc7f0fba6df4e93db6cb31058dec480fd8270cdb42"),
    },
    FirmwareEntry {
        name: "CDVDMAN",
        version: 0x0225,
        bytes: 83053,
        sha256: hash("726fdae95c34f677b89c7489df4184901f47618ffaae168580aaa8b93977aa8a"),
    },
    FirmwareEntry {
        name: "CDVDFSV",
        version: 0x0225,
        bytes: 32653,
        sha256: hash("efff610e5865357260d55409025fd0c7d518c62be4c268b2a9923b978a1ab8e6"),
    },
    FirmwareEntry {
        name: "LOADFILE",
        version: 0x0202,
        bytes: 10505,
        sha256: hash("79dbd79942cb241af3116b9ffec425420cdfddf3529b52e8ad3ff3805a32f7a1"),
    },
    FirmwareEntry {
        name: "TIMEMANI",
        version: 0x0202,
        bytes: 6085,
        sha256: hash("603d4f54409682d538b7005e0ce396e4a993feafb04ee58d3fd7444f8fb7b291"),
    },
    FirmwareEntry {
        name: "ROMDRV",
        version: 0x0201,
        bytes: 3881,
        sha256: hash("8518392c81f6c8238bf72cc47559c7b9b4a5699449c10690649ae6dcadcf1b24"),
    },
    FirmwareEntry {
        name: "EESYNC",
        version: 0x0202,
        bytes: 1545,
        sha256: hash("65badfb985e5bba0a0356b5325181137af2d39a7d12c42061b9f19e6cd0f5452"),
    },
    FirmwareEntry {
        name: "SYSCLIB",
        version: 0x0203,
        bytes: 10045,
        sha256: hash("96e8bf4a2cb888c2d81ea7280588ae3afb17ea34802c5d9de80984715631988c"),
    },
    FirmwareEntry {
        name: "STDIO",
        version: 0x0203,
        bytes: 3377,
        sha256: hash("fcd9f4edf55578083675940da2e48e7436c19ad32b69e9910c2ed2faaf1f69ff"),
    },
];
pub(super) const MANIFESTS: [FirmwareManifest; 2] = [
    FirmwareManifest {
        profile: NativeFirmwareProfile::Ioprp280,
        image_bytes: 269889,
        image_sha256: hash("58e8ddcf97b494600bac8df81397a0b51f6dea1eacfc242d56fe2cfdc8339916"),
        modules: &MODULES_280,
    },
    FirmwareManifest {
        profile: NativeFirmwareProfile::Ioprp300,
        image_bytes: 275345,
        image_sha256: hash("02d314464c17c715d7e809297b0aba184173a98616b1fafeac27fe33fc480c82"),
        modules: &MODULES_300,
    },
];
