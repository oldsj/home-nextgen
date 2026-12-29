//! - `house run SETTINGS` runs the service.
//! - `house check SETTINGS` says whether it would start with these, and changes nothing.
//! - `house alive SETTINGS` says whether the service that runs with these answers.
//! - `house ready SETTINGS` says that too, and whether Apple Home can reach it.
//! - `house new-key` makes a key for a caller.
//! - `house new-bridge SETTINGS` makes the bridge for Apple Home and its setup code, once.
//! - `house forget-controllers SETTINGS` unpairs everyone, while the service is stopped.
//! - `house test-warnings SETTINGS` sends one text to the phone, and tells the watcher once.

use std::error::Error;
use std::path::Path;
use std::process::ExitCode;

use house::keys::{KeyHash, new_key};
use house::{Hub, Settings, announcer, apple, http, probe, warnings};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["run", path] => run(path),
        ["check", path] => check(path),
        ["alive", path] => alive(path),
        ["ready", path] => ready(path),
        ["new-key"] => print_new_key(),
        ["new-bridge", path] => new_bridge(path),
        ["forget-controllers", path] => forget_controllers(path),
        ["test-warnings", path] => test_warnings(path),
        // Only the service itself starts this: see `announcer`.
        ["announce", network] => announcer::announce(network).map_err(Into::into),
        _ => Err(
            "usage: house run SETTINGS | house check SETTINGS | house alive SETTINGS | \
                  house ready SETTINGS | house new-key | house new-bridge SETTINGS | \
                  house forget-controllers SETTINGS | house test-warnings SETTINGS"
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
    Ok(Settings::read(Path::new(path)).map_err(|error| format!("{path}: {error}"))?)
}

/// It reads what `run` reads, with the same code. So it finds what would keep the house from starting,
/// while the old one still runs.
fn check(path: &str) -> Result<(), Box<dyn Error>> {
    let settings = read(path)?;
    let nobody_hears = settings.warnings.is_none();
    if let Some(apple) = &settings.apple {
        apple::check(apple).map_err(|error| format!("homekit: {error}"))?;
    }
    Hub::check(settings).map_err(|error| format!("{path}: {error}"))?;
    println!("The settings are right, and so are the files with keys that they name.");
    println!("Nothing was started, and no device or address was tried.");
    if nobody_hears {
        println!("There is no [warnings], so nobody hears when something is wrong.");
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn alive(path: &str) -> Result<(), Box<dyn Error>> {
    Ok(probe::alive(&read(path)?).await?)
}

#[tokio::main(flavor = "current_thread")]
async fn ready(path: &str) -> Result<(), Box<dyn Error>> {
    Ok(probe::ready(&read(path)?).await?)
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

#[tokio::main(flavor = "current_thread")]
async fn test_warnings(path: &str) -> Result<(), Box<dyn Error>> {
    let settings = read(path)?.warnings.ok_or("there is no [warnings] in it")?;
    warnings::Phone::open(&settings)?.test().await?;
    println!(
        "Both were taken. Now look whether they arrived: \"This is only a test.\" on the phone,"
    );
    println!("and a visit just now on the watcher's own page. A watcher may say yes to an address");
    println!("that it doesn't know, and then it never warns.");
    Ok(())
}

/// Runs until somebody stops it.
fn run(path: &str) -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run_until_stopped(path));
    // It drops everything that still runs, and gives nothing another turn. Without this, the end would
    // wait for a slow disk, or for the address of a computer that nobody finds.
    runtime.shutdown_background();
    result
}

/// Ends with SIGTERM or Ctrl-C, or when something breaks. Then the service manager should start it
/// again: a house without its rules is worse than one that restarts.
///
/// The pairing file is always whole: it is saved in one go, without giving up its turn, so no stop comes
/// in between.
async fn run_until_stopped(path: &str) -> Result<(), Box<dyn Error>> {
    // First of all: the first process of a container never hears a signal that it didn't ask for.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut settings = read(path)?;
    apple::log_too();
    let apple = settings.apple.take();
    // Before anything starts, and only once: when the address is taken, that is probably this service, and
    // two of them would both act on the same devices.
    let listener = TcpListener::bind(settings.listen).await?;
    let hub = Hub::start(settings).map_err(|error| format!("{path}: {error}"))?;
    eprintln!("house: listening on {}", listener.local_addr()?);
    tokio::select! {
        _ = terminate.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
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
