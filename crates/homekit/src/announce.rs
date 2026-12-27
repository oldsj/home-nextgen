//! Telling Apple Home that the bridge is here (mDNS, RFC 6762, also known as Bonjour).
//!
//! It only knows how to announce one bridge, so it is small. Whoever asks for any part of the announcement
//! gets all of it, and nothing that comes from the network is remembered.
//!
//! A home hub that never hears the announcement never connects, and then no device responds. On some networks a
//! hub on Wi-Fi doesn't get everything that is sent to everyone. So the same announcement goes out over IPv4 and
//! over IPv6, and whoever asks for a direct answer gets one.

use std::future::pending;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::Duration;

use if_addrs::{IfAddr, Interface};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};

const PORT: u16 = 5353;
const EVERYONE_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const EVERYONE_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);

/// Seconds that others may remember it: the address and the port, and the rest.
const SHORT: u32 = 120;
const LONG: u32 = 75 * 60;

/// After a start or a change it is sent this often, in case one gets lost.
const REPEATS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(3),
];
/// Several who ask at about the same time get one answer.
const GATHER: Duration = Duration::from_millis(60);
/// No answer to everyone sooner than this after the last one, however many ask.
const PACE: Duration = Duration::from_secs(1);
/// A direct answer is enough, unless everyone else heard nothing for this long.
const RECENT: Duration = Duration::from_secs(30);
const LOOK_AGAIN: Duration = Duration::from_secs(20);

const A: u16 = 1;
const PTR: u16 = 12;
const TXT: u16 = 16;
const AAAA: u16 = 28;
const SRV: u16 = 33;
const NSEC: u16 = 47;
const ANY: u16 = 255;
const INTERNET: u16 = 1;
/// In a question: "answer me directly". In an answer: "forget what you knew about this".
const TOP_BIT: u16 = 0x8000;

/// What the network may know about the bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Announcement {
    /// Unique, for people.
    pub name: String,
    pub address: IpAddr,
    pub port: u16,
    pub device_id: String,
    /// Changes when the accessories do.
    pub config_number: u16,
    pub paired: bool,
}

impl Announcement {
    /// The TXT record, from table 6-7 of the specification.
    #[must_use]
    pub fn txt(&self) -> [(&'static str, String); 8] {
        [
            ("c#", self.config_number.to_string()),
            ("ci", "2".into()), // a bridge
            ("ff", "0".into()), // no Apple authentication chip
            ("id", self.device_id.clone()),
            ("md", self.name.clone()),
            ("pv", "1.1".into()),
            ("s#", "1".into()),
            ("sf", u8::from(!self.paired).to_string()),
        ]
    }
}

/// Something that can announce the bridge. It is called at the start, and again on every change.
pub trait Announce: Send + Sync + 'static {
    fn announce(&self, bridge: &Announcement);
}

/// Whether an announcement on this interface would be heard, and lead to this address.
///
/// # Errors
/// When the interface isn't up, only goes to one other computer, such as a VPN, or hasn't got the address.
pub fn can_announce(interface: &str, address: IpAddr) -> io::Result<()> {
    Network::find(interface, address).map(drop)
}

/// Announces the latest there is on this interface's network, and nowhere else. It says goodbye when nobody can
/// tell it anything new any more.
///
/// # Errors
/// When the network isn't there, or isn't any more: see [`can_announce`].
pub async fn announce_on(
    interface: &str,
    latest: watch::Receiver<Option<Announcement>>,
) -> io::Result<()> {
    run(interface, PORT, latest).await
}

