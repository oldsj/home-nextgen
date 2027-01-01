//! Watch a pretend Google TV. A real one needs the owner's yes first. See docs/tv.md.

use std::{env, net::SocketAddr, time::Duration};

use tv::cast::{Pace, Watch};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let pace = Pace::default();
    let tv = match args.as_slice() {
        [address, yes] if yes == "--real-tv-and-its-owner-said-yes" => {
            Watch::start(address.parse()?, pace)
        }
        [address]
            if let Ok(local) = address.parse::<SocketAddr>()
                && local.ip() == std::net::Ipv4Addr::LOCALHOST =>
        {
            Watch::local(local.port(), pace)
        }
        _ => {
            return Err(
                "use 127.0.0.1:PORT for a pretend TV. A real TV needs the owner's yes".into(),
            );
        }
    };
    // The power alone isn't enough here: a TV may leave out whether it sleeps, and still say other things.
    let mut last = None;
    loop {
        let (report, facts) = (tv.now(), tv.facts());
        if last.replace((report.power, facts)) != Some((report.power, facts)) {
            let facts = facts.map_or_else(String::new, |facts| format!(", {facts}"));
            println!(
                "{:?}, since {} s{facts}",
                report.power,
                report.since.elapsed().as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
