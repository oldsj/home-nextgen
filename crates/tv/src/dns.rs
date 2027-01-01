//! On which port the TV listens. It changes, so we ask: one DNS question about one service, to the TV's own address,
//! never to everybody. It is the question of RFC 6763, asked as in section 5.1 of RFC 6762.
//!
//! The answer isn't signed, and doesn't have to be. All that a wrong one can do is to send us to another port of the
//! same address, and whoever is there still has to be the TV.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use tokio::{net::UdpSocket, time::timeout};

const SERVICE: [&[u8]; 3] = [b"_companion-link", b"_tcp", b"local"];
const PTR: u16 = 12;
const A: u16 = 1;
const AAAA: u16 = 28;
const SRV: u16 = 33;

/// More pointers than any name needs. Without a limit, a small packet could make a lot of work, or never end.
const MOST_POINTERS: usize = 10;

/// `None` when nobody answers, or not with a port.
pub(crate) async fn ask(server: SocketAddr, within: Duration) -> Option<u16> {
    let here: SocketAddr = match server {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(here).await.ok()?;
    // From here on it hears nobody else.
    socket.connect(server).await.ok()?;
    socket.send(&question()).await.ok()?;
    let mut buffer = vec![0; 9000];
    timeout(within, async {
        loop {
            let length = socket.recv(&mut buffer).await.ok()?;
            if let Some(port) = buffer.get(..length).and_then(|it| read(it, server.ip())) {
                return Some(port);
            }
        }
    })
    .await
    .ok()?
}

fn question() -> Vec<u8> {
    // Number 0, no flags, one question. Whoever answers in the multicast way gives the number 0 too.
    let mut message = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in SERVICE {
        message.extend(u8::try_from(label.len()));
        message.extend(label);
    }
    message.push(0);
    message.extend(PTR.to_be_bytes());
    message.extend([0x80, 1]); // the internet, and please answer only us
    message
}

/// A name as its labels, in small letters. It isn't text: an owner may give a TV any name.
type Name = Vec<Vec<u8>>;

struct Reader<'a> {
    message: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(length)?;
        let taken = self.message.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    fn number(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    /// Part of a name can be a pointer to another place. They can go round in circles, so there is a limit.
    fn name(&mut self) -> Option<Name> {
        let mut name = Name::new();
        let mut size = 0;
        let mut pointers = 0;
        let mut after = None;
        loop {
            let length = *self.take(1)?.first()?;
            match length {
                0 => break,
                1..=0x3f => {
                    let label = self.take(length.into())?;
                    size += label.len() + 1;
                    if size > 255 {
                        return None;
                    }
                    name.push(label.to_ascii_lowercase());
                }
                0xc0.. => {
                    let low = *self.take(1)?.first()?;
                    let to = usize::from(u16::from_be_bytes([length & 0x3f, low]));
                    after.get_or_insert(self.at);
                    pointers += 1;
                    if pointers > MOST_POINTERS {
                        return None;
                    }
                    self.at = to;
                }
                _ => return None,
            }
        }
        self.at = after.unwrap_or(self.at);
        Some(name)
    }
}

/// The port of the service in an answer. A TV can also answer for another device that sleeps, so when the answer
/// says at which address the service is, it has to be this one.
fn read(message: &[u8], tv: IpAddr) -> Option<u16> {
    let mut reader = Reader { message, at: 0 };
    // The number and the flags. Without an answer in it, there is no port in it either.
    reader.take(4)?;
    let questions = reader.number()?;
    let records =
        u32::from(reader.number()?) + u32::from(reader.number()?) + u32::from(reader.number()?);
    for _ in 0..questions {
        reader.name()?;
        reader.take(4)?;
    }

    let mut devices = Vec::new();
    let mut ports = Vec::new();
    let mut addresses = Vec::new();
    for _ in 0..records.min(128) {
        let owner = reader.name()?;
        let kind = reader.number()?;
        reader.take(6)?; // the class, and for how long it is true
        let length = usize::from(reader.number()?);
        let end = reader.at.checked_add(length)?;
        match kind {
            PTR if owner == SERVICE => devices.push(reader.name()?),
            SRV => {
                reader.take(4)?;
                ports.push((owner, reader.number()?, reader.name()?));
            }
            A => {
                let address: [u8; 4] = reader.take(length)?.try_into().ok()?;
                addresses.push((owner, IpAddr::from(address)));
            }
            AAAA => {
                let address: [u8; 16] = reader.take(length)?.try_into().ok()?;
                addresses.push((owner, IpAddr::from(address)));
            }
            _ => {}
        }
        reader.at = end;
    }
    ports
        .into_iter()
        .find(|(device, port, host)| {
            let mut known = addresses
                .iter()
                .filter(|(owner, address)| owner == host && address.is_ipv4() == tv.is_ipv4())
                .peekable();
            let here = known.peek().is_none() || known.any(|(_, address)| *address == tv);
            *port != 0 && here && devices.contains(device)
        })
        .map(|(_, port, _)| port)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TV: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));

    fn record(name: &[u8], kind: u16, data: &[u8]) -> Vec<u8> {
        let length = u16::try_from(data.len()).unwrap().to_be_bytes();
        [
            name,
            &kind.to_be_bytes(),
            &[0x80, 1, 0, 0, 0, 120],
            &length,
            data,
        ]
        .concat()
    }

    /// As a TV answers: the name of the service once, at 12, and pointers to it.
    fn answer(address: [u8; 4], port: u16) -> Vec<u8> {
        let mut message = question();
        message.splice(..12, [0, 0, 0x84, 0, 0, 1, 0, 1, 0, 0, 0, 2]);
        let device = message.len() + 12;
        message.extend(record(&[0xc0, 12], PTR, b"\x04Cove\xc0\x0c"));
        let device = [0xc0, u8::try_from(device).unwrap()];
        let host = message.len() + 18;
        let srv = [
            &[0, 0, 0, 0],
            port.to_be_bytes().as_slice(),
            b"\x04cove\x05local\x00",
        ]
        .concat();
        message.extend(record(&device, SRV, &srv));
        message.extend(record(&[0xc0, u8::try_from(host).unwrap()], A, &address));
        message
    }

    #[test]
    fn the_port_is_read_only_from_an_answer_about_this_address() {
        assert_eq!(read(&answer([192, 0, 2, 9], 49153), TV), Some(49153));
        assert_eq!(read(&answer([192, 0, 2, 10], 49153), TV), None);
        assert_eq!(read(&answer([192, 0, 2, 9], 0), TV), None);
        assert_eq!(read(&question(), TV), None);
    }

    #[test]
    fn an_odd_answer_is_no_answer() {
        let whole = answer([192, 0, 2, 9], 49153);
        for length in 0..whole.len() {
            assert_eq!(read(&whole[..length], TV), None, "cut after {length}");
        }
        // Every byte changed to every value: some still make sense, none may panic or go on for ever.
        for at in 0..whole.len() {
            for byte in 0..=u8::MAX {
                let mut odd = whole.clone();
                odd[at] = byte;
                let _ = read(&odd, TV);
            }
        }
        // A name that points to itself.
        let mut round = whole;
        round.truncate(12);
        round.extend([0xc0, 12, 0, 12, 0, 1]);
        assert_eq!(read(&round, TV), None);
    }

    #[test]
    fn a_name_can_point_only_so_often() {
        // At 0 a name, and after it pointers that each point to the one before.
        let mut message = b"\x04cove\x00".to_vec();
        for hops in 1..=MOST_POINTERS + 1 {
            let at = message.len();
            let to = if hops == 1 { 0 } else { at - 2 };
            message.extend([0xc0, u8::try_from(to).unwrap()]);
            let mut reader = Reader {
                message: &message,
                at,
            };
            let name = (hops <= MOST_POINTERS).then(|| vec![b"cove".to_vec()]);
            assert_eq!(reader.name(), name, "{hops} pointers");
        }
    }
}
