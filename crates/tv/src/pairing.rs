//! Who is who: setup, once, with the code on the TV's screen, and verify, on every connection. This is plain
//! logic: bytes in, bytes out, no network. It is `HomeKit`'s, which Apple uses for this too.

use ed25519_dalek::{Signer, SigningKey};
use x25519_dalek::StaticSecret;
use zeroize::Zeroizing;

use crate::{
    Error, Why,
    crypto::{
        Key, Refused, agree, check_signature, derive_key, label, one_time_key, open, random, seal,
    },
    keys::{Keys, id, push_hex},
    opack,
    srp::{Guess, Hash, Problem},
    tlv::{self, Tlv},
};

type Message = Zeroizing<Vec<u8>>;

/// An answer in setup. Error 2 is about the code only right after we proved that we know it.
fn setup_answer(answer: &[u8], state: u8, refused: Error) -> Result<Tlv, Error> {
    let answer = Tlv::parse(answer).ok_or(Error::Odd)?;
    match answer.get(tlv::ERROR) {
        None if answer.byte(tlv::STATE) == Some(state) => Ok(answer),
        None => Err(Error::Odd),
        // Too many wrong codes, or somebody else is pairing.
        Some([3 | 5 | 7]) => Err(Error::Later),
        Some([2]) => Err(refused),
        Some(_) => Err(Error::Refused),
    }
}

impl From<Refused> for Error {
    fn from(_: Refused) -> Self {
        Self::Odd
    }
}

pub(crate) fn setup_start() -> Message {
    tlv::encode(&[(tlv::METHOD, &[0]), (tlv::STATE, &[1])])
}

/// The TV shows its code, and this is what it needs to check ours.
pub(crate) struct Challenge {
    salt: Vec<u8>,
    public: Vec<u8>,
}

impl Challenge {
    pub(crate) fn read(answer: &[u8]) -> Result<Self, Error> {
        let answer = setup_answer(answer, 2, Error::Refused)?;
        let part = |kind| answer.get(kind).map(<[u8]>::to_vec).ok_or(Error::Odd);
        Ok(Self {
            salt: part(tlv::SALT)?,
            public: part(tlv::PUBLIC_KEY)?,
        })
    }

    pub(crate) fn answer(&self, code: &str) -> Result<(Message, Guess), Error> {
        let guess =
            Guess::new(code, &self.salt, &self.public).map_err(|problem| match problem {
                Problem::Odd => Error::Odd,
                Problem::TryAgain => Error::TryAgain,
            })?;
        let message = tlv::encode(&[
            (tlv::STATE, &[3]),
            (tlv::PUBLIC_KEY, &guess.public),
            (tlv::PROOF, guess.proof.as_ref()),
        ]);
        Ok((message, guess))
    }
}

/// The TV knows the code, so it is the one whose screen we read it from. What is left is the keys.
pub(crate) struct Exchange {
    /// K of SRP.
    secret: Hash,
    our_id: String,
    our_key: SigningKey,
}

impl Exchange {
    pub(crate) fn start(guess: Guess, answer: &[u8], name: &str) -> Result<(Message, Self), Error> {
        let answer = setup_answer(answer, 4, Error::WrongCode)?;
        let proof = answer.get(tlv::PROOF).ok_or(Error::Odd)?;
        let secret = guess.check(proof)?;
        let exchange = Self {
            secret,
            our_id: new_id()?,
            our_key: SigningKey::from_bytes(&*random()?),
        };
        let ours = exchange.key(
            "Pair-Setup-Controller-Sign-Salt",
            "Pair-Setup-Controller-Sign-Info",
        )?;
        let public = exchange.our_key.verifying_key().to_bytes();
        let signed = Zeroizing::new([ours.as_ref(), exchange.our_id.as_bytes(), &public].concat());
        let items = tlv::encode(&[
            (tlv::IDENTIFIER, exchange.our_id.as_bytes()),
            (tlv::PUBLIC_KEY, &public),
            (tlv::SIGNATURE, &exchange.our_key.sign(&signed).to_bytes()),
            (
                tlv::ABOUT,
                &opack::encode(&opack::map([("name", opack::Value::Text(name))])),
            ),
        ]);
        let sealed = seal(&exchange.session()?, label(*b"PS-Msg05"), b"", &items)?;
        let message = tlv::encode(&[(tlv::STATE, &[5]), (tlv::ENCRYPTED, &sealed)]);
        Ok((message, exchange))
    }

    fn key(&self, salt: &str, info: &str) -> Result<Key, Refused> {
        derive_key(self.secret.as_ref(), salt, info)
    }

    fn session(&self) -> Result<Key, Refused> {
        self.key("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info")
    }

