//! - `house run SETTINGS` runs the service.
//! - `house new-key` makes a key for a caller.
//! - `house new-bridge SETTINGS` makes the bridge for Apple Home and its setup code, once.
//! - `house forget-controllers SETTINGS` unpairs everyone, while the service is stopped.

use std::error::Error;
use std::process::ExitCode;

use house::keys::{KeyHash, new_key};
use house::{Hub, Settings, apple, http};
use tokio::net::TcpListener;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["run", path] => run(path),
        ["new-key"] => print_new_key(),
        ["new-bridge", path] => new_bridge(path),
        ["forget-controllers", path] => forget_controllers(path),
        _ => Err(
            "usage: house run SETTINGS | house new-key | house new-bridge SETTINGS | \
                  house forget-controllers SETTINGS"
                .into(),
        ),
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

fn read(path: &str) -> Result<Settings, Box<dyn Error>> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    Ok(Settings::parse(&text).map_err(|error| format!("{path}: {error}"))?)
}

fn new_bridge(path: &str) -> Result<(), Box<dyn Error>> {
    let settings = read(path)?.apple.ok_or("there is no [homekit] in it")?;
    println!("setup code: {}", apple::create(&settings)?);
    println!("Keep a copy of the state file somewhere safe. Without it, the whole home has to be");
    println!("set up again.");
    Ok(())
}

fn forget_controllers(path: &str) -> Result<(), Box<dyn Error>> {
    let settings = read(path)?.apple.ok_or("there is no [homekit] in it")?;
    apple::forget_controllers(&settings)?;
    let code_file = settings.setup_code_file().display();
    println!(
        "Nobody is paired any more. From the next start, whoever has the setup code can pair."
    );
    println!("If somebody has it who shouldn't, delete {code_file} first, and make a new one with");
    println!("`house new-bridge`.");
    Ok(())
}

/// Runs until something breaks. Then the service manager should start it again: a house without
/// its rules is worse than one that restarts.
#[tokio::main(flavor = "current_thread")]
async fn run(path: &str) -> Result<(), Box<dyn Error>> {
    let mut settings = read(path)?;
    apple::log_too();
    let apple = settings.apple.take();
    let listener = TcpListener::bind(settings.listen).await?;
    let hub = Hub::start(settings).map_err(|error| format!("{path}: {error}"))?;
    eprintln!("house: listening on {}", listener.local_addr()?);
    // Without a time zone on this computer, this shows UTC, and so do the rules.
    let time = jiff::ZonedDateTime::now().strftime("%H:%M");
    eprintln!("house: the local time is {time}");
    tokio::select! {
        result = http::serve(listener, hub.clone()) => Ok(result?),
        () = hub.run() => Err("the rules stopped".into()),
        never = async {
            match apple {
                Some(apple) => apple::serve(apple, &hub).await,
                None => std::future::pending().await,
            }
        } => match never {},
    }
}
