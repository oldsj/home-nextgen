//! The bolt: what is known about it and its door, auto-lock, and the one order on its way.
//!
//! Every order goes through [`Keeper`], a person's too, so there is never more than one, and
//! an order is over the moment it stops being safe.
//!
//! The rules themselves are in the crate `bolt`, where a prover checks them. This is only the way
//! in: it turns times into numbers, and orders into [`BoltOrder`]s and back.

use std::fmt;
use std::time::Duration;

use crate::access::BoltOrder;
use crate::device::{Bolt, Door, Turn};

pub use bolt::{Alert, Look, Outcome};

/// Something a sensor said, with the time it was true, which can be before it arrived.
/// All times here count from the same moment, such as the start of the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report<T> {
    pub value: T,
    pub at: Duration,
}

impl<T> Report<T> {
    fn plain(self) -> bolt::Report<T> {
        bolt::Report {
            value: self.value,
            at: nanoseconds(self.at),
        }
    }
}

/// A time, or how long something may take, as a plain number. Whatever is too large for that
/// becomes the largest number, which is 584 years.
///
/// That is safe, because "now" never gets there: it counts from the start of the service. Before
/// that, nothing is decided in another way. A report from after it is still from the future, no
/// report is too old for a limit that long, and no wait and no order gets that far.
pub(crate) fn nanoseconds(time: Duration) -> u64 {
    u64::try_from(time.as_nanos()).unwrap_or(u64::MAX)
}

/// The newest report, for as long as it can be trusted. `T::default()` is unknown.
#[derive(Clone, Debug)]
pub struct Latest<T>(bolt::Latest<T>);

impl<T: Copy + Default> Latest<T> {
    #[must_use]
    pub fn new(max_age: Duration, now: Duration) -> Self {
        Self(bolt::Latest::new(nanoseconds(max_age), nanoseconds(now)))
    }

    /// Unknown from now on. A report from before now won't change that.
    pub fn forget(&mut self, now: Duration) {
        self.0.forget(nanoseconds(now));
    }

    /// Takes a report in. One that is older than the newest is late and doesn't count, and one
    /// from the future makes no sense, so the state is unknown.
    pub fn take(&mut self, now: Duration, report: Report<T>) {
        self.0.take(nanoseconds(now), report.plain());
    }

    /// What is known now. Too old is unknown, and so is a time before the report.
    #[must_use]
    pub fn get(&self, now: Duration) -> T {
        self.0.get(nanoseconds(now)).unwrap_or_default()
    }

    /// The time of the newest report, or since when nothing is known.
    #[must_use]
    pub const fn at(&self) -> Duration {
        Duration::from_nanos(self.0.at)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Auto-lock after this long. `None`: the bolt only moves when a person asks.
    pub delay: Option<Duration>,
    /// A door report older than this is worth nothing.
    pub door_max_age: Duration,
    /// The same for the bolt.
    pub bolt_max_age: Duration,
    /// An order that isn't confirmed after this long is over.
    pub confirm_within: Duration,
    /// Auto-lock stops after this many orders in a row that didn't lock.
    pub tries: u8,
    /// Somebody should look when the door wasn't known to be locked for this long, whatever the
    /// reason.
    pub too_long: Duration,
    /// That time only starts over when the door is known to be locked for this long without a
    /// break.
    pub believe_after: Duration,
}

#[derive(Debug)]
pub enum Event {
    /// Time passed. Send one at least every second or so.
    Tick,
    Door(Report<Door>),
    Bolt(Report<Bolt>),
    /// Somebody who may do so asks for the bolt to move.
    Person(BoltOrder),
    /// The driver took the order on its way: from now on the bolt may move, and what the lock
    /// says after this is about this order.
    Taken,
    /// Nothing known so far can be trusted, such as after the computer slept.
    Forget,
}

/// What to do now, in this order.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    /// Send this order to the lock.
    Move(BoltOrder),
    /// The order sent before is over. From now on it may not move the bolt, even if it is
    /// still on its way.
    End(Outcome),
    /// The person's order is refused, because the door is open.
    Refuse,
}

