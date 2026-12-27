//! A small MQTT 3.1.1 client: as much of it as this house needs.
//!
//! It is our own because a library keeps what it couldn't send, and sends it after a reconnect. A light
//! would come on minutes after somebody asked for it. Here a message goes out once or not at all. What
//! is still in this computer when the connection ends is thrown away, and every order has a ping
//! behind it, so a connection that only looks alive ends within seconds.

use std::collections::VecDeque;
use std::fmt;
use std::net::SocketAddrV4;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};

use crate::secrets;
use crate::settings::{BadSettings, Mqtt};

/// The broker ends a connection that was silent for one and a half times this.
const KEEP_ALIVE: u16 = 30;
const PING_EVERY: Duration = Duration::from_secs(15);
/// A longer message isn't kept, only that there was one.
const MAX_PACKET: usize = 16 * 1024;
/// How much of a message that is too long is looked at, for its topic.
const START: usize = 1024;
const CHUNK: usize = 4 * 1024;

/// What opens the broker. It can't be printed.
pub(crate) struct Password(String);

#[cfg(test)]
impl Password {
    pub fn made_up(text: &str) -> Self {
        Self(text.into())
    }
}

/// Reads the file with the broker's password.
///
/// # Errors
/// When it isn't there, others may read it, or there is no password in it. The error never quotes it.
pub(crate) fn read_password(mqtt: &Mqtt) -> Result<Password, BadSettings> {
    let file = &mqtt.password_file;
    let password = secrets::read(file);
    let password =
        password.map_err(|why| BadSettings(format!("mqtt: {}: {why}", file.display())))?;
    Ok(Password(password))
}

/// Why there is no connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    NoConnection,
    NoAnswer,
    /// The user or the password.
    Refused,
    /// It doesn't let us listen to one of the topics.
    NoTopic,
    Gone,
    /// What it says makes no sense.
    Odd,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoConnection => "it can't be reached",
            Self::NoAnswer => "it doesn't answer",
            Self::Refused => "it refuses the user or the password",
            Self::NoTopic => "it doesn't let us listen to a topic from the settings",
            Self::Gone => "it ended the connection",
            Self::Odd => "what it says makes no sense",
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Message {
    pub topic: String,
    /// `None`: it was too long.
    pub payload: Option<Vec<u8>>,
    /// The broker kept it from some earlier time.
    pub retained: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Message(Message),
    /// From now on every message about our topics comes.
    Listening,
}

/// One connection. When it is dropped, so is everything that hasn't left yet.
pub(super) struct Client {
    stream: TcpStream,
    chunk: Vec<u8>,
    inbox: Inbox,
    answer_within: Duration,
    /// When to ping, only because it was quiet.
    pub ping_at: Instant,
    /// By when each answer that is still open has to be there. They come in the order of the
    /// questions.
    open: VecDeque<Instant>,
}

impl Client {
    pub async fn connect(
        address: SocketAddrV4,
        user: &str,
        password: &Password,
        answer_within: Duration,
    ) -> Result<Self, Problem> {
        let stream = timeout(answer_within, TcpStream::connect(address)).await;
        let Ok(Ok(stream)) = stream else {
            return Err(Problem::NoConnection);
        };
        // Without the first, a late order could still go out after we gave up on the connection.
        let set = stream.set_zero_linger().and(stream.set_nodelay(true));
        set.map_err(|_| Problem::NoConnection)?;
        let mut client = Self {
            stream,
            chunk: vec![0; CHUNK],
            inbox: Inbox::default(),
            answer_within,
            ping_at: Instant::now() + PING_EVERY,
            open: VecDeque::new(),
        };
        client.write(&hello(user, password)?).await?;
        match timeout(answer_within, client.packet()).await {
            Err(_) => Err(Problem::NoAnswer),
            Ok(Ok(Packet::Welcome(0))) => Ok(client),
            Ok(Ok(Packet::Welcome(4 | 5))) => Err(Problem::Refused),
            Ok(Ok(_)) => Err(Problem::Odd),
            Ok(Err(problem)) => Err(problem),
        }
    }

