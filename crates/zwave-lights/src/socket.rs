//! As much of WebSocket (RFC 6455) as this program needs, and no connection of its own.
//!
//! It is ours because it is small, and because a library doesn't do this: the first answer, with the codes of every
//! lock in it, goes into one piece of memory, and that is wiped.

use tokio::io::{AsyncRead, AsyncReadExt as _};
use zeroize::Zeroizing;

use crate::line::Problem;

const MAX_HEAD: usize = 4 * 1024;

pub const TEXT: u8 = 1;
const CLOSE: u8 = 8;
pub const PING: u8 = 9;
const PONG: u8 = 10;
/// Says that a message ends with this piece.
const LAST: u8 = 0x80;
const MASKED: u8 = 0x80;

/// The first thing to say. The key only shows that the other side speaks WebSocket. It is the one from the
/// standard, and so is the answer to it.
pub const HELLO: &[u8] =
    b"GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

/// Reads the answer to [`HELLO`], and not one byte more.
pub async fn greeted(reader: &mut (impl AsyncRead + Unpin)) -> Result<(), Problem> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err(Problem::Odd);
        }
        head.push(reader.read_u8().await?);
    }
    let head = String::from_utf8(head).map_err(|_| Problem::Odd)?;
    let right = |line: &str| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == ACCEPT
        })
    };
    if head.starts_with("HTTP/1.1 101 ") && head.lines().any(right) {
        Ok(())
    } else {
        Err(Problem::Odd)
    }
}

/// Packs a short message. Each has a mask, which the standard wants from a client.
pub fn pack(kind: u8, text: &[u8]) -> Result<Vec<u8>, Problem> {
    let mut mask = [0; 4];
    getrandom::fill(&mut mask).map_err(|_| Problem::Odd)?;
    let length = u16::try_from(text.len()).map_err(|_| Problem::Odd)?;
    let mut all = vec![LAST | kind];
    match u8::try_from(length) {
        Ok(length @ ..126) => all.push(MASKED | length),
        _ => {
            all.push(MASKED | 126);
            all.extend(length.to_be_bytes());
        }
    }
    all.extend(mask);
    all.extend(
        text.iter()
            .zip(mask.iter().cycle())
            .map(|(it, mask)| it ^ mask),
    );
    Ok(all)
}

/// Something that came in.
pub enum Heard {
    /// It is wiped when nobody needs it any more.
    Text(Zeroizing<Vec<u8>>),
    Pong(u32),
}

/// The next message. Its memory is asked for once, and only after a look at its length, so that nothing of it is
/// left somewhere else. Dropped halfway, it loses the place, and then the connection is of no more use.
pub async fn next(reader: &mut (impl AsyncRead + Unpin), max: usize) -> Result<Heard, Problem> {
    loop {
        let [first, second] = reader.read_u16().await?.to_be_bytes();
        // The radio program sends each message in one piece, and never with a mask.
        let kind = first ^ LAST;
        if second & MASKED != 0 || !matches!(kind, TEXT | CLOSE | PING | PONG) {
            return Err(Problem::Odd);
        }
        let length = match second {
            126 => u64::from(reader.read_u16().await?),
            127 => reader.read_u64().await?,
            length => u64::from(length),
        };
        let length = usize::try_from(length).ok().filter(|length| *length <= max);
        let mut text = Zeroizing::new(vec![0; length.ok_or(Problem::Odd)?]);
        reader.read_exact(&mut text).await?;
        match kind {
            TEXT => return Ok(Heard::Text(text)),
            CLOSE => return Err(Problem::Gone),
            PONG => {
                let number = text.as_slice().try_into().map_err(|_| Problem::Odd)?;
                return Ok(Heard::Pong(u32::from_be_bytes(number)));
            }
            // It never asks. If it did, it would hang up without an answer, and we would start anew.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read(mut bytes: &[u8]) -> Result<Heard, Problem> {
        next(&mut bytes, 1000).await
    }

    fn frame(first: u8, length: &[u8], text: &[u8]) -> Vec<u8> {
        [&[first], length, text].concat()
    }

    #[tokio::test]
    async fn takes_only_whole_messages_of_the_right_size() {
        let long = [b'a'; 1001];
        // Each of the three ways to write a length.
        let eight = |length: u64| [&[127][..], &length.to_be_bytes()].concat();
        for (length, many) in [
            (vec![125], 125),
            (vec![126, 0, 126], 126),
            (vec![126, 3, 232], 1000),
            (eight(1000), 1000),
        ] {
            let heard = read(&frame(0x81, &length, &long[..many])).await;
            assert!(matches!(heard, Ok(Heard::Text(text)) if text.len() == many));
        }
        for (bytes, why) in [
            // Longer than it may be: that is refused before there is any memory for it.
            (frame(0x81, &[126, 3, 233], &long), Problem::Odd),
            (frame(0x81, &eight(1001), &long), Problem::Odd),
            (frame(0x81, &eight(1 << 40), b""), Problem::Odd),
            (frame(0x81, &eight(u64::MAX), b""), Problem::Odd),
            (frame(0x8A, &[126, 255, 255], &long), Problem::Odd),
            // In pieces: the first, one in the middle and the last.
            (frame(0x01, &[2], b"{}"), Problem::Odd),
            (frame(0x00, &[2], b"{}"), Problem::Odd),
            (frame(0x80, &[2], b"{}"), Problem::Odd),
            // With a mask, as bytes, and with bits that mean nothing here.
            (frame(0x81, &[0x82, 1, 2, 3, 4], b"{}"), Problem::Odd),
            (frame(0x82, &[2], b"{}"), Problem::Odd),
            (frame(0xC1, &[2], b"{}"), Problem::Odd),
            (frame(0x8F, &[2], b"{}"), Problem::Odd),
            // A pong that isn't an answer to ours.
            (frame(0x8A, &[2], b"{}"), Problem::Odd),
            // The end: said, and in the middle of everything.
            (frame(0x88, &[2, 3, 232], b""), Problem::Gone),
            (frame(0x81, &[9], b"{}"), Problem::Gone),
            (frame(0x81, &[127, 0, 0], b""), Problem::Gone),
            (vec![0x81], Problem::Gone),
            (vec![], Problem::Gone),
        ] {
            assert_eq!(
                read(&bytes).await.err(),
                Some(why),
                "{:?}",
                &bytes[..bytes.len().min(12)]
            );
        }
        // A ping in between is no message.
        let after_a_ping = [frame(0x89, &[1], b"a"), frame(0x8A, &[4], &[0, 0, 1, 2])].concat();
        assert!(matches!(read(&after_a_ping).await, Ok(Heard::Pong(258))));
    }

    #[tokio::test]
    async fn is_greeted_by_a_websocket_or_not_at_all() {
        let yes = format!("HTTP/1.1 101 Switching\r\nsec-websocket-accept: {ACCEPT}\r\n\r\n");
        let more = format!("{yes}x");
        let mut rest = more.as_bytes();
        assert!(greeted(&mut rest).await.is_ok());
        assert_eq!(rest, b"x");
        for (answer, why) in [
            (yes.replace("101", "200"), Problem::Odd),
            (yes.replace(ACCEPT, "c29tZXRoaW5n"), Problem::Odd),
            ("a".repeat(5000), Problem::Odd),
            (yes.trim_end().to_owned(), Problem::Gone),
        ] {
            assert_eq!(greeted(&mut answer.as_bytes()).await, Err(why));
        }
    }
}
