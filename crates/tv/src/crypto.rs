//! The cryptographic steps, each a thin layer over a maintained crate.

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use ed25519_dalek::{Signature, VerifyingKey};
use hkdf::Hkdf;
use sha2::Sha512;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

/// A secret of 32 bytes, wiped when dropped.
pub(crate) type Key = Zeroizing<[u8; 32]>;

/// Something didn't check out.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refused;

pub(crate) fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, Refused> {
    let mut bytes = Zeroizing::new([0; N]);
    getrandom::fill(bytes.as_mut()).map_err(|_| Refused)?;
    Ok(bytes)
}

/// HKDF-SHA-512, which every key here comes from.
pub(crate) fn derive_key(secret: &[u8], salt: &str, info: &str) -> Result<Key, Refused> {
    let mut key = Key::default();
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret)
        .expand(info.as_bytes(), key.as_mut())
        .map_err(|_| Refused)?;
    Ok(key)
}

/// The nonce of a pairing message is its label.
pub(crate) fn label(name: [u8; 8]) -> [u8; 12] {
    let [a, b, c, d, e, f, g, h] = name;
    [0, 0, 0, 0, a, b, c, d, e, f, g, h]
}

/// ChaCha20-Poly1305. `aad` isn't secret, but can't be changed either.
pub(crate) fn seal(key: &Key, nonce: [u8; 12], aad: &[u8], msg: &[u8]) -> Result<Vec<u8>, Refused> {
    cipher(key)
        .encrypt(&nonce.into(), Payload { msg, aad })
        .map_err(|_| Refused)
}

/// The opposite of [`seal`]. It refuses anything that was changed on the way.
pub(crate) fn open(
    key: &Key,
    nonce: [u8; 12],
    aad: &[u8],
    msg: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Refused> {
    cipher(key)
        .decrypt(&nonce.into(), Payload { msg, aad })
        .map(Zeroizing::new)
        .map_err(|_| Refused)
}

fn cipher(key: &Key) -> ChaCha20Poly1305 {
    let key: &[u8; 32] = key;
    ChaCha20Poly1305::new(key.into())
}

/// Whether the owner of `key` signed these parts, one after the other.
pub(crate) fn check_signature(
    key: &[u8; 32],
    parts: &[&[u8]],
    signature: Option<&[u8]>,
) -> Result<(), Refused> {
    let signature = signature.and_then(|bytes| Signature::from_slice(bytes).ok());
    let key = VerifyingKey::from_bytes(key).map_err(|_| Refused)?;
    key.verify_strict(&Zeroizing::new(parts.concat()), &signature.ok_or(Refused)?)
        .map_err(|_| Refused)
}

/// A new key for one connection, and its public half.
pub(crate) fn one_time_key() -> Result<(StaticSecret, [u8; 32]), Refused> {
    let secret = StaticSecret::from(*random::<32>()?);
    let public = PublicKey::from(&secret).to_bytes();
    Ok((secret, public))
}

/// X25519: a secret that only the two sides of one connection have.
pub(crate) fn agree(ours: &StaticSecret, theirs: [u8; 32]) -> Result<Key, Refused> {
    let secret = ours.diffie_hellman(&PublicKey::from(theirs));
    // With one of the few keys of low order it would be 0, whoever we are.
    if !secret.was_contributory() {
        return Err(Refused);
    }
    Ok(Zeroizing::new(secret.to_bytes()))
}
