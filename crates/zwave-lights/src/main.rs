//! Runs right beside Z-Wave JS UI, and lets our service use the lights and plugs that its own settings
//! name. It has no words for anything else there, whoever asks: see `guard.rs`.
//!
//! - `zwave-lights run SETTINGS` runs it. Nothing in its files ends it: when they say something else, it starts anew
//!   with that, and when they are wrong or say `stopped = true`, it has no connection until they are others.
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
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::Notify;
use tokio::time::timeout;
use zwave_lights::keys;

use guard::{Gate, Settings};
use lights::Lights;
use line::Problem;

/// How often to look whether its files say something else.
const LOOK_EVERY: Duration = Duration::from_secs(10);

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
        ["check", file] => check(file).map_err(Into::into),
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

fn read(file: &str) -> Result<Settings, String> {
    Settings::read(Path::new(file)).map_err(|why| format!("{file}: {why}"))
}

/// Does something with the file that holds our keys.
fn keys<T>(of: &Settings, how: fn(&Path) -> Result<T, String>) -> Result<T, String> {
    how(&of.keys).map_err(|why| format!("keys: {why}"))
}

fn check(file: &str) -> Result<(), String> {
    keys(&read(file)?, keys::call)?;
    println!("The settings and the keys are right.");
    Ok(())
}

fn new_keys(folder: &str) -> Result<(), Box<dyn Error>> {
    keys::make(Path::new(folder))?;
    println!(
        "house.pem is for our service, and zwave-lights.pem for this program. Each holds a key:"
    );
    println!("bring it where it belongs, and leave no copy here. If one is lost, make both anew.");
    Ok(())
}

/// The settings to run with, and two numbers that are others when one of the files says something else. An error is
/// a reason to have no connection.
fn look(file: &str) -> Result<(Settings, [u64; 2]), String> {
    // The numbers first, and then what is in there. If that changes in between, the next look sees it.
    let text = keys::number(&fs::read(file).unwrap_or_default());
    let settings = read(file)?;
    if settings.stopped {
        return Err("the settings say `stopped = true`".into());
    }
    let seen = [text, keys(&settings, keys::seen)?];
    Ok((settings, seen))
}

/// Runs until somebody ends it. Then our service hears at once that nobody is there any more.
#[tokio::main(flavor = "current_thread")]
async fn run(file: &str) -> Result<(), Box<dyn Error>> {
    // First of all: the first process of a container never hears a signal that it didn't ask for.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let hangup = signal(SignalKind::hangup())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
        () = stay(file, hangup) => {}
    }
    Ok(())
}

/// Starts anew whenever the files say something else. It never returns, whatever is wrong with them.
async fn stay(file: &str, mut hangup: Signal) {
    let (mut gate, mut last) = (Gate::default(), Ok(()));
    loop {
        let ended = start(file, &mut gate, &mut hangup).await;
        gate.close();
        if let Err(why) = &ended {
            if ended != last {
                log(format_args!("no connection: {why}"));
            }
            pause(&mut hangup).await;
        }
        last = ended;
    }
}

/// Runs with what the files say now, until they say something else. Nothing stays of it but how much the radio had
/// to do.
async fn start(file: &str, gate: &mut Gate, hangup: &mut Signal) -> Result<(), String> {
    let (settings, seen) = look(file)?;
    let config = keys(&settings, keys::call)?;
    log(format_args!("starts with {} lights", settings.lights.len()));
    let shared = Shared {
        lights: RefCell::new(Lights::new(settings.lights, Instant::now())),
        for_house: Notify::new(),
        for_radio: Notify::new(),
    };
    let same = async {
        while look(file).is_ok_and(|(_, now)| now == seen) {
            pause(hangup).await;
        }
    };
    tokio::select! {
        () = same => {}
        () = radio::run(&shared, gate, &settings.radio) => {}
        () = house::run(&shared, &settings.house, config) => {}
    }
    Ok(())
}

/// Waits for the next look at the files. Who can't wait sends a SIGHUP.
async fn pause(hangup: &mut Signal) {
    let _ = timeout(LOOK_EVERY, hangup.recv()).await;
}
