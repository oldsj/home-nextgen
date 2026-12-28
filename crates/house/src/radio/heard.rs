//! What is known about one device, and since when.
//!
//! A radio program sends what it remembers in the same way as what it just heard. So a message
//! counts from the time at which the program heard it from the device, which it has to say itself.

use std::fmt;
use std::time::Duration;

use jiff::Timestamp;
use rules::{Level, State};
use tokio::time::Instant;

use crate::settings::Speech;

/// Two clocks are never quite the same.
pub(super) const CLOCKS_DIFFER: Duration = Duration::from_secs(5);

/// One message about a device, in our words. What it doesn't say is `None`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Said {
    /// Only for a light or a plug.
    pub on: Option<bool>,
    pub brightness: Option<Level>,
    /// Only for a sensor.
    pub sensor: Option<State>,
    /// What a plug uses. A message can leave it out.
    pub watts: Option<Watts>,
    /// When the radio program heard this from the device, by its own clock. Zigbee2MQTT can only say
    /// when it last heard anything at all from it.
    pub heard: Option<Timestamp>,
}

/// What a plug says about the watts that it uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Watts {
    Known(u32),
    /// It says something that makes no sense.
    Odd,
}

/// Why a message isn't believed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    Odd,
    /// It doesn't say when the device was heard.
    NoTime,
    /// The program heard the device later than now.
    Ahead,
    /// It heard it earlier than what it said before.
    Back,
}

impl Trouble {
    pub fn with(self, speech: Speech) -> impl fmt::Display {
        let (program, setting) = match speech {
            Speech::Zigbee => ("Zigbee2MQTT", "`last_seen`"),
            Speech::ZWave => ("Z-Wave JS UI", "the payload type \"JSON Time-Value\""),
        };
        match self {
            Self::Odd => format!("what {program} says about it makes no sense"),
            Self::NoTime => format!(
                "{program} doesn't say when it heard it. It needs {setting}, see docs/design.md"
            ),
            Self::Ahead => format!("the clock of {program} is ahead of ours"),
            Self::Back => format!(
                "{program} says that it heard it earlier than what it said before. Was a clock set back?"
            ),
        }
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
    /// When it was said on this connection that the program is gone. What was true before that is no
    /// sign that it is back.
    pub gone: Option<Instant>,
    /// When the program couldn't reach the device, by the program's clock.
    dead: Option<Timestamp>,
    pub on: Option<bool>,
    pub brightness: Option<Level>,
    pub sensor: Option<State>,
    last: Option<Last>,
    /// How many messages were taken in, ever.
    pub messages: u64,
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
    /// The connection to the program is a new one, or the program was said to be gone.
    pub fn begin(&mut self, session: Option<Session>, gone: Option<Instant>) {
        *self = Self {
            session,
            gone,
            starts: self.starts,
            messages: self.messages,
            ..Self::default()
        };
    }

    /// Nothing is known any more. From now on only something new counts.
    pub fn forget(&mut self) {
        *self = Self {
            session: self.session,
            starts: self.starts,
            gone: self.gone,
            dead: self.dead,
            messages: self.messages,
            ..Self::default()
        };
    }

    /// The program can't reach the device. Only what it hears after that counts, and after everything
    /// that it said before: its clock may have been set back.
    pub fn died(&mut self, when: Option<Timestamp>, clock: Timestamp) {
        // With a time from the future, nothing would count until then.
        let when = when.filter(|when| !is_ahead(*when, clock));
        self.dead = self.dead.max(self.stamp()).max(when);
        self.forget();
    }

    /// Whether the device spoke within `max_age`, and since the program was gone.
    pub fn is_there(&self, max_age: Duration) -> bool {
        let at = self.at().filter(|at| Some(*at) >= self.gone);
        at.is_some_and(|at| at.elapsed() < max_age)
    }

    /// When the device was last heard, by the program's clock.
    pub fn stamp(&self) -> Option<Timestamp> {
        self.last.map(|last| last.stamp)
    }

    /// The same by ours.
    pub fn at(&self) -> Option<Instant> {
        self.last?.at
    }

    /// Whether a message says nothing else than what is known.
    fn agrees(&self, said: &Said) -> bool {
        (said.on.is_none() || said.on == self.on)
            && (said.brightness.is_none() || said.brightness == self.brightness)
            && (said.sensor.is_none() || said.sensor == self.sensor)
    }

    /// Takes one message in. `now` and `clock` are the same moment.
    pub fn take(
        &mut self,
        said: &Said,
        speech: Speech,
        now: Instant,
        clock: Timestamp,
    ) -> Result<(), Trouble> {
        let Some(stamp) = said.heard else {
            self.forget();
            return Err(Trouble::NoTime);
        };
        if let Some(last) = self.last
            && stamp < last.stamp
        {
            // Remembered from before what we know already. Or it is new, and the program's clock was set
            // back: nobody can tell. If it says the same, only a last time that is still to come shows
            // that.
            //
            // This one isn't believed yet, but the next one can be. That is no way for an old "closed": a
            // program remembers only the newest, and that is at least this one.
            if self.agrees(said) && !is_ahead(last.stamp, clock) {
                return Ok(());
            }
            self.forget();
            return Err(Trouble::Back);
        }
        if let Some(dead) = self.dead
            && stamp <= dead
        {
            // From before it was dead. When that time is still to come, the clocks were set back. Then
            // what the program remembers can look new, and only what was heard just now is new.
            if !is_ahead(dead, clock) || !is_now(stamp, clock) {
                return Ok(());
            }
            self.dead = None;
        }
        // Not for Z-Wave JS UI: without a broker it collects what it hears, and sends it all later.
        let in_order = speech == Speech::Zigbee;
        let by_clock = by_clock(stamp, now, clock);
        let at = match self.last {
            None => by_clock,
            Some(last) if stamp == last.stamp => last.at,
            // Heard again since that message, so not before it. That is true whatever the clocks say.
            Some(last) if in_order => by_clock.max(Some(last.arrived)),
            // Not before the last one, even when our own clock was set forward since then.
            Some(last) => by_clock.map(|at| last.at.map_or(at, |last| at.max(last))),
        };
        if at.is_none() && !in_order {
            // Its clock may be set right, and then this mustn't be the newest any more.
            self.forget();
            return Err(Trouble::Ahead);
        }
        self.messages += 1;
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

/// As far as two clocks can tell.
fn is_now(stamp: Timestamp, clock: Timestamp) -> bool {
    stamp.duration_since(clock).unsigned_abs() <= CLOCKS_DIFFER
}

/// Nothing can have been heard then, so a clock was wrong or was set back.
fn is_ahead(stamp: Timestamp, clock: Timestamp) -> bool {
    stamp > clock && !is_now(stamp, clock)
}

fn by_clock(stamp: Timestamp, now: Instant, clock: Timestamp) -> Option<Instant> {
    let age = clock.duration_since(stamp);
    match Duration::try_from(age) {
        Ok(age) => now.checked_sub(age),
        Err(_) => is_now(stamp, clock).then_some(now),
    }
}

/// A device may round a brightness.
pub(super) fn near(one: Level, other: Level) -> bool {
    one.percent().abs_diff(other.percent()) <= 1
}
