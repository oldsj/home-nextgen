//! Whether an Apple TV or a Google TV is on. For Google TV see [`cast::Watch`]. It needs no pairing.
//!
//! [`Watch`] keeps one connection to one TV, over the protocol that Apple's own remote uses, and says whether the TV is
//! on, off, or not known, and since when. It gives the TV no orders: there is no code for a button, for sleep, wake or
//! apps. `docs/tv.md` says how it knows, and what nobody has tried yet, such as whether a sleeping TV stays dark.
//!
//! First somebody has to pair, once, with the code that the TV shows:
//!
//! ```no_run
//! # async fn run() -> Result<(), tv::Error> {
//! use tv::{Pace, Pairing, Place, Watch};
//!
//! let place = Place::of([192, 0, 2, 9].into());
//! let pairing = Pairing::start(place, "Tide Cottage").await?;
//! let keys = pairing.finish("1234").await?; // keep `keys.to_text()` where only its owner can read it
//!
//! let mut tv = Watch::start(place, keys, Pace::default());
//! while let Some(report) = tv.changed().await {
//!     println!("{:?}", report.power);
//! }
//! # Ok(())
//! # }
//! ```

pub mod cast;
mod crypto;
mod dns;
mod frames;
mod keys;
mod opack;
mod pairing;
#[cfg(any(test, feature = "pretend"))]
pub mod pretend;
mod session;
mod srp;
#[cfg(test)]
mod tests;
mod tlv;
mod watch;

use std::fmt;

use tokio::net::TcpStream;

pub use keys::Keys;
pub use watch::{Pace, Place, Power, Report, Watch, Why};

use frames::{Link, SETUP_NEXT, SETUP_START};
use pairing::{Challenge, Exchange, setup_start};
use session::exchange;

/// Why pairing didn't work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The TV can't be reached, or stopped answering.
    Unreachable,
    /// It isn't the code on the screen, or it isn't four digits.
    WrongCode,
    /// The TV wants to be left alone for a while, because of too many wrong codes or somebody else who is pairing.
    Later,
    /// The TV doesn't allow it. That is a setting on the TV.
    Refused,
    /// Bad luck with the numbers, once in 256 times. Start again.
    TryAgain,
    /// It said something that makes no sense.
    Odd,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unreachable => "the TV doesn't answer",
            Self::WrongCode => "that isn't the code on the TV",
            Self::Later => "the TV wants us to wait before trying again",
            Self::Refused => "the TV doesn't allow it",
            Self::TryAgain => "it didn't work out this time, start again",
            Self::Odd => "the TV's answer makes no sense",
        })
    }
}

impl std::error::Error for Error {}

impl From<Why> for Error {
    fn from(why: Why) -> Self {
        match why {
            Why::Odd => Self::Odd,
            _ => Self::Unreachable,
        }
    }
}

/// A pairing that waits for the code.
pub struct Pairing {
    link: Link<TcpStream>,
    challenge: Challenge,
    name: String,
}

/// What Apple sends along with every message of a pairing.
const HINT: Option<(&str, u64)> = Some(("_pwTy", 1));

impl Pairing {
    /// Makes the TV show a code. The TV will list us under this name.
    ///
    /// # Errors
    /// When the TV can't be reached or doesn't want to.
    pub async fn start(place: Place, name: &str) -> Result<Self, Error> {
        let within = Pace::default().answer;
        let mut link = Link::new(place.connect(within).await?);
        let kinds = (SETUP_START, SETUP_NEXT);
        let answer = exchange(&mut link, kinds, &setup_start(), HINT, within).await?;
        Ok(Self {
            link,
            challenge: Challenge::read(&answer)?,
            name: name.chars().take(64).collect(),
        })
    }

    /// Takes the code from the TV's screen. Each code is good for one try.
    ///
    /// # Errors
    /// When it is the wrong code, or the TV went away.
    pub async fn finish(mut self, code: &str) -> Result<Keys, Error> {
        if code.len() != 4 || !code.bytes().all(|digit| digit.is_ascii_digit()) {
            return Err(Error::WrongCode);
        }
        let within = Pace::default().answer;
        let kinds = (SETUP_NEXT, SETUP_NEXT);
        let (message, guess) = self.challenge.answer(code)?;
        let answer = exchange(&mut self.link, kinds, &message, HINT, within).await?;
        let (message, pairing) = Exchange::start(guess, &answer, &self.name)?;
        let answer = exchange(&mut self.link, kinds, &message, HINT, within).await?;
        pairing.finish(&answer)
    }
}