    /// Listens to exactly these topics. [`Event::Listening`] says that it worked.
    pub async fn listen<'a>(
        &mut self,
        topics: impl Iterator<Item = &'a str>,
    ) -> Result<(), Problem> {
        // Its number, and "at most once" for each topic.
        let mut body = vec![0, 1];
        for topic in topics {
            text(&mut body, topic)?;
            body.push(0);
        }
        self.open.push_back(Instant::now() + self.answer_within);
        self.write(&packet(0x82, &body)?).await
    }

    /// Sends one message, once. When the broker doesn't show by `give_up` that it got it, the
    /// connection is over.
    pub async fn publish(
        &mut self,
        topic: &str,
        payload: &str,
        give_up: Instant,
    ) -> Result<(), Problem> {
        let mut body = Vec::new();
        text(&mut body, topic)?;
        body.extend_from_slice(payload.as_bytes());
        let mut bytes = packet(0x30, &body)?;
        bytes.extend_from_slice(&PING);
        self.pinged(give_up);
        self.write(&bytes).await
    }

    pub async fn ping(&mut self) -> Result<(), Problem> {
        self.pinged(Instant::now() + self.answer_within);
        self.write(&PING).await
    }

    fn pinged(&mut self, answer_by: Instant) {
        self.ping_at = Instant::now() + PING_EVERY;
        self.open.push_back(answer_by);
    }

    /// When the connection is over, unless an answer that is still open comes before that.
    pub fn give_up(&self) -> Instant {
        let first = self.open.iter().min();
        first.map_or(self.ping_at + self.answer_within, |by| *by)
    }

    /// What comes next. Dropping this loses nothing.
    pub async fn next(&mut self) -> Result<Event, Problem> {
        loop {
            match self.packet().await? {
                Packet::Message(message) => return Ok(Event::Message(message)),
                Packet::Listening => {
                    self.open.pop_front();
                    return Ok(Event::Listening);
                }
                Packet::Pong => {
                    self.open.pop_front();
                }
                Packet::Welcome(_) => return Err(Problem::Odd),
            }
        }
    }

    async fn packet(&mut self) -> Result<Packet, Problem> {
        loop {
            if let Some(packet) = self.inbox.next()? {
                return Ok(packet);
            }
            let read = self.stream.read(&mut self.chunk).await;
            let new = read.ok().and_then(|length| self.chunk.get(..length));
            match new {
                None | Some([]) => return Err(Problem::Gone),
                Some(new) => self.inbox.bytes.extend_from_slice(new),
            }
        }
    }

    /// After an error, part of it may have gone out, so the connection is over.
    async fn write(&mut self, bytes: &[u8]) -> Result<(), Problem> {
        match timeout(self.answer_within, self.stream.write_all(bytes)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(Problem::Gone),
            Err(_) => Err(Problem::NoAnswer),
        }
    }
}

const PING: [u8; 2] = [0xc0, 0];

/// Who we are. The broker keeps nothing for us between two connections.
fn hello(user: &str, password: &Password) -> Result<Vec<u8>, Problem> {
    // Two with the same name would throw each other out.
    let name = getrandom::u64().map_err(|_| Problem::NoConnection)?;
    let mut body = Vec::new();
    text(&mut body, "MQTT")?;
    // Version 3.1.1, with a user and a password, and nothing left over from last time.
    body.extend_from_slice(&[4, 0b1100_0010]);
    body.extend_from_slice(&KEEP_ALIVE.to_be_bytes());
    text(&mut body, &format!("house-{name:016x}"))?;
    text(&mut body, user)?;
    text(&mut body, &password.0)?;
    packet(0x10, &body)
}

