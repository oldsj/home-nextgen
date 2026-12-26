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
use std::io::Write as _;

pub mod apple;
mod bond;
pub mod http;
mod hub;
pub mod keys;
pub mod pretend;
pub mod settings;

pub use hub::{Changes, Device, Front, Hub, SendError};
pub use settings::Settings;

/// One line on standard error, where a service manager picks it up. Unlike `eprintln!` it
/// doesn't panic when nobody reads it.
fn log(line: fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{line}");
}