async fn run(
    interface: &str,
    port: u16,
    mut latest: watch::Receiver<Option<Announcement>>,
) -> io::Result<()> {
    let first = latest.wait_for(Option::is_some).await;
    let Some(bridge) = first.ok().and_then(|bridge| bridge.clone()) else {
        return Ok(()); // there was nothing to say
    };
    let network = Network::find(interface, bridge.address)?;
    let mut records = Records::of(&bridge)?;
    let mut v4 = Some(Voice::v4(&network, port)?);
    let mut v6 = Voice::v6(&network, port);
    if v6.is_none() {
        log::warn!("no IPv6 on {interface} yet. Some home hubs don't hear the bridge without it");
    }
    let mut repeats = soon();
    let mut look_again = Instant::now() + LOOK_AGAIN;
    let (mut heard_v4, mut heard_v6) = ([0; 9000], [0; 9000]);
    loop {
        let voices = [&v4, &v6].into_iter().flatten();
        let due = voices.filter_map(|voice| voice.due);
        let next = due.chain(repeats.iter().copied()).min();
        tokio::select! {
            changed = latest.changed() => {
                if changed.is_err() {
                    break;
                }
                if let Some(bridge) = latest.borrow_and_update().as_ref() {
                    records = Records::of(bridge)?;
                    repeats = soon();
                }
            }
            heard = hear(v4.as_ref(), &mut heard_v4) => {
                answer(v4.as_mut(), &records, &heard_v4, heard?).await;
            }
            heard = hear(v6.as_ref(), &mut heard_v6) => {
                answer(v6.as_mut(), &records, &heard_v6, heard?).await;
            }
            () = sleep_until(next.unwrap_or(look_again)), if next.is_some() => {
                let now = Instant::now();
                let repeat = repeats.iter().any(|at| *at <= now);
                repeats.retain(|at| *at > now);
                for voice in [&mut v4, &mut v6].into_iter().flatten() {
                    if repeat || voice.due.is_some_and(|at| at <= now) {
                        voice.tell_everyone(&records.here).await;
                    }
                }
            }
            () = sleep_until(look_again) => {
                look_again = Instant::now() + LOOK_AGAIN;
                let network = Network::find(interface, bridge.address)?;
                // Right after the computer started, the network may not have IPv6 yet.
                if v6.is_none() {
                    v6 = Voice::v6(&network, port);
                    if v6.is_some() {
                        repeats = soon();
                    }
                }
            }
        }
    }
    for wait in [Duration::from_millis(100), Duration::ZERO] {
        for voice in [&mut v4, &mut v6].into_iter().flatten() {
            voice.tell_everyone(&records.gone).await;
        }
        sleep(wait).await;
    }
    Ok(())
}

fn soon() -> Vec<Instant> {
    let now = Instant::now();
    REPEATS.map(|wait| now + wait).to_vec()
}

async fn hear(voice: Option<&Voice>, into: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    match voice {
        Some(voice) => voice.socket.recv_from(into).await,
        None => pending().await,
    }
}

async fn answer(
    voice: Option<&mut Voice>,
    records: &Records,
    heard: &[u8],
    (size, from): (usize, SocketAddr),
) {
    let (Some(voice), Some(packet)) = (voice, heard.get(..size)) else {
        return;
    };
    if !voice.is_near(from) {
        return;
    }
    let asked = records.asked(packet);
    if asked.directly {
        voice.tell(&records.here, from).await;
    }
    let recently = voice.last.is_some_and(|last| last.elapsed() < RECENT);
    if asked.openly || (asked.directly && !recently) {
        voice.answer_soon();
    }
}

/// The interface, as it is now.
struct Network {
    address: Ipv4Addr,
    /// The addresses of this computer there, each with its netmask.
    near_v4: Vec<(Ipv4Addr, Ipv4Addr)>,
    near_v6: Vec<(Ipv6Addr, Ipv6Addr)>,
    /// Its number, when it has IPv6.
    v6: Option<u32>,
}

