//! The encryption of a session: frames of up to 1024 bytes, each with its length in front and a tag behind.
//! Both directions have their own key and count their own frames. The count is the nonce, so a frame that is
//! repeated, left out, moved or changed doesn't open.

use crate::crypto::{Key, Refused, derive_key, open, seal};

const LARGEST: usize = 1024;
const TAG: usize = 16;

/// One direction.
pub(crate) struct Direction {
    key: Key,
    count: u64,
}

impl Direction {
    /// From the shared secret of pair-verify. "Read" and "write" are the controller's words.
    pub(crate) fn to_controller(secret: &[u8]) -> Result<Self, Refused> {
        let key = derive_key(secret, "Control-Salt", "Control-Read-Encryption-Key")?;
        Ok(Self { key, count: 0 })
    }

    pub(crate) fn from_controller(secret: &[u8]) -> Result<Self, Refused> {
        let key = derive_key(secret, "Control-Salt", "Control-Write-Encryption-Key")?;
        Ok(Self { key, count: 0 })
    }

    fn next(&mut self) -> Result<[u8; 8], Refused> {
        let nonce = self.count.to_le_bytes();
        self.count = self.count.checked_add(1).ok_or(Refused)?;
        Ok(nonce)
    }

    pub(crate) fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, Refused> {
        let mut frames = Vec::with_capacity(plain.len() + (plain.len() / LARGEST + 1) * (2 + TAG));
        for part in plain.chunks(LARGEST) {
            let length = u16::try_from(part.len())
                .map_err(|_| Refused)?
                .to_le_bytes();
            let nonce = self.next()?;
            frames.extend(length);
            frames.extend(seal(&self.key, nonce, &length, part)?);
        }
        Ok(frames)
    }

    /// Moves every whole frame from `received` to `plain`. After an error the session can't go on.
    pub(crate) fn open(
        &mut self,
        received: &mut Vec<u8>,
        plain: &mut Vec<u8>,
    ) -> Result<(), Refused> {
        let mut used = 0;
        while let Some((length, rest)) = received
            .get(used..)
            .and_then(<[u8]>::split_first_chunk::<2>)
        {
            let size = usize::from(u16::from_le_bytes(*length));
            if size == 0 || size > LARGEST {
                return Err(Refused);
            }
            let Some(sealed) = rest.get(..size + TAG) else {
                break;
            };
            let nonce = self.next()?;
            plain.extend(open(&self.key, nonce, length, sealed)?);
            used += length.len() + sealed.len();
        }
        received.drain(..used);
        Ok(())
    }
}
