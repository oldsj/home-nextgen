//! Pairs with one TV, or says how it is until you stop it.
//!
//!     cargo run -p tv --example tv -- pair ADDRESS KEYS       asks for the code on the TV, and makes the file KEYS
//!     cargo run -p tv --example tv -- watch ADDRESS KEYS
//!
//! ADDRESS is `127.0.0.1:PORT`, for a pretend TV on this computer. A real TV needs its owner's yes first, see
//! `docs/tv.md`. Then it is the TV's address without a port, and `--real-tv-and-its-owner-said-yes` at the end of the
//! line. Without that flag it never asks anybody for a port, because on a Mac the Mac itself may answer.

use std::{
    env,
    error::Error,
    fs::{File, OpenOptions, read_to_string},
    io::{Write, stdin},
    net::{IpAddr, SocketAddr},
    os::unix::fs::OpenOptionsExt,
    time::SystemTime,
};

use tv::{Keys, Pace, Pairing, Place, Watch};
use zeroize::Zeroizing;

const REAL: &str = "--real-tv-and-its-owner-said-yes";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut words: Vec<String> = env::args().skip(1).collect();
    let real = words.pop_if(|word| word == REAL).is_some();
    let [what, address, file] = words.as_slice() else {
        return Err("pair or watch, then ADDRESS and KEYS".into());
    };
    let place = match address.parse::<SocketAddr>() {
        Ok(address) if real || address.ip().is_loopback() => Place::Port(address),
        Err(_) if real => Place::of(address.parse::<IpAddr>()?),
        _ => return Err(format!("only 127.0.0.1:PORT works without {REAL}").into()),
    };
    match what.as_str() {
        "pair" => pair(place, file).await,
        "watch" => watch(place, file).await,
        _ => Err("pair or watch?".into()),
    }
}

async fn pair(place: Place, file: &str) -> Result<(), Box<dyn Error>> {
    // First the file: a pairing that can't be kept is one more in the TV's list, for nothing.
    let mut keep: File = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    let paired = async {
        let pairing = Pairing::start(place, "home-nextgen").await?;
        println!("which code does the TV show?");
        let mut code = Zeroizing::new(String::new());
        stdin().read_line(&mut code)?;
        let keys = pairing.finish(code.trim()).await?;
        writeln!(keep, "{}", *keys.to_text())?;
        keep.sync_all()?;
        Ok(())
    };
    let paired: Result<(), Box<dyn Error>> = paired.await;
    match &paired {
        Ok(()) => println!("paired"),
        Err(_) => std::fs::remove_file(file)?,
    }
    paired
}

async fn watch(place: Place, file: &str) -> Result<(), Box<dyn Error>> {
    let text = Zeroizing::new(read_to_string(file)?);
    let keys = Keys::from_text(&text).ok_or("those aren't keys")?;
    let mut tv = Watch::start(place, keys, Pace::default());
    while let Some(report) = tv.changed().await {
        let ago = report.since.elapsed().as_secs();
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
        println!("{} {:?}, since {ago} s", now.as_secs(), report.power);
    }
    Err("nobody watches it any more".into())
}
