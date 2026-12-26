//! The cryptographic steps `HomeKit` is made of, each a thin layer over a maintained crate.

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use sha2::Sha512;
use zeroize::Zeroizing;

/// A secret of 32 bytes, wiped when dropped.
pub(crate) type Key = Zeroizing<[u8; 32]>;

/// Something didn't check out. It never says what, so an answer can't either.
#[derive(Debug)]
pub(crate) struct Refused;

pub(crate) fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, Refused> {
    let mut bytes = Zeroizing::new([0; N]);
    getrandom::fill(bytes.as_mut()).map_err(|_| Refused)?;
    Ok(bytes)
}

/// HKDF-SHA-512, which every `HomeKit` key comes from.
pub(crate) fn derive_key(secret: &[u8], salt: &str, info: &str) -> Result<Key, Refused> {
    let mut key = Key::default();
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret)
        .expand(info.as_bytes(), key.as_mut())
        .map_err(|_| Refused)?;
    Ok(key)
}

/// ChaCha20-Poly1305. `nonce` is the last 8 of its 12 bytes: a message's label, or a frame's number.
pub(crate) fn seal(key: &Key, nonce: [u8; 8], aad: &[u8], msg: &[u8]) -> Result<Vec<u8>, Refused> {
    let payload = Payload { msg, aad };
    cipher(key)
        .encrypt(&long(nonce), payload)
        .map_err(|_| Refused)
}

/// The opposite of [`seal`]. It refuses anything that was changed on the way.
pub(crate) fn open(key: &Key, nonce: [u8; 8], aad: &[u8], msg: &[u8]) -> Result<Vec<u8>, Refused> {
    let payload = Payload { msg, aad };
    cipher(key)
        .decrypt(&long(nonce), payload)
        .map_err(|_| Refused)
}

fn cipher(key: &Key) -> ChaCha20Poly1305 {
    let key: &[u8; 32] = key;
    ChaCha20Poly1305::new(key.into())
}

fn long(nonce: [u8; 8]) -> Nonce {
    let [a, b, c, d, e, f, g, h] = nonce;
    [0, 0, 0, 0, a, b, c, d, e, f, g, h].into()
}