impl Network {
    fn find(name: &str, address: IpAddr) -> io::Result<Self> {
        let all = if_addrs::get_if_addrs()?;
        let usable = |it: &&Interface| it.name == name && it.is_oper_up() && !it.is_p2p();
        let (mut near_v4, mut near_v6) = (Vec::new(), Vec::new());
        let mut v6 = None;
        for interface in all.iter().filter(usable) {
            match &interface.addr {
                IfAddr::V4(own) => near_v4.push((own.ip, own.netmask)),
                IfAddr::V6(own) if own.ip.is_unicast_link_local() => v6 = v6.or(interface.index),
                IfAddr::V6(own) => near_v6.push((own.ip, own.netmask)),
            }
        }
        match address {
            IpAddr::V4(address) if near_v4.iter().any(|(own, _)| *own == address) => Ok(Self {
                address,
                near_v4,
                near_v6,
                v6,
            }),
            _ => {
                let why =
                    format!("the network interface {name} isn't up with the address {address}");
                Err(io::Error::new(ErrorKind::AddrNotAvailable, why))
            }
        }
    }
}

enum Near {
    V4(Vec<(Ipv4Addr, Ipv4Addr)>),
    /// And the interface, for the addresses that every network has.
    V6(Vec<(Ipv6Addr, Ipv6Addr)>, u32),
}

/// One way to reach everyone on the network.
struct Voice {
    socket: UdpSocket,
    everyone: SocketAddr,
    near: Near,
    /// When it last told everyone, and when it should do so again.
    last: Option<Instant>,
    due: Option<Instant>,
    failing: bool,
}

impl Voice {
    fn v4(network: &Network, port: u16) -> io::Result<Self> {
        let socket = socket(Domain::IPV4)?;
        #[cfg(target_os = "linux")]
        socket.set_multicast_all_v4(false)?; // only what this socket joined, on this interface
        socket.join_multicast_v4(&EVERYONE_V4, &network.address)?;
        socket.set_multicast_if_v4(&network.address)?;
        socket.set_multicast_ttl_v4(255)?;
        socket.set_ttl_v4(255)?;
        socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
        let everyone = (EVERYONE_V4, port).into();
        Self::new(socket, everyone, Near::V4(network.near_v4.clone()))
    }

    /// Without IPv6 it still works, for those that hear IPv4.
    fn v6(network: &Network, port: u16) -> Option<Self> {
        let interface = network.v6?;
        let open = || {
            let socket = socket(Domain::IPV6)?;
            #[cfg(target_os = "linux")]
            socket.set_multicast_all_v6(false)?;
            socket.set_only_v6(true)?;
            socket.join_multicast_v6(&EVERYONE_V6, interface)?;
            socket.set_multicast_if_v6(interface)?;
            socket.set_multicast_hops_v6(255)?;
            socket.set_unicast_hops_v6(255)?;
            socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
            let everyone = SocketAddrV6::new(EVERYONE_V6, port, 0, interface).into();
            Self::new(
                socket,
                everyone,
                Near::V6(network.near_v6.clone(), interface),
            )
        };
        open()
            .inspect_err(|error| log::warn!("can't announce the bridge over IPv6: {error}"))
            .ok()
    }

    fn new(socket: Socket, everyone: SocketAddr, near: Near) -> io::Result<Self> {
        Ok(Self {
            socket: UdpSocket::from_std(socket.into())?,
            everyone,
            near,
            last: None,
            due: None,
            failing: false,
        })
    }

    /// Only this network gets answers. Whoever asks from another port than mDNS's own wants another kind of
    /// answer, which Apple Home doesn't need.
    fn is_near(&self, from: SocketAddr) -> bool {
        from.port() == self.everyone.port()
            && match (&self.near, from) {
                (Near::V4(near), SocketAddr::V4(from)) => near.iter().any(|(own, mask)| {
                    from.ip().to_bits() & mask.to_bits() == own.to_bits() & mask.to_bits()
                }),
                (Near::V6(_, interface), SocketAddr::V6(from))
                    if from.ip().is_unicast_link_local() =>
                {
                    from.scope_id() == *interface
                }
                (Near::V6(near, _), SocketAddr::V6(from)) => near.iter().any(|(own, mask)| {
                    from.ip().to_bits() & mask.to_bits() == own.to_bits() & mask.to_bits()
                }),
                _ => false,
            }
    }

