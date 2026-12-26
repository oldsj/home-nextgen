//! `house run SETTINGS` runs the service. `house new-key` makes a key for a caller.

use std::error::Error;
use std::process::ExitCode;

use house::keys::{KeyHash, new_key};
use house::{Hub, Settings, http};
use tokio::net::TcpListener;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["run", path] => run(path),
        ["new-key"] => print_new_key(),
        _ => Err("usage: house run SETTINGS | house new-key".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("house: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print_new_key() -> Result<(), Box<dyn Error>> {
    let key = new_key()?;
    println!("key, for the caller only: {key}");
    println!("key_hash, for the settings: {}", KeyHash::of(&key).to_hex());
    Ok(())
}

/// Runs until something breaks. Then the service manager should start it again: a house without
/// its rules is worse than one that restarts.
#[tokio::main(flavor = "current_thread")]
async fn run(path: &str) -> Result<(), Box<dyn Error>> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    let settings = Settings::parse(&text).map_err(|error| format!("{path}: {error}"))?;
    let listener = TcpListener::bind(settings.listen).await?;
    let hub = Hub::start(settings);
    eprintln!("house: listening on {}", listener.local_addr()?);
    // Without a time zone on this computer, this shows UTC, and so do the rules.
    let time = jiff::ZonedDateTime::now().strftime("%H:%M");
    eprintln!("house: the local time is {time}");
    tokio::select! {
        result = http::serve(listener, hub.clone()) => Ok(result?),
        () = hub.run() => Err("the rules stopped".into()),
    }
}