/// Looks after one bolt and its door.
///
/// Auto-lock orders the bolt to lock when, for the whole delay and without a break, the door
/// was known to be closed and the bolt was known to be unlocked. Anything that breaks this
/// starts the delay again: another state, silence, a late report that says otherwise, a
/// person's order, a restart, time that goes backwards.
#[derive(Clone)]
pub struct Keeper(bolt::Keeper);

impl fmt::Debug for Keeper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keeper")
            .field("door", &self.door())
            .field("bolt", &self.bolt())
            .field("tries", &self.tries())
            .field("alert", &self.alert())
            .field("look", &self.needs_a_look())
            .finish_non_exhaustive()
    }
}

impl Keeper {
    /// Nothing is known at first, so after a restart the delay starts again.
    #[must_use]
    pub fn new(limits: Limits, now: Duration) -> Self {
        let limits = bolt::Limits {
            delay: limits.delay.map(nanoseconds),
            door_max_age: nanoseconds(limits.door_max_age),
            bolt_max_age: nanoseconds(limits.bolt_max_age),
            confirm_within: nanoseconds(limits.confirm_within),
            tries: limits.tries,
            too_long: nanoseconds(limits.too_long),
            believe_after: nanoseconds(limits.believe_after),
        };
        Self(bolt::Keeper::new(limits, nanoseconds(now)))
    }

    #[must_use]
    pub fn door(&self) -> Door {
        self.0.door()
    }

    #[must_use]
    pub fn bolt(&self) -> Bolt {
        self.0.bolt()
    }

    #[must_use]
    pub fn alert(&self) -> Option<Alert> {
        self.0.alert()
    }

    /// Whether the door hasn't been known to be locked for too long, or a person's order to lock
    /// failed. That stands beside the alert.
    #[must_use]
    pub fn needs_a_look(&self) -> Look {
        self.0.needs_a_look()
    }

    /// The bolt was out in an open door, and wasn't known to be unlocked since then. So a closed door
    /// may only lean on it, and doesn't count as locked.
    #[must_use]
    pub fn may_lean_on_bolt(&self) -> bool {
        self.0.may_lean_on_bolt()
    }

    /// How many orders auto-lock has given since the bolt was last locked or the door open. After
    /// a jam it is all that it had.
    #[must_use]
    pub fn tries(&self) -> u8 {
        self.0.tries()
    }

    /// Takes one event and says what to do.
    pub fn step(&mut self, now: Duration, event: Event) -> Vec<Act> {
        let mut asked = None;
        let event = match event {
            Event::Tick => bolt::Event::Tick,
            Event::Door(report) => bolt::Event::Door(report.plain()),
            Event::Bolt(report) => bolt::Event::Bolt(report.plain()),
            Event::Person(order) => bolt::Event::Person(asked.insert(order).turn()),
            Event::Taken => bolt::Event::Taken,
            Event::Forget => bolt::Event::Forget,
        };
        let acts = self.0.step(nanoseconds(now), event);
        acts.into_iter()
            .filter_map(|act| match act {
                bolt::Act::Move(turn) => order(turn, &mut asked).map(Act::Move),
                bolt::Act::End(outcome) => Some(Act::End(outcome)),
                bolt::Act::Refuse => Some(Act::Refuse),
            })
            .collect()
    }
}

/// The order that goes to the lock. An unlock is the very one that a person gave: nothing here can
/// make another. The proof says that there always is one. If it were wrong, nothing would move.
fn order(turn: Turn, asked: &mut Option<BoltOrder>) -> Option<BoltOrder> {
    match turn {
        Turn::Lock => Some(BoltOrder::lock()),
        Turn::Unlock => asked.take().filter(|order| order.turn() == Turn::Unlock),
    }
}