fn text(body: &mut Vec<u8>, text: &str) -> Result<(), Problem> {
    let length = u16::try_from(text.len()).map_err(|_| Problem::Odd)?;
    body.extend_from_slice(&length.to_be_bytes());
    body.extend_from_slice(text.as_bytes());
    Ok(())
}

fn packet(kind: u8, body: &[u8]) -> Result<Vec<u8>, Problem> {
    let mut bytes = vec![kind];
    let mut left = u32::try_from(body.len()).map_err(|_| Problem::Odd)?;
    // The protocol can't say more than this.
    if left >= 1 << 28 {
        return Err(Problem::Odd);
    }
    loop {
        let [seven, ..] = (left & 0x7f).to_le_bytes();
        left >>= 7;
        bytes.push(if left > 0 { seven | 0x80 } else { seven });
        if left == 0 {
            break;
        }
    }
    bytes.extend_from_slice(body);
    Ok(bytes)
}

#[derive(Debug, PartialEq, Eq)]
enum Packet {
    /// The answer to [`hello`]. 0 is yes.
    Welcome(u8),
    Listening,
    Pong,
    Message(Message),
}

/// What came in, until it is a whole packet. It never holds more than one and a chunk.
#[derive(Default)]
struct Inbox {
    bytes: Vec<u8>,
    /// The rest of a message that was too long.
    skip: usize,
}

impl Inbox {
    /// `None`: there has to come more first.
    fn next(&mut self) -> Result<Option<Packet>, Problem> {
        let skipped = self.skip.min(self.bytes.len());
        self.bytes.drain(..skipped);
        self.skip -= skipped;
        let Some((&kind, rest)) = self.bytes.split_first() else {
            return Ok(None);
        };
        let Some((head, length)) = length(rest)? else {
            return Ok(None);
        };
        let too_long = length > MAX_PACKET;
        let looked_at = if too_long { START } else { length };
        let Some(body) = rest.get(head..head + looked_at) else {
            return Ok(None);
        };
        let packet = read(kind, body, too_long)?;
        self.bytes.drain(..=head + looked_at);
        self.skip = length - looked_at;
        Ok(Some(packet))
    }
}

/// How long the body is, and how many bytes said so. They hold seven bits each, the lowest first.
fn length(bytes: &[u8]) -> Result<Option<(usize, usize)>, Problem> {
    let mut length = 0;
    for (at, byte) in bytes.iter().take(4).enumerate() {
        length |= usize::from(byte & 0x7f) << (7 * at);
        if byte & 0x80 == 0 {
            return Ok(Some((at + 1, length)));
        }
    }
    if bytes.len() < 4 {
        Ok(None)
    } else {
        Err(Problem::Odd)
    }
}

