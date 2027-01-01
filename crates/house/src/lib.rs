//! The service, as a library: [`Hub`] holds the house, and a front end such as the HTTP API or
//! `HomeKit` works with it through a [`Front`], as a named caller with that caller's permissions.
//!
//! ```no_run
//! # async fn example(settings: house::Settings) -> Option<()> {
//! let hub = house::Hub::start(settings).ok()?;
//! let front = hub.front("homekit")?;
//! let mut changes = front.changes();
//! loop {
//!     let device = changes.next().await;
//!     println!("{} is {:?}", device.name, device.state);
//! }
//! # }
//! ```

use std::fmt;
use std::sync::LazyLock;

pub mod announcer;
pub mod apple;
mod asked;
mod bond;
pub mod http;
mod hub;
pub mod keys;
mod lines;
mod outside;
pub mod pins;
pub mod pretend;
pub mod probe;
mod radio;
mod screen_time;
mod secrets;
pub mod settings;
pub mod warnings;
mod zwave_lights;

pub use hub::{Changes, Device, Front, Hub, NewPass, PinError, RightPin, SendError, Ticket};
pub use settings::Settings;

/// One line for the log. Unlike `eprintln!` it doesn't panic or wait when nobody reads it, so it is
/// fine to use while the house is locked.
fn log(line: fmt::Arguments<'_>) {
    LINES.say(line);
}

/// The same for everything about a lock, and for each order with a PIN. That is the record of who unlocked, so
/// no line is left out, however often it comes. Only somebody with a key can make it come often.
fn record(line: fmt::Arguments<'_>) {
    LINES.record(line);
}

static LINES: LazyLock<lines::Lines> = LazyLock::new(|| lines::Lines::start(std::io::stderr()));
