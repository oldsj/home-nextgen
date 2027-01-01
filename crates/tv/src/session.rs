//! A connection to a TV that we are paired with: who is who, a few words of greeting, and then one question.
//!
//! **After both sides have shown who they are, all that we can say to a TV is in [`Say`].** None of it is an order. A TV
//! that we are paired with would also take buttons, sleep, wake and apps from us, so nothing of the kind may ever be
//! added here. Whether a connection or a question alone can light up a sleeping screen, only a real TV can show.

use std::time::Duration;

use sha2::{Digest, Sha512};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::timeout,
};

use crate::{
    Power, Why,
    crypto::random,
    frames::{End, Link, Lost, MESSAGE, VERIFY_NEXT, VERIFY_START},
    keys::{Keys, push_hex},
    opack::{self, Value, map},
    pairing::Verify,
};

impl From<Lost> for Why {
    fn from(_: Lost) -> Self {
        Self::Unreachable
    }
}

enum Say<'a> {
    /// Who we are. A TV sends news only to somebody with an ID, and it cuts off the older of two with the same.
    Hello { keys: &'a Keys },
    /// We would like to speak with the part of the TV that knows about its state.
    OpenSession { number: u64 },
    /// The same once more, for newer TVs. Without it they don't answer the question.
    OpenRemoteSession,
    /// Tell us when you go to sleep or wake up. Older TVs know the first name, newer ones the second.
    TellUs { news: &'a str },
    /// How are you?
    Ask,
}

const NEWS: [&str; 2] = ["SystemStatus", "TVSystemStatus"];

impl Say<'_> {
    fn write(&self, number: u64) -> Vec<u8> {
        const EVENT: u64 = 1;
        const REQUEST: u64 = 2;
        let (id, address);
        let (name, kind, content) = match self {
            Self::Hello { keys } => {
                id = short_id(&keys.our_id, "");
                address = short_id(&keys.our_id, ":");
                let content = map([
                    ("_bf", Value::Int(0)),
                    ("_cf", Value::Int(512)),
                    ("_clFl", Value::Int(128)),
                    ("_i", Value::Text(&id)),
                    ("_idsID", Value::Bytes(keys.our_id.as_bytes())),
                    ("_pubID", Value::Text(&address)),
                    ("_sf", Value::Int(256)),
                    ("_sv", Value::Text("170.18")),
                    // Nobody knows which others a TV takes. This one is known to work.
                    ("model", Value::Text("iPhone10,6")),
                    ("name", Value::Text("home")),
                ]);
                ("_systemInfo", REQUEST, content)
            }
            Self::OpenSession { number } => {
                let content = map([
                    ("_srvT", Value::Text("com.apple.tvremoteservices")),
                    ("_sid", Value::Int(*number)),
                ]);
                ("_sessionStart", REQUEST, content)
            }
            Self::OpenRemoteSession => {
                let content = map([("ProtocolVersionKey", Value::Text("1.2"))]);
                ("TVRCSessionStart", REQUEST, content)
            }
            Self::TellUs { news } => {
                let content = map([("_regEvents", Value::List(vec![Value::Text(news)]))]);
                ("_interest", EVENT, content)
            }
            Self::Ask => ("FetchAttentionState", REQUEST, map([])),
        };
        opack::encode(&map([
            ("_i", Value::Text(name)),
            ("_t", Value::Int(kind)),
            ("_c", content),
            ("_x", Value::Int(number)),
        ]))
    }
}

/// 12 digits that stay the same as long as the pairing does, and that no other pairing has.
fn short_id(our_id: &str, between: &str) -> String {
    let hash = Sha512::digest(our_id.as_bytes());
    let mut id = String::new();
    for byte in hash.iter().take(6) {
        if !id.is_empty() {
            id.push_str(between);
        }
        push_hex(&mut id, &[*byte]);
    }
    id
}

/// What we understood of a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// The TV fell asleep or woke up, and says so by itself.
    News(Power),
    /// To the question with this number. `None` when the TV refused it.
    Answer(u64, Option<Power>),
    Nothing,
}

/// The TV's words for how it is. Only 1 means that it sleeps.
fn power(content: Option<&Value>) -> Power {
    match content.and_then(|content| content.int("state")) {
        Some(1) => Power::Off,
        // The screen saver, awake, and idle.
        Some(2..=4) => Power::On,
        _ => Power::Unknown(Why::Odd),
    }
}

fn understand(message: &[u8]) -> Heard {
    let Some(message) = opack::decode(message) else {
        return Heard::Nothing;
    };
    let content = message.get("_c");
    match (message.int("_t"), message.int("_x")) {
        (Some(1), _) if message.text("_i").is_some_and(|name| NEWS.contains(&name)) => {
            Heard::News(power(content))
        }
        (Some(3), Some(number)) => {
            let refused = message.get("_ec").is_some() || message.get("_em").is_some();
            Heard::Answer(number, (!refused).then(|| power(content)))
        }
        _ => Heard::Nothing,
    }
}