    fn answer_soon(&mut self) {
        let soon = Instant::now() + GATHER;
        let at = self.last.map_or(soon, |last| soon.max(last + PACE));
        self.due.get_or_insert(at);
    }

    async fn tell_everyone(&mut self, packet: &[u8]) {
        (self.last, self.due) = (Some(Instant::now()), None);
        self.tell(packet, self.everyone).await;
    }

    /// When the network has really gone, [`run`] notices that itself.
    async fn tell(&mut self, packet: &[u8], to: SocketAddr) {
        let sent = self.socket.send_to(packet, to).await;
        if let Err(error) = &sent
            && !self.failing
        {
            log::warn!("can't send the announcement: {error}");
        }
        self.failing = sent.is_err();
    }
}

/// Others on this computer may listen on the same port, such as the system itself.
fn socket(domain: Domain) -> io::Result<Socket> {
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_reuse_port(true)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// How somebody wants to hear about us.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    openly: bool,
    directly: bool,
}

/// The announcement as it goes out, and what it takes to know a question about it.
struct Records {
    service: Vec<u8>,
    instance: Vec<u8>,
    host: Vec<u8>,
    here: Vec<u8>,
    gone: Vec<u8>,
}

impl Records {
    fn of(bridge: &Announcement) -> io::Result<Self> {
        Self::try_of(bridge).ok_or_else(|| {
            let why = "the bridge needs a name of 1 to 63 bytes and an IPv4 address";
            io::Error::new(ErrorKind::InvalidInput, why)
        })
    }

    fn try_of(bridge: &Announcement) -> Option<Self> {
        let IpAddr::V4(address) = bridge.address else {
            return None;
        };
        let service = wire_name(&["_hap", "_tcp", "local"])?;
        let instance = wire_name(&[&bridge.name, "_hap", "_tcp", "local"])?;
        let host = wire_name(&[&bridge.device_id.replace(':', ""), "local"])?;

        let mut txt = Vec::new();
        for (key, value) in bridge.txt() {
            let entry = format!("{key}={value}");
            txt.push(u8::try_from(entry.len()).ok()?);
            txt.extend(entry.as_bytes());
        }
        let mut place = vec![0, 0, 0, 0]; // no priority, no weight
        place.extend(bridge.port.to_be_bytes());
        place.extend(&host);
        // "The host has nothing else": a map with only type A in it. Otherwise some keep asking for an IPv6
        // address.
        let mut nothing_else = host.clone();
        nothing_else.extend([0, 1, 0b0100_0000]);

        let only = INTERNET | TOP_BIT;
        let packet = |long: u32, short: u32| {
            // An answer, from the one who decides: four records, and one more on the side.
            let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 4, 0, 0, 0, 1];
            let mut add = |name: &[u8], kind: u16, class: u16, seconds: u32, data: &[u8]| {
                packet.extend(name);
                packet.extend(kind.to_be_bytes());
                packet.extend(class.to_be_bytes());
                packet.extend(seconds.to_be_bytes());
                packet.extend(u16::try_from(data.len()).ok()?.to_be_bytes());
                packet.extend(data);
                Some(())
            };
            add(&service, PTR, INTERNET, long, &instance)?;
            add(&instance, SRV, only, short, &place)?;
            add(&instance, TXT, only, long, &txt)?;
            add(&host, A, only, short, &address.octets())?;
            add(&host, NSEC, only, short, &nothing_else)?;
            Some(packet)
        };
        let (here, gone) = (packet(LONG, SHORT)?, packet(0, 0)?);
        Some(Self {
            service: service.to_ascii_lowercase(),
            instance: instance.to_ascii_lowercase(),
            host: host.to_ascii_lowercase(),
            here,
            gone,
        })
    }

    /// Anything odd counts as no question.
    fn asked(&self, packet: &[u8]) -> Asked {
        self.read(packet).unwrap_or_default()
    }

    fn read(&self, packet: &[u8]) -> Option<Asked> {
        let mut packet = Reader { packet, at: 0 };
        let [_, flags, questions, answers, _, _] = packet.numbers()?;
        if flags & 0xf800 != 0 {
            return None; // not a question
        }
        let (mut list, mut other) = (Asked::default(), Asked::default());
        for _ in 0..questions {
            let name = packet.name()?;
            let [kind, class] = packet.numbers()?;
            if !matches!(class & !TOP_BIT, INTERNET | ANY) {
                continue;
            }
            let about = match kind {
                PTR | ANY if name == self.service => &mut list,
                SRV | TXT | ANY if name == self.instance => &mut other,
                A | AAAA | ANY if name == self.host => &mut other,
                _ => continue,
            };
            if class & TOP_BIT == 0 {
                about.openly = true;
            } else {
                about.directly = true;
            }
        }
        if list != Asked::default() && self.is_known(&mut packet, answers) == Some(true) {
            list = Asked::default();
        }
        Some(Asked {
            openly: list.openly || other.openly,
            directly: list.directly || other.directly,
        })
    }

    /// Whoever asks for all bridges says which ones they know already. After half the time they should hear of it
    /// again.
    fn is_known(&self, packet: &mut Reader<'_>, answers: u16) -> Option<bool> {
        for _ in 0..answers {
            let name = packet.name()?;
            let [kind, _, high, low, size] = packet.numbers()?;
            let end = packet.at + usize::from(size);
            if kind == PTR && name == self.service && packet.name()? == self.instance {
                let seconds = u32::from(high) << 16 | u32::from(low);
                return Some(seconds >= LONG / 2);
            }
            packet.at = end;
        }
        Some(false)
    }
}

