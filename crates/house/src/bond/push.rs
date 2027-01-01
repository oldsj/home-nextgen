//! Bond's push over UDP ("BPUP"). It is in beta and packets get lost, and anybody on the network can
//! write a sender's address on one. So a push never says how a fan is, only that it is time to ask.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use serde::Deserialize;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep};

/// The Bond forgets who didn't ask again for 125 seconds. A router on the way may forget a quiet conversation
/// in less than a minute, and then no push gets through.
const ASK_AGAIN: Duration = Duration::from_secs(25);
const AFTER_AN_ERROR: Duration = Duration::from_secs(10);
/// A longer packet is cut off, and then it isn't JSON any more.
const MAX_PACKET: usize = 4 * 1024;

/// Says so whenever the Bond pushes something about the state of this device. It never returns.
pub(crate) async fn listen(address: SocketAddrV4, device: &str, news: mpsc::Sender<()>) {
    loop {
        // Not worth a line in the log: the driver also asks without it.
        let _ = follow(address, device, &news).await;
        sleep(AFTER_AN_ERROR).await;
    }
}

async fn follow(address: SocketAddrV4, device: &str, news: &mpsc::Sender<()>) -> io::Result<()> {
    let here = if address.ip().is_loopback() {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let socket = UdpSocket::bind((here, 0)).await?;
    // From here on the system drops packets from anybody else.
    socket.connect(address).await?;
    let mut again = interval(ASK_AGAIN);
    again.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut packet = vec![0; MAX_PACKET];
    loop {
        tokio::select! {
            _ = again.tick() => { socket.send(b"\n").await?; }
            received = socket.recv_from(&mut packet) => {
                let (length, from) = received?;
                // One could have come in before `connect`.
                if from == SocketAddr::V4(address)
                    && packet.get(..length).is_some_and(|packet| is_about(packet, device))
                {
                    // Full means that it is known already.
                    let _ = news.try_send(());
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Packet {
    /// Not in the answer to a subscription, or in an error.
    t: Option<String>,
}

fn is_about(packet: &[u8], device: &str) -> bool {
    let Ok(Packet { t: Some(topic) }) = serde_json::from_slice(packet) else {
        return false;
    };
    let pushed = topic
        .strip_prefix("devices/")
        .and_then(|rest| rest.strip_suffix("/state"));
    // A Bond may leave out zeros at the start of an ID, or add them.
    let id = |text: &str| u64::from_str_radix(text, 16).ok();
    pushed
        .and_then(id)
        .is_some_and(|pushed| Some(pushed) == id(device))
}
