//! What is known about one device, and since when.
//!
//! A radio program sends what it remembers in the same way as what it just heard. So a message
//! counts from the time at which the program last heard the device, which it has to say itself.

use std::fmt;
use std::time::Duration;

use jiff::Timestamp;
use rules::{Level, State};
use tokio::time::Instant;

/// Two clocks are never quite the same.
const CLOCKS_DIFFER: Duration = Duration::from_secs(5);

/// One message about a device, in our words. What it doesn't say is `None`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Said {
    /// Only for a light or a plug.
    pub on: Option<bool>,
    pub brightness: Option<Level>,
    /// Only for a sensor.
    pub sensor: Option<State>,
    /// When the radio program last heard the device, by its own clock.
    pub heard: Option<Timestamp>,
}

/// Why a message isn't believed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    Odd,
    /// It doesn't say when the device was heard.
    NoTime,
    /// The program heard the device later than now.
    Ahead,
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Odd => "what Zigbee2MQTT says about it makes no sense",
            Self::NoTime => {
                "Zigbee2MQTT doesn't say when it heard it. It needs `last_seen`, see docs/design.md"
            }
            Self::Ahead => "the clock of Zigbee2MQTT is ahead of ours",
        })
    }
}

/// One connection to a device: from when the radio program can be heard until it is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Session(pub u64);

#[derive(Clone, Default)]
pub(super) struct Heard {
    /// `None` without a broker.
    pub session: Option<Session>,
    /// How often the radio program said that it is there. Then it is worth asking again.
    pub starts: u64,
    pub on: Option<bool>,
    pub brightness: Option<Level>,
    pub sensor: Option<State>,
    last: Option<Last>,
}

#[derive(Clone, Copy)]
struct Last {
    /// When the device was heard, by the program's clock.
    stamp: Timestamp,
    /// The same by ours, or a little earlier. `None`: nobody can tell.
    at: Option<Instant>,
    /// When we got the message.
    arrived: Instant,
}

impl Heard {
    /// Nothing is known any more. From now on only something new counts.
    pub fn forget(&mut self) {
        *self = Self {
            session: self.session,
            starts: self.starts,
            ..Self::default()
        };
    }

    /// When the device was last heard, by the program's clock.
    pub fn stamp(&self) -> Option<Timestamp> {
        self.last.map(|last| last.stamp)
    }

    /// The same by ours.
    pub fn at(&self) -> Option<Instant> {
        self.last?.at
    }

    /// Takes one message in. `now` and `clock` are the same moment.
    pub fn take(&mut self, said: &Said, now: Instant, clock: Timestamp) -> Result<(), Trouble> {
        let Some(stamp) = said.heard else {
            self.forget();
            return Err(Trouble::NoTime);
        };
        if self.last.is_some_and(|last| stamp < last.stamp) {
            // Remembered from before what we know already.
            return Ok(());
        }
        let by_order = self.last.and_then(|last| {
            if stamp > last.stamp {
                // Heard again since that message, so not before it. That is true whatever the clocks
                // say.
                Some(last.arrived)
            } else {
                last.at
            }
        });
        let at = by_clock(stamp, now, clock).max(by_order);
        self.last = Some(Last {
            stamp,
            at,
            arrived: now,
        });
        self.on = said.on.or(self.on);
        self.brightness = said.brightness.or(self.brightness);
        self.sensor = said.sensor.or(self.sensor);
        if at.is_none() {
            return Err(Trouble::Ahead);
        }
        Ok(())
    }
}

fn by_clock(stamp: Timestamp, now: Instant, clock: Timestamp) -> Option<Instant> {
    let age = clock.duration_since(stamp);
    match Duration::try_from(age) {
        Ok(age) => now.checked_sub(age),
        Err(_) => (age.unsigned_abs() <= CLOCKS_DIFFER).then_some(now),
    }
}

/// A device may round a brightness.
pub(super) fn near(one: Level, other: Level) -> bool {
    one.percent().abs_diff(other.percent()) <= 1
}
