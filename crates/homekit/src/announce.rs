//! Telling Apple Home that the bridge is here (mDNS, also known as Bonjour).

use std::io::{self, ErrorKind};
use std::net::IpAddr;
use std::time::Duration;

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use serde::{Deserialize, Serialize};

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

/// Announces on one network interface, for as long as it lives.
pub struct Mdns(ServiceDaemon);

impl Mdns {
    /// Everything on this interface's network hears it, for example on `eth0`. `address` is where the bridge
    /// listens. It fails unless this interface is up and has it right now: otherwise the bridge would be on
    /// another network than the one that was named, or nobody would hear the announcement.
    pub fn interface(name: &str, address: IpAddr) -> io::Result<Self> {
        Self::check(name, address)?;
        let daemon = ServiceDaemon::new().map_err(io::Error::other)?;
        let only = daemon.disable_interface(IfKind::All);
        only.and_then(|()| daemon.enable_interface(IfKind::Name(name.to_owned())))
            .map_err(io::Error::other)?;
        Ok(Self(daemon))
    }

    /// Whether an announcement on this interface would be heard, and lead to this address. mDNS leaves out an
    /// interface that isn't up when it starts, and those that go to one other computer, such as a VPN.
    pub fn check(name: &str, address: IpAddr) -> io::Result<()> {
        let ready = if_addrs::get_if_addrs()?.iter().any(|interface| {
            interface.name == name
                && interface.ip() == address
                && interface.is_oper_up()
                && !interface.is_p2p()
        });
        if ready {
            return Ok(());
        }
        let why = format!("the network interface {name} isn't up with the address {address}");
        Err(io::Error::new(ErrorKind::AddrNotAvailable, why))
    }

    /// Says goodbye, and waits until that is out, but never long. Without it the network remembers the bridge for
    /// a while.
    pub fn end(self) {
        if let Ok(done) = self.0.shutdown() {
            let _ = done.recv_timeout(Duration::from_secs(1));
        }
    }
}

impl Announce for Mdns {
    fn announce(&self, bridge: &Announcement) {
        let host = format!("{}.local.", bridge.device_id.replace(':', ""));
        let txt = bridge.txt();
        let service = |address: &str| {
            ServiceInfo::new(
                "_hap._tcp.local.",
                &bridge.name,
                &host,
                address,
                bridge.port,
                &txt[..],
            )
        };
        let info = if bridge.address.is_unspecified() {
            service("").map(ServiceInfo::enable_addr_auto) // whatever the interface has
        } else {
            service(&bridge.address.to_string())
        };
        if let Err(error) = info.and_then(|info| self.0.register(info)) {
            log::error!("can't announce the bridge: {error}");
        }
    }
}

impl Drop for Mdns {
    fn drop(&mut self) {
        // It says goodbye on its own thread.
        let _ = self.0.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn the_named_network_must_have_the_address() {
        // What this computer calls itself: Linux or a Mac.
        let on = |address: Ipv4Addr| ["lo", "lo0"].map(|name| Mdns::check(name, address.into()));
        assert!(on(Ipv4Addr::LOCALHOST).iter().any(Result::is_ok));
        assert!(on(Ipv4Addr::new(192, 0, 2, 7)).iter().all(Result::is_err));
        assert!(Mdns::check("no-such-network", Ipv4Addr::LOCALHOST.into()).is_err());
    }
}
