//! A connection that always comes back: this program has two of them.

use std::cell::Cell;
use std::fmt;
use std::io::{self, ErrorKind};
use std::time::Duration;

use tokio::time::sleep;

use crate::log;

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// Why there is no connection, or why it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    NoConnection,
    /// One side doesn't take the other's certificate.
    NotTrusted,
    Gone,
    Silent,
    /// The radio program doesn't speak our version of its language.
    OtherLanguage,
    Odd,
    /// The radio program starts anew, and what we know of its nodes is over.
    Anew,
    /// This program wanted to say more than the radio may hear. That would be a mistake of ours.
    TooMuch,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoConnection => "it can't be reached",
            Self::NotTrusted => "one of the two certificates isn't right",
            Self::Gone => "it hung up",
            Self::Silent => "it doesn't answer",
            Self::OtherLanguage => "it is too old or too new for this program",
            Self::Odd => "what it says makes no sense to this program",
            Self::Anew => "it starts anew",
            Self::TooMuch => "this program asked too much of it",
        })
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            // Only rustls says more about it.
            ErrorKind::InvalidData if error.get_ref().is_some() => Self::NotTrusted,
            ErrorKind::InvalidData => Self::Odd,
            _ => Self::Gone,
        }
    }
}

/// Who is at the other end, and what the log says about it.
pub struct Line {
    who: &'static str,
    told: Cell<Option<Result<(), Problem>>>,
    pause: Cell<Duration>,
}

impl Line {
    pub const fn new(who: &'static str) -> Self {
        Self {
            who,
            told: Cell::new(None),
            pause: Cell::new(FIRST_PAUSE),
        }
    }

    /// The other side is there, and it is the right one.
    pub fn connected(&self) {
        self.pause.set(FIRST_PAUSE);
        self.tell(Ok(()));
    }

    /// Waits before the next try, longer each time.
    pub async fn ended(&self, why: Problem) {
        self.tell(Err(why));
        sleep(self.pause.get()).await;
        self.pause.set((self.pause.get() * 2).min(LONGEST_PAUSE));
    }

    fn tell(&self, now: Result<(), Problem>) {
        if self.told.replace(Some(now)) != Some(now) {
            match now {
                Ok(()) => log(format_args!("{}: connected", self.who)),
                Err(why) => log(format_args!("{}: {why}", self.who)),
            }
        }
    }
}
