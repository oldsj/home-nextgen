//! Runs right beside Z-Wave JS UI, and lets our service use the lights and plugs that its own settings
//! name. It has no words for anything else there, whoever asks: see `guard.rs`.
//!
//! - `zwave-lights run SETTINGS` runs it.
//! - `zwave-lights check SETTINGS` says whether it would start with these, and tries no address.
//! - `zwave-lights new-keys FOLDER` makes the keys for it and for our service, once.

mod guard;
mod heard;
mod house;
mod lights;
mod line;
mod radio;
mod socket;

use std::cell::RefCell;
use std::error::Error;
use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Notify;
use tokio_rustls::rustls::ClientConfig;
use zwave_lights::keys;

use guard::Settings;
use lights::Lights;
use line::Problem;

/// What the two halves of this program share. Both run in turn in one task, and neither keeps the lights
/// while it waits.
struct Shared {
    lights: RefCell<Lights>,
    /// There may be something to say to our service, or to the radio program.
    for_house: Notify,
    for_radio: Notify,
}

/// A line in the log. It names lights and says what is wrong, in our own words, and never in those of the
/// radio program: a lock's codes could be among them.
fn log(line: fmt::Arguments<'_>) {
    // Nobody may be there to read it.
    let _ = writeln!(std::io::stderr(), "zwave-lights: {line}");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run", file] => run(file),
        ["check", file] => read(file).map(|_| println!("The settings and the keys are right.")),
        ["new-keys", folder] => new_keys(folder),
        _ => Err("usage: zwave-lights run SETTINGS | zwave-lights check SETTINGS | zwave-lights new-keys FOLDER".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log(format_args!("{error}"));
            ExitCode::FAILURE
        }
    }
}

fn read(file: &str) -> Result<(Settings, ClientConfig), Box<dyn Error>> {
    let settings = Settings::read(Path::new(file)).map_err(|why| format!("{file}: {why}"))?;
    let config = keys::call(&settings.keys)
        .map_err(|why| format!("keys: {}: {why}", settings.keys.display()))?;
    Ok((settings, config))
}

fn new_keys(folder: &str) -> Result<(), Box<dyn Error>> {
    keys::make(Path::new(folder))?;
    println!(
        "house.pem is for our service, and zwave-lights.pem for this program. Each holds a key:"
    );
    println!("bring it where it belongs, and leave no copy here. If one is lost, make both anew.");
    Ok(())
}

/// Runs until somebody stops it. Then our service hears at once that nobody is there any more.
#[tokio::main(flavor = "current_thread")]
async fn run(file: &str) -> Result<(), Box<dyn Error>> {
    // First of all: the first process of a container never hears a signal that it didn't ask for.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (settings, config) = read(file)?;
    let shared = Shared {
        lights: RefCell::new(Lights::new(settings.lights, Instant::now())),
        for_house: Notify::new(),
        for_radio: Notify::new(),
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
        () = radio::run(&shared, settings.gate) => {}
        () = house::run(&shared, &settings.house, config) => {}
    }
    Ok(())
}
