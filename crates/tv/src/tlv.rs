//! TLV8, the format of the pairing messages: a type byte, a length byte, then the value.
//! A value over 255 bytes goes in several items of the same type, all but the last of them full.

use zeroize::Zeroizing;

pub(crate) const METHOD: u8 = 0;
pub(crate) const IDENTIFIER: u8 = 1;
pub(crate) const SALT: u8 = 2;
pub(crate) const PUBLIC_KEY: u8 = 3;
pub(crate) const PROOF: u8 = 4;
pub(crate) const ENCRYPTED: u8 = 5;
pub(crate) const STATE: u8 = 6;
pub(crate) const ERROR: u8 = 7;
pub(crate) const SIGNATURE: u8 = 10;
/// Apple's own: something about the device, such as its name.
pub(crate) const ABOUT: u8 = 17;

pub(crate) struct Tlv(Vec<(u8, Vec<u8>)>);

impl Tlv {
    /// `None` when an item is cut off, or when a type comes back: nothing we receive has one twice.
    pub(crate) fn parse(mut rest: &[u8]) -> Option<Self> {
        let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut unfinished = false;
        while let Some((&[kind, length], after)) = rest.split_first_chunk() {
            let (value, after) = after.split_at_checked(length.into())?;
            let more = unfinished && items.last().is_some_and(|(last, _)| *last == kind);
            match items.iter_mut().find(|(seen, _)| *seen == kind) {
                Some((_, whole)) if more => whole.extend(value),
                Some(_) => return None,
                None => items.push((kind, value.to_vec())),
            }
            unfinished = length == u8::MAX;
            rest = after;
        }
        rest.is_empty().then_some(Self(items))
    }

    pub(crate) fn get(&self, kind: u8) -> Option<&[u8]> {
        let (_, value) = self.0.iter().find(|(seen, _)| *seen == kind)?;
        Some(value)
    }

    /// A value that must be one byte.
    pub(crate) fn byte(&self, kind: u8) -> Option<u8> {
        match self.get(kind)? {
            &[byte] => Some(byte),
            _ => None,
        }
    }

    /// A value that must be 32 bytes: every key is.
    pub(crate) fn key(&self, kind: u8) -> Option<[u8; 32]> {
        self.get(kind)?.try_into().ok()
    }
}

pub(crate) fn encode(items: &[(u8, &[u8])]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::new());
    for (kind, value) in items {
        if value.is_empty() {
            out.extend([*kind, 0]);
        }
        for part in value.chunks(u8::MAX.into()) {
            out.extend([*kind, u8::try_from(part.len()).unwrap_or(u8::MAX)]);
            out.extend(part);
        }
    }
    out
}
