//! The way to our service. This program calls it, and nobody can call this program.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::split;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;
use zwave_lights::keys::HOUSE;
use zwave_lights::words::{self, FromLights, GONE_AFTER, HERE_EVERY};

use crate::Shared;
use crate::line::{Line, Problem};

const CONNECT_WITHIN: Duration = Duration::from_secs(10);

/// Stays connected. It never returns.
pub async fn run(shared: &Shared, address: &str, config: ClientConfig) {
    let config = TlsConnector::from(Arc::new(config));
    let line = Line::new("the house");
    loop {
        let stream = timeout(CONNECT_WITHIN, connect(address, &config)).await;
        let why = match stream.unwrap_or(Err(Problem::NoConnection)) {
            Ok(stream) => talk(shared, stream, &line).await.err(),
            Err(why) => Some(why),
        };
        shared.lights.borrow_mut().house_gone();
        line.ended(why.unwrap_or(Problem::Gone)).await;
    }
}

async fn connect(address: &str, config: &TlsConnector) -> Result<TlsStream<TcpStream>, Problem> {
    let name = ServerName::try_from(HOUSE).map_err(|_| Problem::Odd)?;
    let stream = TcpStream::connect(address).await;
    let stream = stream.map_err(|_| Problem::NoConnection)?;
    stream.set_nodelay(true)?;
    Ok(config.connect(name, stream).await?)
}

/// One connection, until it ends.
async fn talk(shared: &Shared, stream: TlsStream<TcpStream>, line: &Line) -> Result<(), Problem> {
    let (mut reader, mut writer) = split(stream);
    let listen = async {
        // It has taken our certificate once it says something.
        let mut known = false;
        loop {
            let word = timeout(GONE_AFTER, words::read(&mut reader)).await;
            let word = word.map_err(|_| Problem::Silent)??;
            let mut lights = shared.lights.borrow_mut();
            if !known {
                known = true;
                line.connected();
                lights.house_came();
            }
            lights.house_said(word, Instant::now());
            if lights.swamped() {
                return Err(Problem::Odd);
            }
            shared.for_house.notify_one();
            shared.for_radio.notify_one();
        }
    };
    let speak = async {
        let mut due = Instant::now();
        loop {
            let now = Instant::now();
            let word = if now >= due {
                due = now + HERE_EVERY;
                let clock = shared.lights.borrow().clock(now);
                Some(FromLights::Here { clock })
            } else {
                shared.lights.borrow_mut().word()
            };
            if let Some(word) = word {
                let written = timeout(GONE_AFTER, words::write(&mut writer, &word)).await;
                written.map_err(|_| Problem::Silent)??;
                continue;
            }
            tokio::select! {
                () = shared.for_house.notified() => {}
                () = sleep(due - now) => {}
            }
        }
    };
    tokio::select! { why = listen => why, why = speak => why }
}
