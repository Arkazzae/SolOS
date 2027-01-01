//! Injected host entropy and modeled per-console KIRK CMD5/8 key.
//! This key is not a claim to read a PSP fuse or the host machine's hardware ID.
use std::fmt;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Bounds,
    Backend(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(f, "console crypto host service is unavailable"),
            Self::Bounds => write!(f, "console entropy request exceeds 4096 bytes"),
            Self::Backend(s) => write!(f, "console crypto host service: {s}"),
        }
    }
}
impl std::error::Error for Error {}
pub trait Host: fmt::Debug + Send {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Error>;
    /// AES-128 key used for the virtual console's KIRK CMD5/8 path, not a
    /// network/device identity or a per-game savedata key.
    fn per_console_key(&mut self) -> Result<[u8; 16], Error>;
}
#[derive(Default)]
pub struct ConsoleCrypto {
    host: Option<Box<dyn Host>>,
}
impl fmt::Debug for ConsoleCrypto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsoleCrypto")
            .field("attached", &self.host.is_some())
            .finish()
    }
}
impl ConsoleCrypto {
    pub fn attach(&mut self, host: Box<dyn Host>) {
        self.host = Some(host);
    }
    pub fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Error> {
        if out.len() > 4096 {
            return Err(Error::Bounds);
        }
        let host = self.host.as_mut().ok_or(Error::Unavailable)?;
        let mut staged = vec![0; out.len()];
        host.fill_random(&mut staged)?;
        out.copy_from_slice(&staged);
        Ok(())
    }
    pub fn nonce96(&mut self) -> Result<[u8; 12], Error> {
        let mut nonce = [0; 12];
        self.fill_random(&mut nonce)?;
        Ok(nonce)
    }
    pub fn per_console_key(&mut self) -> Result<[u8; 16], Error> {
        self.host
            .as_mut()
            .ok_or(Error::Unavailable)?
            .per_console_key()
    }
}
