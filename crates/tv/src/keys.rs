//! What a pairing leaves behind: who we are for that TV, and who it is for us.

use ed25519_dalek::SigningKey;
use zeroize::Zeroizing;

/// The keys of one pairing. **Whoever has them can do more than ask:** a TV lets everybody that it is paired with
/// press buttons too. So they belong in a file that only its owner may read.
///
/// They are wiped from memory when dropped, and have no `Debug`, so that they can't end up in a log.
#[derive(Clone)]
pub struct Keys {
    /// Our name for the TV, made at pairing. It isn't the one that people see.
    pub(crate) our_id: String,
    pub(crate) our_key: SigningKey,
    pub(crate) tv_id: String,
    pub(crate) tv_key: [u8; 32],
}

const FORMAT: &str = "tv1";

impl Keys {
    /// One line of text, for the caller to keep.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        let ours = Zeroizing::new(self.our_key.to_bytes());
        // As long as it gets, so that no half of it is left behind when it grows.
        let mut text = Zeroizing::new(String::with_capacity(4 * 64 + 2 * 128));
        text.push_str(FORMAT);
        text.push(' ');
        text.push_str(&self.our_id);
        text.push(' ');
        push_hex(&mut text, ours.as_ref());
        text.push(' ');
        text.push_str(&self.tv_id);
        text.push(' ');
        push_hex(&mut text, &self.tv_key);
        text
    }

    /// `None` when it isn't what [`Self::to_text`] gave.
    #[must_use]
    pub fn from_text(text: &str) -> Option<Self> {
        let mut words = text.trim_end().split(' ');
        let mut word = || words.next();
        if word()? != FORMAT {
            return None;
        }
        let our_id = id(word()?.as_bytes())?;
        let our_key = SigningKey::from_bytes(&*unhex(word()?)?);
        let tv_id = id(word()?.as_bytes())?;
        let tv_key = *unhex(word()?)?;
        let keys = Self {
            our_id,
            our_key,
            tv_id,
            tv_key,
        };
        words.next().is_none().then_some(keys)
    }
}

/// An ID as both sides use them: a UUID, or something like it.
pub(crate) fn id(bytes: &[u8]) -> Option<String> {
    let fine = (1..=64).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_graphic);
    str::from_utf8(bytes)
        .ok()
        .filter(|_| fine)
        .map(str::to_owned)
}

pub(crate) fn push_hex(text: &mut String, bytes: &[u8]) {
    for byte in bytes {
        for digit in [byte >> 4, byte & 0x0f] {
            text.extend(char::from_digit(digit.into(), 16));
        }
    }
}

fn unhex(text: &str) -> Option<Zeroizing<[u8; 32]>> {
    let mut bytes = Zeroizing::new([0; 32]);
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if pairs.len() != bytes.len() || !rest.is_empty() {
        return None;
    }
    for (byte, digits) in bytes.iter_mut().zip(pairs) {
        for digit in digits {
            let digit = char::from(*digit).to_digit(16)?;
            *byte = *byte << 4 | u8::try_from(digit).ok()?;
        }
    }
    Some(bytes)
}