fn read(kind: u8, body: &[u8], cut_off: bool) -> Result<Packet, Problem> {
    match (kind, body) {
        (0x20, [_, code]) => Ok(Packet::Welcome(*code)),
        (0x90, [_, _, codes @ ..]) if codes.iter().any(|code| code & 0x80 != 0) => {
            Err(Problem::NoTopic)
        }
        (0x90, [_, _, _, ..]) => Ok(Packet::Listening),
        (0xd0, []) => Ok(Packet::Pong),
        // "At most once", which is all that we ask for, with or without the mark of a kept one.
        (0x30 | 0x31, [high, low, rest @ ..]) => {
            let length = usize::from(u16::from_be_bytes([*high, *low]));
            let (topic, payload) = rest.split_at_checked(length).ok_or(Problem::Odd)?;
            let topic = str::from_utf8(topic).map_err(|_| Problem::Odd)?;
            Ok(Packet::Message(Message {
                topic: topic.to_owned(),
                payload: (!cut_off).then(|| payload.to_vec()),
                retained: kind == 0x31,
            }))
        }
        _ => Err(Problem::Odd),
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    fn message(topic: &str, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        text(&mut body, topic).unwrap();
        body.extend_from_slice(payload);
        packet(0x30, &body).unwrap()
    }

    /// Everything that comes out when it comes in in pieces of this size.
    fn read_in(bytes: &[u8], size: usize) -> Result<Vec<Packet>, Problem> {
        let mut inbox = Inbox::default();
        let mut packets = Vec::new();
        for piece in bytes.chunks(size) {
            inbox.bytes.extend_from_slice(piece);
            while let Some(packet) = inbox.next()? {
                packets.push(packet);
            }
            assert!(inbox.bytes.len() <= MAX_PACKET + 5 + size);
        }
        Ok(packets)
    }

    #[test]
    fn messages_come_out_whole_and_a_long_one_only_with_its_topic() {
        let long = vec![b'x'; 300_000];
        let bytes = [
            message("sea/lamp", b"one"),
            vec![0xd0, 0],
            message("sea/plug", &long),
            message("sea/lamp", b""),
        ]
        .concat();
        let expected = |topic: &str, payload: Option<&[u8]>| {
            Packet::Message(Message {
                topic: topic.into(),
                payload: payload.map(<[u8]>::to_vec),
                retained: false,
            })
        };
        for size in [1, 7, CHUNK] {
            let packets = read_in(&bytes, size).unwrap();
            assert_eq!(
                packets,
                [
                    expected("sea/lamp", Some(b"one")),
                    Packet::Pong,
                    expected("sea/plug", None),
                    expected("sea/lamp", Some(b"")),
                ]
            );
        }
    }

    #[test]
    fn whatever_a_broker_sends_nothing_breaks() {
        for odd in [
            &[0x30, 0xff, 0xff, 0xff, 0xff, 0x01][..],
            &[0x30, 1, 0],
            &[0x30, 2, 0, 9],
            &[0x30, 3, 0, 1, 0xff],
            &[0x32, 5, 0, 1, b'a', 0, 1],
            &[0x90, 3, 0, 1, 0x80],
            &[0x90, 2, 0, 1],
            &[0x00, 0],
            &[0xd0, 1, 0],
        ] {
            assert!(read_in(odd, 1).is_err(), "{odd:?}");
        }
        // Anything at all, the same every time.
        let mut luck = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..20_000 {
            let bytes: Vec<u8> = (0..40)
                .map(|at| {
                    luck ^= luck << 13;
                    luck ^= luck >> 7;
                    luck ^= luck << 17;
                    let [byte, kind, ..] = luck.to_le_bytes();
                    // Mostly what we would look at.
                    let kinds = [0x30, 0x31, 0x90, 0xd0, 0x20];
                    if at == 0 && kind < 200 {
                        kinds[usize::from(byte) % kinds.len()]
                    } else {
                        byte
                    }
                })
                .collect();
            let _ = read_in(&bytes, 3);
        }
    }
    #[tokio::test]
    async fn what_hasnt_left_when_the_connection_ends_never_does() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let std::net::SocketAddr::V4(address) = listener.local_addr().unwrap() else {
            panic!("not IPv4")
        };
        let password = Password::made_up("made-up");
        let within = Duration::from_millis(300);
        let connect = Client::connect(address, "sea", &password, within);
        let (client, broker) = tokio::join!(connect, async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            stream
        });
        let (mut client, mut broker) = (client.unwrap(), broker);
        // The broker reads nothing, until this computer can't take any more either.
        let payload = "x".repeat(10_000);
        let mut sent = 0;
        let give_up = Instant::now() + within;
        while client.publish("sea", &payload, give_up).await.is_ok() {
            sent += payload.len();
        }
        drop(client);
        // Now it reads, and gets only what had reached it.
        let mut all = Vec::new();
        let _ = timeout(Duration::from_secs(5), broker.read_to_end(&mut all)).await;
        assert!(all.len() < sent, "{} of {sent}", all.len());
    }
}
