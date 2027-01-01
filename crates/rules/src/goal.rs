//! A garage door or an alarm: what is known about it, and the one order on its way.
//!
//! This is the smallest part of what the crate `bolt` promises about a lock that a person's order needs. Here it is
//! tested, and not proved:
//!
//! - An order comes only from a person, in a [`GoalOrder`]. Nothing here makes one.
//! - There is at most one, and the newest wins. Its driver gets it once, soon after somebody asked, or never.
//! - Once its driver took it, nothing from before that counts. What is known is what the device says after that, and
//!   only that can say that it is done.
//! - An order to turn on an alarm that rings is refused, and changes nothing.
//! - After a sleep, or a clock that was set back, there is none.
//! - What nobody has heard for too long is unknown, and never "closed" or "off".

use std::time::Duration;

use crate::access::GoalOrder;
use crate::device::{Alarm, Garage, Kind, State};
use crate::lock::{Latest, Report};

const INSTANT: Duration = Duration::from_nanos(1);

/// Where a garage door or an alarm can be told to go. There is no word for closing a garage: somebody may stand under
/// it, so that needs a sensor of its own first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    GarageOpen,
    AlarmOn,
    AlarmOff,
}

impl Goal {
    const fn is_for(self, kind: Kind) -> bool {
        match self {
            Self::GarageOpen => matches!(kind, Kind::Garage),
            Self::AlarmOn | Self::AlarmOff => matches!(kind, Kind::Alarm),
        }
    }

    const fn is_reached(self, state: State) -> bool {
        match self {
            Self::GarageOpen => matches!(state, State::Garage(Garage::Open)),
            // It can notice something at once.
            Self::AlarmOn => matches!(state, State::Alarm(Alarm::On | Alarm::Ringing)),
            Self::AlarmOff => matches!(state, State::Alarm(Alarm::Off)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A report older than this is worth nothing.
    pub max_age: Duration,
    /// An order that its driver hasn't taken after this long is over.
    pub leave_within: Duration,
    /// An order that isn't confirmed after this long is over.
    pub confirm_within: Duration,
}

#[derive(Debug)]
pub enum Event<Waits> {
    /// Time passed. Send one at least every second or so.
    Tick,
    Report(Report<State>),
    /// Somebody who may do so gives an order. `came`: when they asked, which can be before somebody had looked at their
    /// PIN.
    Person {
        order: GoalOrder,
        came: Duration,
        waits: Waits,
    },
    /// A person's newer order was refused before it got here, because nobody knows how old it is. So an older one that no
    /// driver has taken yet is over too.
    Refused,
    /// Nothing known so far can be trusted, such as after the computer slept.
    Forget,
}

/// How an order ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The device says that it is where it was told to go.
    Done,
    /// A person gave another order.
    Replaced,
    /// Its driver didn't take it in time, so nothing happened.
    NotSent,
    /// The driver took it, and the device didn't say in time that it is done.
    NotConfirmed,
    /// It was to turn an alarm on, and that one rings: see [`Keeper::refuses`].
    Rings,
}

/// Looks after one garage door or one alarm. `Waits` is whoever waits for the end of an order.
pub struct Keeper<Waits> {
    kind: Kind,
    limits: Limits,
    now: Duration,
    latest: Latest<Option<State>>,
    sent: Option<Sent<Waits>>,
}

struct Sent<Waits> {
    order: GoalOrder,
    came: Duration,
    /// Its driver has it.
    taken: bool,
    waits: Waits,
}

impl<Waits> Keeper<Waits> {
    /// Nothing is known at first.
    #[must_use]
    pub fn new(kind: Kind, limits: Limits, now: Duration) -> Self {
        Self {
            kind,
            limits,
            now,
            latest: Latest::new(limits.max_age, now),
            sent: None,
        }
    }

    #[must_use]
    pub fn state(&self, now: Duration) -> State {
        let state = self.latest.get(now);
        state.unwrap_or(State::unknown(self.kind))
    }

    /// Whether an order for this goal is refused now, and changes nothing: it is to turn an alarm on, and that one is known
    /// to ring. What a device makes of such an order isn't known, and it must not be a way to silence one without a PIN.
    #[must_use]
    pub fn refuses(&self, now: Duration, goal: Goal) -> bool {
        goal == Goal::AlarmOn && self.state(now) == State::Alarm(Alarm::Ringing)
    }

    /// Takes one event, and returns who waited for an order that is over now. For a person's order that is still on its
    /// way after that, tell the driver to come and [take](Self::take) it.
    pub fn step(&mut self, now: Duration, event: Event<Waits>) -> Vec<(Waits, End)> {
        let mut ended = Vec::new();
        if now < self.now || matches!(event, Event::Forget) {
            self.latest.forget(now);
            let sent = self.sent.take();
            ended.extend(sent.map(|sent| {
                let end = if sent.taken {
                    End::NotConfirmed
                } else {
                    End::NotSent
                };
                (sent.waits, end)
            }));
        }
        self.now = now;
        // First what the time alone changed, or an answer that comes too late would still count.
        ended.extend(self.end_if_over());
        match event {
            Event::Tick | Event::Forget => {}
            Event::Report(Report { value, at }) => {
                let value = Some(value);
                self.latest.take(now, Report { value, at });
            }
            Event::Person { order, waits, .. } if self.refuses(now, order.goal()) => {
                ended.push((waits, End::Rings));
            }
            Event::Person { order, came, waits } => {
                let sent = Sent {
                    order,
                    came,
                    taken: false,
                    waits,
                };
                let before = self.sent.replace(sent);
                ended.extend(before.map(|before| (before.waits, End::Replaced)));
            }
            Event::Refused => {
                let before = self.sent.take_if(|sent| !sent.taken);
                ended.extend(before.map(|before| (before.waits, End::Replaced)));
            }
        }
        ended.extend(self.end_if_over());
        ended
    }

    /// What the driver has to do, once. `None` when there is no order, or it is over. From here on, only what the device
    /// says after this counts, and until then nothing is known.
    pub fn take(&mut self, now: Duration) -> Option<Goal> {
        if now < self.now {
            return None;
        }
        self.now = now;
        if self.is_over().is_some() {
            return None;
        }
        let sent = self.sent.as_mut().filter(|sent| !sent.taken)?;
        sent.taken = true;
        // Also what was true at this very moment.
        self.latest.forget(now + INSTANT);
        Some(sent.order.goal())
    }

    fn end_if_over(&mut self) -> Option<(Waits, End)> {
        let end = self.is_over()?;
        self.sent.take().map(|sent| (sent.waits, end))
    }

    /// How the order on its way ended, if it is over.
    fn is_over(&self) -> Option<End> {
        let sent = self.sent.as_ref()?;
        let goal = sent.order.goal();
        // One from the future makes no sense, so it is over too.
        let age = self.now.checked_sub(sent.came).unwrap_or(Duration::MAX);
        if sent.taken {
            // What is known now was said after its driver took it.
            if goal.is_reached(self.state(self.now)) {
                Some(End::Done)
            } else {
                (age >= self.limits.confirm_within).then_some(End::NotConfirmed)
            }
        } else if age >= self.limits.leave_within || !goal.is_for(self.kind) {
            Some(End::NotSent)
        } else {
            // It can begin to ring while an order waits.
            self.refuses(self.now, goal).then_some(End::Rings)
        }
    }
}
