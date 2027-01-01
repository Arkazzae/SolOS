//! Unix host backend for the virtual console's crypto inputs. The identity file
//! belongs outside the guest Memory Stick root and is not a PSP fuse dump.
use crate::console_crypto::{Error, Host};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub struct ConsoleCryptoHost {
    random: File,
    key: [u8; 16],
    identity: PathBuf,
}
impl fmt::Debug for ConsoleCryptoHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsoleCryptoHost")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}
fn backend(error: std::io::Error) -> Error {
    Error::Backend(error.to_string())
}
impl ConsoleCryptoHost {
    /// `stick_root` must already exist. `identity` is a host configuration path,
    /// never derived from a guest pathname; its parent must already exist too.
    pub fn open(stick_root: impl AsRef<Path>, identity: impl AsRef<Path>) -> Result<Self, Error> {
        let stick = stick_root.as_ref().canonicalize().map_err(backend)?;
        let identity = identity.as_ref();
        let parent = identity
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize().map_err(backend)?;
        if parent.starts_with(&stick) {
            return Err(Error::Backend(
                "console identity must be outside the guest Memory Stick root".into(),
            ));
        }
        let leaf = identity
            .file_name()
            .ok_or_else(|| Error::Backend("console identity needs a filename".into()))?;
        let identity = parent.join(leaf);
        let mut random = File::open("/dev/urandom").map_err(backend)?;
        let mut key = [0; 16];
        match fs::symlink_metadata(&identity) {
            Ok(meta) => {
                if !meta.is_file() || meta.file_type().is_symlink() || meta.len() != 16 {
                    return Err(Error::Backend(
                        "console identity must be a regular 16-byte file".into(),
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(Error::Backend(
                            "console identity must not be hard linked".into(),
                        ));
                    }
                }
                let mut file = File::open(&identity).map_err(backend)?;
                let opened = file.metadata().map_err(backend)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if opened.ino() != meta.ino() || opened.dev() != meta.dev() {
                        return Err(Error::Backend(
                            "console identity changed while opening".into(),
                        ));
                    }
                }
                if opened.len() != 16 {
                    return Err(Error::Backend("console identity changed size".into()));
                }
                file.read_exact(&mut key).map_err(backend)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                random.read_exact(&mut key).map_err(backend)?;
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options.open(&identity).map_err(backend)?;
                file.write_all(&key)
                    .and_then(|()| file.sync_all())
                    .map_err(backend)?;
            }
            Err(e) => return Err(backend(e)),
        }
        Ok(Self {
            random,
            key,
            identity,
        })
    }
}
impl Host for ConsoleCryptoHost {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Error> {
        self.random.read_exact(out).map_err(backend)
    }
    fn per_console_key(&mut self) -> Result<[u8; 16], Error> {
        Ok(self.key)
    }
}