fn wire_name(labels: &[&str]) -> Option<Vec<u8>> {
    let mut name = Vec::new();
    for label in labels {
        let size = u8::try_from(label.len()).ok();
        name.push(size.filter(|size| (1..=63).contains(size))?);
        name.extend(label.as_bytes());
    }
    name.push(0);
    Some(name)
}

/// Reads what a stranger sent.
struct Reader<'a> {
    packet: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn numbers<const COUNT: usize>(&mut self) -> Option<[u16; COUNT]> {
        let mut numbers = [0; COUNT];
        for number in &mut numbers {
            let bytes = self.packet.get(self.at..)?.first_chunk()?;
            *number = u16::from_be_bytes(*bytes);
            self.at += 2;
        }
        Some(numbers)
    }

    /// A name in lowercase. It may go on somewhere else in the packet. A real one is short and rarely jumps, so
    /// one that doesn't end soon is only there to keep us busy.
    fn name(&mut self) -> Option<Vec<u8>> {
        let mut name = Vec::new();
        let (mut at, mut after) = (self.at, None);
        let mut jumps = 0;
        loop {
            let size = *self.packet.get(at)?;
            match size {
                0 => {
                    name.push(0);
                    self.at = after.unwrap_or(at + 1);
                    return Some(name);
                }
                1..=63 => {
                    let end = at + 1 + usize::from(size);
                    name.extend(self.packet.get(at..end)?.to_ascii_lowercase());
                    at = end;
                }
                0xc0.. => {
                    let low = *self.packet.get(at + 1)?;
                    after.get_or_insert(at + 2);
                    at = usize::from(size & 0x3f) << 8 | usize::from(low);
                    jumps += 1;
                }
                _ => return None,
            }
            if name.len() > 255 || jumps > 16 {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOPBACK: &str = if cfg!(target_os = "linux") {
        "lo"
    } else {
        "lo0"
    };
    const NOT: Asked = Asked {
        openly: false,
        directly: false,
    };
    const OPENLY: Asked = Asked {
        openly: true,
        ..NOT
    };
    const DIRECTLY: Asked = Asked {
        directly: true,
        ..NOT
    };

    fn bridge(paired: bool) -> Announcement {
        Announcement {
            name: "Tide Cottage".into(),
            address: Ipv4Addr::LOCALHOST.into(),
            port: 7118,
            device_id: "02:00:00:00:00:07".into(),
            config_number: 1,
            paired,
        }
    }

    fn question(name: &[&str], kind: u16, class: u16) -> Vec<u8> {
        let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        packet.extend(wire_name(name).unwrap());
        packet.extend(kind.to_be_bytes());
        packet.extend(class.to_be_bytes());
        packet
    }

    /// The question for all bridges, from somebody who knows ours for this many seconds more.
    fn who_knows(seconds: u32) -> Vec<u8> {
        let mut packet = question(&["_HAP", "_tcp", "local"], PTR, INTERNET);
        packet[7] = 1;
        packet.extend([0xc0, 12, 0, 12, 0, 1]);
        packet.extend(seconds.to_be_bytes());
        packet.extend([0, 15, 12]);
        packet.extend(b"Tide Cottage");
        packet.extend([0xc0, 12]);
        packet
    }

    #[test]
    fn it_knows_what_is_a_question_about_it() {
        let ours = Records::of(&bridge(false)).unwrap();
        let asked = |name: &[&str], kind, class| ours.asked(&question(name, kind, class));
        let service = ["_hap", "_tcp", "local"];
        let instance = ["tide cottage", "_hap", "_tcp", "local"];
        assert_eq!(asked(&service, PTR, INTERNET), OPENLY);
        assert_eq!(asked(&service, PTR, INTERNET | TOP_BIT), DIRECTLY);
        assert_eq!(asked(&instance, SRV, INTERNET), OPENLY);
        assert_eq!(asked(&instance, TXT, INTERNET | TOP_BIT), DIRECTLY);
        assert_eq!(asked(&["020000000007", "local"], AAAA, INTERNET), OPENLY);
        assert_eq!(asked(&["_ipp", "_tcp", "local"], PTR, INTERNET), NOT);
        assert_eq!(asked(&["020000000008", "local"], A, INTERNET), NOT);
        assert_eq!(ours.asked(&ours.here), NOT); // its own voice

        assert_eq!(ours.asked(&who_knows(LONG)), NOT);
        assert_eq!(ours.asked(&who_knows(LONG / 3)), OPENLY);
    }

    /// Whatever comes, it reads on or gives up, and is done at once.
    #[test]
    fn odd_packets_do_no_harm() {
        let ours = Records::of(&bridge(false)).unwrap();
        let good = who_knows(LONG);
        for size in 0..good.len() {
            ours.asked(&good[..size]);
        }
        for at in 0..good.len() {
            for value in 0..=255 {
                let mut packet = good.clone();
                packet[at] = value;
                ours.asked(&packet);
            }
        }
        let started = std::time::Instant::now();
        // Names that go round in circles, or beyond the end.
        for to in [[0xc0, 12], [0xc0, 14], [0xff, 0xff]] {
            let mut packet = vec![0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];
            packet.extend([1, b'a']);
            while packet.len() < 9000 {
                packet.extend(to);
                packet.extend([0, 12, 0, 1]);
            }
            assert_eq!(ours.asked(&packet), NOT);
        }
        // As many names as fit, and each takes all the jumps it may.
        let mut packet = vec![0, 0, 0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 12, 0, 1];
        for back in 0..15_u8 {
            packet.extend([0xc0, if back == 0 { 12 } else { 15 + 2 * back }]);
        }
        while packet.len() < 9000 {
            packet.extend([0xc0, 45, 0, 12, 0, 1]);
        }
        assert_eq!(ours.asked(&packet), NOT);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn only_the_network_it_is_on_gets_answers() {
        let mut network = Network::find(LOOPBACK, Ipv4Addr::LOCALHOST.into()).unwrap();
        network.near_v4 = vec![([192, 0, 2, 7].into(), [255, 255, 255, 0].into())];
        let near = |voice: &Voice, from: &str| voice.is_near(from.parse().unwrap());
        let v4 = Voice::v4(&network, 0).unwrap();
        assert!(near(&v4, "192.0.2.99:0"));
        assert!(!near(&v4, "192.0.3.99:0"));
        assert!(!near(&v4, "192.0.2.99:4000"));
        assert!(!near(&v4, "[fe80::1]:0"));

        let here = "2001:db8:0:7::7".parse().unwrap();
        let v6 = Voice {
            near: Near::V6(vec![(here, Ipv6Addr::from_bits(!0 << 64))], 7),
            ..v4
        };
        assert!(near(&v6, "[2001:db8:0:7::99]:0"));
        assert!(!near(&v6, "[2001:db8:0:8::99]:0"));
        assert!(near(&v6, "[fe80::99%7]:0"));
        assert!(!near(&v6, "[fe80::99%8]:0"));
    }

    #[test]
    fn the_named_network_must_have_the_address() {
        let on = |address: Ipv4Addr| can_announce(LOOPBACK, address.into());
        assert!(on(Ipv4Addr::LOCALHOST).is_ok());
        assert!(on(Ipv4Addr::new(192, 0, 2, 7)).is_err());
        assert!(can_announce("no-such-network", Ipv4Addr::LOCALHOST.into()).is_err());
    }

    /// Over IPv4 and, where this computer has it, over IPv6: it says that it is here, tells of a change, answers
    /// directly when asked to, and says goodbye.
    #[tokio::test]
    async fn a_hub_hears_it_come_change_and_go() {
        let network = Network::find(LOOPBACK, Ipv4Addr::LOCALHOST.into()).unwrap();
        // Any free port will do, so nothing else on this computer hears it.
        let free = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let v4 = Voice::v4(&network, port).unwrap();
        let v6 = Voice::v6(&network, port);
        // A Mac's loopback has the kind of IPv6 address that this needs, Linux's hasn't.
        assert_eq!(v6.is_some(), cfg!(target_os = "macos"));
        let hubs: Vec<Voice> = [Some(v4), v6].into_iter().flatten().collect();

        let (say, latest) = watch::channel(Some(bridge(false)));
        let running = tokio::spawn(run(LOOPBACK, port, latest));
        let [new, paired] = [false, true].map(|it| Records::of(&bridge(it)).unwrap());
        assert_ne!(new.here, paired.here);
        for hub in &hubs {
            hears(&hub.socket, &new.here).await;
        }
        say.send_replace(Some(bridge(true)));
        for hub in &hubs {
            hears(&hub.socket, &paired.here).await;
        }

        // A direct answer comes to this one's own address, and what is for everyone doesn't.
        let alone = socket(Domain::IPV4).unwrap();
        alone.set_multicast_if_v4(&Ipv4Addr::LOCALHOST).unwrap();
        let own = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        alone.bind(&own.into()).unwrap();
        let alone = UdpSocket::from_std(alone.into()).unwrap();
        let ask = question(&["_hap", "_tcp", "local"], PTR, INTERNET | TOP_BIT);
        alone.send_to(&ask, (EVERYONE_V4, port)).await.unwrap();
        hears(&alone, &paired.here).await;

        drop(say);
        for hub in &hubs {
            hears(&hub.socket, &paired.gone).await;
        }
        running.await.unwrap().unwrap();
    }

    async fn hears(hub: &UdpSocket, what: &[u8]) {
        let mut heard = [0; 9000];
        let wait = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (size, _) = hub.recv_from(&mut heard).await.unwrap();
                if heard[..size] == *what {
                    return;
                }
            }
        });
        wait.await.unwrap();
    }
}
