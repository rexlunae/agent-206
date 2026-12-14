//! Files a sealed environment's gateway keeps outside its encrypted
//! database (ENV-003, ENV-006). Each file is XChaCha20-Poly1305 under a key
//! derived from the environment's store key, with a fresh random 192-bit
//! nonce per write and the file's stored name as associated data, so a file
//! moved under another name fails to open. Names are keyed hashes, so they
//! reveal nothing about what a file holds, not even a public digest.
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, OsRng, Payload},
};
use hmac::Mac;
use sha2::Sha256;
use zeroize::Zeroizing;

/// The length of the nonce stored before each sealed file's ciphertext.
const NONCE: usize = 24;

/// Why a sealed file could not be sealed or opened.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("a sealed file failed authentication: it is corrupted or not this environment's")]
    Corrupted,
    #[error("could not seal a file")]
    Seal,
}

/// Seals and opens one environment's files.
pub struct Sealer {
    files: XChaCha20Poly1305,
    names: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer([REDACTED])")
    }
}

impl Sealer {
    /// Derive the file and name keys from a store key's bytes.
    pub fn new(store_key: &[u8]) -> Self {
        let hkdf = hkdf::Hkdf::<Sha256>::new(Some(b"agent206 sealed environment"), store_key);
        let mut files = Zeroizing::new([0u8; 32]);
        let mut names = Zeroizing::new([0u8; 32]);
        // Output lengths of 32 bytes are always within HKDF-SHA256's limit.
        hkdf.expand(b"file contents", &mut *files).ignore_len();
        hkdf.expand(b"file names", &mut *names).ignore_len();
        Self {
            files: XChaCha20Poly1305::new((&*files).into()),
            names,
        }
    }

    /// The name a file called `name` is stored under: a keyed hash, as hex.
    pub fn name(&self, name: &str) -> String {
        // HMAC accepts a key of any length.
        let Ok(mut mac) = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&*self.names) else {
            unreachable!("HMAC takes keys of any length")
        };
        mac.update(name.as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// `plain` sealed for storage under `stored_name`.
    pub fn seal(&self, stored_name: &str, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = self
            .files
            .encrypt(
                &nonce,
                Payload {
                    msg: plain,
                    aad: stored_name.as_bytes(),
                },
            )
            .map_err(|_| SealError::Seal)?;
        let mut out = Vec::with_capacity(NONCE + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend(sealed);
        Ok(out)
    }

    /// The plaintext of a file stored under `stored_name`, if it
    /// authenticates.
    pub fn open(&self, stored_name: &str, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        let (nonce, body) = sealed.split_at_checked(NONCE).ok_or(SealError::Corrupted)?;
        self.files
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: body,
                    aad: stored_name.as_bytes(),
                },
            )
            .map_err(|_| SealError::Corrupted)
    }
}

trait IgnoreLen {
    fn ignore_len(self);
}
impl IgnoreLen for Result<(), hkdf::InvalidLength> {
    /// Only an output longer than 255 hash lengths is refused; ours are 32
    /// bytes.
    fn ignore_len(self) {
        debug_assert!(self.is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealer() -> Sealer {
        Sealer::new(uuid::Uuid::new_v4().as_bytes())
    }

    /// ENV-006: sealed files authenticate, carry a fresh nonce each time,
    /// and open only under their own name and key.
    #[test]
    fn files_round_trip_and_refuse_tampering() {
        let sealer = sealer();
        let plain = uuid::Uuid::new_v4().to_string().into_bytes();
        let name = sealer.name("a");
        let once = sealer.seal(&name, &plain).unwrap();
        let twice = sealer.seal(&name, &plain).unwrap();
        assert_ne!(once, twice);
        assert!(!once.windows(plain.len()).any(|w| w == plain));
        assert_eq!(sealer.open(&name, &once).unwrap(), plain);
        let mut flipped = once.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        assert!(matches!(
            sealer.open(&name, &flipped),
            Err(SealError::Corrupted)
        ));
        assert!(matches!(
            sealer.open(&sealer.name("b"), &once),
            Err(SealError::Corrupted)
        ));
        assert!(matches!(
            super::tests::sealer().open(&name, &once),
            Err(SealError::Corrupted)
        ));
        assert!(matches!(
            sealer.open(&name, &[0; 3]),
            Err(SealError::Corrupted)
        ));
    }

    /// Names are stable for one key, differ between keys and do not show
    /// the name they stand for.
    #[test]
    fn names_are_keyed() {
        let (a, b) = (sealer(), sealer());
        assert_eq!(a.name("x"), a.name("x"));
        assert_ne!(a.name("x"), b.name("x"));
        assert_ne!(a.name("x"), a.name("y"));
        assert_eq!(a.name("x").len(), 64);
        assert!(!a.name("visible").contains("visible"));
        assert_eq!(format!("{a:?}"), "Sealer([REDACTED])");
    }
}