    pub(crate) fn finish(self, answer: &[u8]) -> Result<Keys, Error> {
        let answer = setup_answer(answer, 6, Error::Refused)?;
        let sealed = answer.get(tlv::ENCRYPTED).ok_or(Error::Odd)?;
        let items = open(&self.session()?, label(*b"PS-Msg06"), b"", sealed)?;
        let items = Tlv::parse(&items).ok_or(Error::Odd)?;
        let tv_id = items.get(tlv::IDENTIFIER).ok_or(Error::Odd)?;
        let tv_key = items.key(tlv::PUBLIC_KEY).ok_or(Error::Odd)?;
        let theirs = self.key(
            "Pair-Setup-Accessory-Sign-Salt",
            "Pair-Setup-Accessory-Sign-Info",
        )?;
        let signature = items.get(tlv::SIGNATURE);
        check_signature(&tv_key, &[theirs.as_ref(), tv_id, &tv_key], signature)?;
        Ok(Keys {
            our_id: self.our_id,
            our_key: self.our_key,
            tv_id: id(tv_id).ok_or(Error::Odd)?,
            tv_key,
        })
    }
}

/// A random UUID, like those of Apple's devices.
fn new_id() -> Result<String, Refused> {
    let mut bytes = *random::<16>()?;
    let [_, _, _, _, _, _, version, _, variant, ..] = &mut bytes;
    *version = *version & 0x0f | 0x40;
    *variant = *variant & 0x3f | 0x80;
    let mut text = String::new();
    for (at, byte) in bytes.iter().enumerate() {
        if matches!(at, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        push_hex(&mut text, &[*byte]);
    }
    Ok(text)
}

/// Verify, on a new connection. The TV goes first: until it has shown that it is the one we paired with, it learns
/// nothing about us.
pub(crate) struct Verify {
    secret: StaticSecret,
    public: [u8; 32],
}

impl From<Refused> for Why {
    fn from(_: Refused) -> Self {
        Self::Odd
    }
}

/// Error 2 means that the TV doesn't know us, but only `forgotten` says whether it can mean that already.
fn verify_answer(answer: &[u8], state: u8, forgotten: Why) -> Result<Tlv, Why> {
    let answer = Tlv::parse(answer).ok_or(Why::Odd)?;
    match answer.get(tlv::ERROR) {
        None if answer.byte(tlv::STATE) == Some(state) => Ok(answer),
        None => Err(Why::Odd),
        Some([2]) => Err(forgotten),
        Some(_) => Err(Why::Refused),
    }
}

impl Verify {
    pub(crate) fn start() -> Result<(Message, Self), Why> {
        let (secret, public) = one_time_key()?;
        let message = tlv::encode(&[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &public)]);
        Ok((message, Self { secret, public }))
    }

    /// Our own proof, and the secret of this connection. Nobody who listens can work that out later, even with
    /// the keys of both sides.
    pub(crate) fn prove(self, keys: &Keys, answer: &[u8]) -> Result<(Message, Key), Why> {
        // Whoever this is hasn't shown who it is, and we haven't said who we are. So it can't know that we aren't
        // paired, and nobody should pair again because a stranger says so.
        let answer = verify_answer(answer, 2, Why::Refused)?;
        let theirs = answer.key(tlv::PUBLIC_KEY).ok_or(Why::Odd)?;
        let sealed = answer.get(tlv::ENCRYPTED).ok_or(Why::Odd)?;
        let secret = agree(&self.secret, theirs)?;
        let key = derive_key(
            secret.as_ref(),
            "Pair-Verify-Encrypt-Salt",
            "Pair-Verify-Encrypt-Info",
        )?;

        let items = open(&key, label(*b"PV-Msg02"), b"", sealed)?;
        let items = Tlv::parse(&items).ok_or(Why::Odd)?;
        let tv = items.get(tlv::IDENTIFIER).ok_or(Why::Odd)?;
        if tv != keys.tv_id.as_bytes() {
            return Err(Why::AnotherTv);
        }
        let signature = items.get(tlv::SIGNATURE);
        check_signature(&keys.tv_key, &[&theirs, tv, &self.public], signature)
            .map_err(|_| Why::AnotherTv)?;

        let us = keys.our_id.as_bytes();
        let signature = keys.our_key.sign(&[&self.public, us, &theirs].concat());
        let items = tlv::encode(&[
            (tlv::IDENTIFIER, us),
            (tlv::SIGNATURE, &signature.to_bytes()),
        ]);
        let sealed = seal(&key, label(*b"PV-Msg03"), b"", &items)?;
        let message = tlv::encode(&[(tlv::STATE, &[3]), (tlv::ENCRYPTED, &sealed)]);
        Ok((message, secret))
    }

    /// Whether the TV takes our proof. By now it has shown who it is, but this answer isn't signed. So somebody in
    /// the middle of the connection can still say that we have to pair again. Pairing would need the code on the TV.
    pub(crate) fn accepted(answer: &[u8]) -> Result<(), Why> {
        verify_answer(answer, 4, Why::NotPaired).map(|_| ())
    }
}
