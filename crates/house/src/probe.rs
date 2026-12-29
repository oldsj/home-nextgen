//! Whether the service that runs with these settings is well, for whoever looks after it from the same
//! computer, such as Kubernetes. It asks through what the service listens on anyway, so that needs no
//! new port, and it has no key.
//!
//! A device that is out of reach never matters here. A restart wouldn't bring it back.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::Settings;

const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// What anybody without a key gets.
const REFUSED: &[u8] = b"HTTP/1.1 401 ";

/// Whether the service answers. The API, the rules and Apple Home take turns on one thread, so this one
/// answer says that none of them is stuck.
///
/// # Errors
/// When it doesn't, or something else does.
pub async fn alive(settings: &Settings) -> Result<(), String> {
    let ask = async {
        let mut stream = TcpStream::connect(settings.listen).await?;
        let request = b"GET /devices HTTP/1.1\r\nhost: house\r\nconnection: close\r\n\r\n";
        stream.write_all(request).await?;
        let mut answer = [0; REFUSED.len()];
        stream.read_exact(&mut answer).await?;
        Ok::<_, std::io::Error>(answer)
    };
    match timeout(ANSWERS_WITHIN, ask).await {
        Ok(Ok(answer)) if answer == REFUSED => Ok(()),
        Ok(Ok(_)) => Err(format!("{}: that isn't the service", settings.listen)),
        Ok(Err(error)) => Err(format!("{}: {error}", settings.listen)),
        Err(_) => Err(format!("{}: no answer", settings.listen)),
    }
}

/// Whether it answers, and Apple Home can reach it too, if the settings want that.
///
/// # Errors
/// When one of them isn't so.
pub async fn ready(settings: &Settings) -> Result<(), String> {
    alive(settings).await?;
    match &settings.apple {
        Some(apple) if !is_open_here(apple.listen).await => Err(format!(
            "it runs, but isn't in Apple Home: nothing here listens on {}. The log says why",
            apple.listen
        )),
        _ => Ok(()),
    }
}

/// When this computer hasn't got the address, another one may answer there, such as an old copy of the
/// service. To an address of its own, a computer speaks from that same address.
pub(crate) async fn is_open_here(address: SocketAddr) -> bool {
    let stream = timeout(ANSWERS_WITHIN, TcpStream::connect(address)).await;
    matches!(stream, Ok(Ok(stream)) if stream.local_addr().is_ok_and(|own| own.ip() == address.ip()))
}