/// The numbers of our messages. Numbers in this format have a sign, so 255 in one byte means -1, and that can come back
/// written in another way. Then we wouldn't know the answer to our own question. These come back as they are.
const NUMBERS: std::ops::RangeInclusive<u64> = 0x100..=0x7fff;

fn next_number(number: u64) -> u64 {
    let next = number + 1;
    if NUMBERS.contains(&next) {
        next
    } else {
        *NUMBERS.start()
    }
}

pub(crate) struct Session<S> {
    link: Link<S>,
    number: u64,
    within: Duration,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Session<S> {
    /// Checks that it is the TV we paired with, shows it that it is us, and says hello. Every answer has to come
    /// `within` this time.
    pub(crate) async fn open(stream: S, keys: &Keys, within: Duration) -> Result<Self, Why> {
        let mut link = Link::new(stream);
        let (message, verify) = Verify::start()?;
        let kinds = (VERIFY_START, VERIFY_NEXT);
        let answer = exchange(&mut link, kinds, &message, Some(("_auTy", 4)), within).await?;
        let (message, secret) = verify.prove(keys, &answer)?;
        let kinds = (VERIFY_NEXT, VERIFY_NEXT);
        let answer = exchange(&mut link, kinds, &message, None, within).await?;
        Verify::accepted(&answer)?;
        link.encrypt(&secret, End::Client)?;

        let numbers = random::<6>()?;
        let [a, b, c, d, e, f] = *numbers;
        let mut session = Self {
            link,
            number: u64::from(u16::from_le_bytes([a, b])) & 0x7fff,
            within,
        };
        // Only the session is needed. A TV that doesn't know one of the others says so, or says nothing.
        session.greet(&Say::Hello { keys }).await?;
        let number = u32::from_le_bytes([c, d, e, f]).into();
        match session.greet(&Say::OpenSession { number }).await? {
            Some(true) => {}
            Some(false) => return Err(Why::Refused),
            None => return Err(Why::Silent),
        }
        session.greet(&Say::OpenRemoteSession).await?;
        for news in NEWS {
            session.say(&Say::TellUs { news }).await?;
        }
        Ok(session)
    }

    /// Without the greeting.
    #[cfg(test)]
    pub(crate) fn with(stream: S, secret: &crate::crypto::Key, within: Duration) -> Self {
        let mut link = Link::new(stream);
        link.encrypt(secret, End::Client).unwrap();
        Self {
            link,
            number: 0,
            within,
        }
    }

    async fn say(&mut self, say: &Say<'_>) -> Result<u64, Why> {
        self.number = next_number(self.number);
        let message = say.write(self.number);
        // A TV that doesn't read would hold us up.
        match timeout(self.within, self.link.send(MESSAGE, &message)).await {
            Ok(sent) => sent?,
            Err(_) => return Err(Why::Silent),
        }
        Ok(self.number)
    }

    /// Whether the TV took it. `None` when it said nothing.
    async fn greet(&mut self, say: &Say<'_>) -> Result<Option<bool>, Why> {
        let number = self.say(say).await?;
        let within = self.within;
        let answered = async {
            loop {
                match self.hear().await? {
                    Heard::Answer(to, answer) if to == number => return Ok(Some(answer.is_some())),
                    _ => {}
                }
            }
        };
        timeout(within, answered).await.unwrap_or(Ok(None))
    }

    /// Asks how the TV is, and gives the number that the answer will have.
    pub(crate) async fn ask(&mut self) -> Result<u64, Why> {
        self.say(&Say::Ask).await
    }

    /// The next message. Nothing gets lost when the caller stops waiting.
    pub(crate) async fn hear(&mut self) -> Result<Heard, Why> {
        let (kind, message) = self.link.receive().await?;
        Ok(match kind {
            MESSAGE => understand(&message),
            _ => Heard::Nothing,
        })
    }
}

/// One step of a pairing or of verify: its message, wrapped as Apple does, and the one that comes back.
pub(crate) async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Link<S>,
    (kind, back): (u8, u8),
    message: &[u8],
    hint: Option<(&str, u64)>,
    within: Duration,
) -> Result<Vec<u8>, Why> {
    let hint = hint.map(|(name, value)| (Value::Text(name), Value::Int(value)));
    let message = (Value::Text("_pd"), Value::Bytes(message));
    let message = Value::Map([Some(message), hint].into_iter().flatten().collect());
    let answer = async {
        link.send(kind, &opack::encode(&message)).await?;
        loop {
            let (kind, answer) = link.receive().await?;
            if kind == back {
                let answer = opack::decode(&answer).ok_or(Why::Odd)?;
                return answer.bytes("_pd").map(<[u8]>::to_vec).ok_or(Why::Odd);
            }
        }
    };
    timeout(within, answer).await.unwrap_or(Err(Why::Silent))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 255 in one byte is -1, and so is 65535 in two.
    #[test]
    fn the_numbers_of_messages_come_back_as_they_were() {
        for (last, next) in [
            (0, 0x100),
            (0xfe, 0x100),
            (0x100, 0x101),
            (0x7ffe, 0x7fff),
            (0x7fff, 0x100),
        ] {
            assert_eq!(next_number(last), next);
        }
    }
}
