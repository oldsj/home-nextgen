//! What goes over the connection: a byte for the kind, three for the length, then a message.
//!
//! Once both sides have shown who they are, each message is encrypted, with its header as proof that nobody
//! changed that either. Both directions have a key of their own and count their own messages. The count is the
//! nonce, so a message that is repeated, left out, moved or changed doesn't open.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::crypto::{Key, Refused, derive_key, open, seal};

// The kinds that we use. Setup is pairing, and verify is who is who on a new connection.
pub(crate) const SETUP_START: u8 = 3;
pub(crate) const SETUP_NEXT: u8 = 4;
pub(crate) const VERIFY_START: u8 = 5;
pub(crate) const VERIFY_NEXT: u8 = 6;
pub(crate) const MESSAGE: u8 = 8;

const HEADER: usize = 4;
const TAG: usize = 16;
/// The longest message from somebody who hasn't shown yet who it is. What is needed has some hundred bytes.
const LONGEST_FROM_STRANGER: usize = 16 * 1024;
/// And from the TV itself. It says a lot about itself that we never asked for.
const LONGEST: usize = 256 * 1024;

/// A message and its kind.
type Frame = (u8, Zeroizing<Vec<u8>>);

/// The connection has ended, or can't go on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Lost;

impl From<std::io::Error> for Lost {
    fn from(_: std::io::Error) -> Self {
        Self
    }
}

impl From<Refused> for Lost {
    fn from(_: Refused) -> Self {
        Self
    }
}

struct Direction {
    key: Key,
    count: u64,
}

impl Direction {
    fn new(secret: &Key, info: &str) -> Result<Self, Refused> {
        let key = derive_key(secret.as_ref(), "", info)?;
        Ok(Self { key, count: 0 })
    }

    fn next(&mut self) -> Result<[u8; 12], Refused> {
        let [a, b, c, d, e, f, g, h] = self.count.to_le_bytes();
        self.count = self.count.checked_add(1).ok_or(Refused)?;
        Ok([a, b, c, d, e, f, g, h, 0, 0, 0, 0])
    }
}

struct Sealed {
    out: Direction,
    incoming: Direction,
}

/// Which end of the connection we are.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Client,
    #[cfg(any(test, feature = "pretend"))]
    Tv,
}

pub(crate) struct Link<S> {
    stream: S,
    received: Vec<u8>,
    sealed: Option<Sealed>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    pub(crate) fn new(stream: S) -> Self {
        Self {
            stream,
            received: Vec::new(),
            sealed: None,
        }
    }

    /// From here on everything is encrypted, with the secret that both ends agreed on.
    pub(crate) fn encrypt(&mut self, secret: &Key, end: End) -> Result<(), Refused> {
        let from_client = Direction::new(secret, "ClientEncrypt-main")?;
        let from_tv = Direction::new(secret, "ServerEncrypt-main")?;
        let (out, incoming) = match end {
            End::Client => (from_client, from_tv),
            #[cfg(any(test, feature = "pretend"))]
            End::Tv => (from_tv, from_client),
        };
        self.sealed = Some(Sealed { out, incoming });
        Ok(())
    }

    pub(crate) async fn send(&mut self, kind: u8, message: &[u8]) -> Result<(), Lost> {
        let tag = if self.sealed.is_some() { TAG } else { 0 };
        let length = u32::try_from(message.len() + tag).map_err(|_| Lost)?;
        let [0, a, b, c] = length.to_be_bytes() else {
            return Err(Lost);
        };
        let header = [kind, a, b, c];
        let mut frame = header.to_vec();
        match &mut self.sealed {
            Some(Sealed { out, .. }) => {
                let nonce = out.next()?;
                frame.extend(seal(&out.key, nonce, &header, message)?);
            }
            None => frame.extend(message),
        }
        self.stream.write_all(&frame).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// The next message and its kind. Nothing gets lost when the caller stops waiting. After an error the
    /// connection can't go on.
    pub(crate) async fn receive(&mut self) -> Result<Frame, Lost> {
        loop {
            if let Some((kind, message)) = self.next()? {
                // A frame with nothing in it isn't encrypted, so it can't mean anything.
                if message.is_empty() {
                    continue;
                }
                return Ok((kind, message));
            }
            self.received.reserve(1024);
            if self.stream.read_buf(&mut self.received).await? == 0 {
                return Err(Lost);
            }
        }
    }

    /// The first whole frame of what came in, if there is one.
    fn next(&mut self) -> Result<Option<Frame>, Lost> {
        let Some((&header, rest)) = self.received.split_first_chunk::<HEADER>() else {
            return Ok(None);
        };
        let [kind, a, b, c] = header;
        let length = usize::try_from(u32::from_be_bytes([0, a, b, c])).map_err(|_| Lost)?;
        let longest = match self.sealed {
            Some(_) => LONGEST,
            None => LONGEST_FROM_STRANGER,
        };
        if length > longest {
            return Err(Lost);
        }
        let Some(body) = rest.get(..length) else {
            return Ok(None);
        };
        let message = match &mut self.sealed {
            Some(Sealed { incoming, .. }) if length > 0 => {
                let nonce = incoming.next()?;
                open(&incoming.key, nonce, &header, body)?
            }
            _ => Zeroizing::new(body.to_vec()),
        };
        self.received.drain(..HEADER + length);
        Ok(Some((kind, message)))
    }
}
