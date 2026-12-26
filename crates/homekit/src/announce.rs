//! Telling Apple Home that the bridge is here (mDNS, also known as Bonjour).

use std::net::IpAddr;

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};

/// What the network may know about the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Only this machine hears it.
    pub fn loopback() -> Result<Self, mdns_sd::Error> {
        Self::on(IfKind::LoopbackV4)
    }

    /// Everything on this interface's network hears it, for example on `eth0`.
    pub fn interface(name: &str) -> Result<Self, mdns_sd::Error> {
        Self::on(IfKind::Name(name.to_owned()))
    }

    fn on(only: IfKind) -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        daemon.disable_interface(IfKind::All)?;
        daemon.enable_interface(only)?;
        Ok(Self(daemon))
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
