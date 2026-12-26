//! The bolt: what is known about it and its door, auto-lock, and the one order on its way.
//!
//! Every order goes through [`Keeper`], a person's too, so there is never more than one, and
//! an order is over the moment it stops being safe.

use std::time::Duration;

use crate::access::BoltOrder;
use crate::device::{Bolt, Door, Turn};

/// Something a sensor said, with the time it was true, which can be before it arrived.
/// All times here count from the same moment, such as the start of the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report<T> {
    pub value: T,
    pub at: Duration,
}

/// The newest report, for as long as it can be trusted. `T::default()` is unknown.
#[derive(Clone, Debug)]
pub struct Latest<T> {
    report: Report<T>,
    max_age: Duration,
}

impl<T: Copy + Default> Latest<T> {
    #[must_use]
    pub fn new(max_age: Duration, now: Duration) -> Self {
        let report = Report {
            value: T::default(),
            at: now,
        };
        Self { report, max_age }
    }

    /// Unknown from now on. A report from before now won't change that.
    pub fn forget(&mut self, now: Duration) {
        self.report = Report {
            value: T::default(),
            at: now,
        };
    }

    /// Takes a report in. One that is older than the newest is late and doesn't count, and one
    /// from the future makes no sense, so the state is unknown.
    pub fn take(&mut self, now: Duration, report: Report<T>) {
        if report.at > now {
            self.forget(now);
        } else if report.at >= self.report.at {
            self.report = report;
        }
    }

    /// What is known now. Too old is unknown, and so is a time before the report.
    #[must_use]
    pub fn get(&self, now: Duration) -> T {
        match now.checked_sub(self.report.at) {
            Some(age) if age <= self.max_age => self.report.value,
            _ => T::default(),
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The lock says the bolt is where it was ordered to be.
    Done,
    Jammed,
    /// The lock didn't say so in time.
    NotConfirmed,
    /// The door opened, or for auto-lock, nobody knows any more that it is closed.
    DoorNotClosed,
    /// A person gave another order.
    Replaced,
    /// Time went backwards, or everything known was thrown away.
    Forgotten,
}

/// Something a person should look at. It ends when the bolt is locked or the door is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
    Jammed,
    /// Auto-lock used up its tries, and the door is still unlocked.
    NotLocking,
}

#[derive(Clone, Copy, Debug)]
struct Sent {
    turn: Turn,
    by_rule: bool,
    at: Duration,
    taken: Option<Duration>,
}

/// Looks after one bolt and its door.
///
/// Auto-lock orders the bolt to lock when, for the whole delay and without a break, the door
/// was known to be closed and the bolt was known to be unlocked. Anything that breaks this
/// starts the delay again: another state, silence, a late report that says otherwise, a
/// person's order, a restart, time that goes backwards.
#[derive(Clone, Debug)]
pub struct Keeper {
    limits: Limits,
    now: Duration,
    door: Latest<Door>,
    bolt: Latest<Bolt>,
    /// Since when the door is known closed and the bolt known unlocked, without a break.
    waiting_since: Option<Duration>,
    /// The one order on its way.
    sent: Option<Sent>,
    /// Orders by auto-lock since the bolt was last locked or the door last open.
    tries: u8,
    alert: Option<Alert>,
    /// The newest report that the bolt is locked or the door open. A jam before that is over. One
    /// from later still alerts, even if the door stayed open after that report: rather too often
    /// than too rarely.
    good_at: Duration,
}

impl Keeper {
    /// Nothing is known at first, so after a restart the delay starts again.
    #[must_use]
    pub fn new(limits: Limits, now: Duration) -> Self {
        Self {
            limits,
            now,
            door: Latest::new(limits.door_max_age, now),
            bolt: Latest::new(limits.bolt_max_age, now),
            waiting_since: None,
            sent: None,
            tries: 0,
            alert: None,
            good_at: now,
        }
    }

    #[must_use]
    pub fn door(&self) -> Door {
        self.door.get(self.now)
    }

    #[must_use]
    pub fn bolt(&self) -> Bolt {
        self.bolt.get(self.now)
    }

    #[must_use]
    pub const fn alert(&self) -> Option<Alert> {
        self.alert
    }

    /// How many orders auto-lock has given since the bolt was last locked or the door open.
    #[must_use]
    pub const fn tries(&self) -> u8 {
        self.tries
    }

    /// Takes one event and says what to do.
    pub fn step(&mut self, now: Duration, event: Event) -> Vec<Act> {
        let mut acts = Vec::new();
        if now < self.now {
            // The ages of all reports are wrong now.
            self.forget(now, &mut acts);
        }
        self.now = now;
        // First what the time alone changed. Otherwise a report that ends a long silence would
        // hide that there was one, and an answer that comes too late would still count.
        self.check_waiting();
        self.check_sent(&mut acts);

        match event {
            Event::Tick => {}
            Event::Door(report) => {
                // Even a late one: the door wasn't closed all the time, so auto-lock's order
                // should not have been given.
                if report.value != Door::Closed {
                    self.waiting_since = None;
                    if self.sent.is_some_and(|sent| sent.by_rule) {
                        self.end(Outcome::DoorNotClosed, &mut acts);
                    }
                }
                self.door.take(now, report);
            }
            Event::Bolt(report) => {
                if report.value != Bolt::Unlocked {
                    self.waiting_since = None;
                }
                self.bolt.take(now, report);
                // Even a late one: something pushed against the bolt.
                if report.value == Bolt::Jammed && report.at >= self.good_at {
                    self.jammed();
                }
            }
            Event::Person(order) => self.person(order, &mut acts),
            Event::Taken => {
                if let Some(sent) = &mut self.sent {
                    sent.taken.get_or_insert(now);
                }
            }
            Event::Forget => self.forget(now, &mut acts),
        }

        self.check_waiting();
        self.check_sent(&mut acts);
        self.check_tries();
        self.auto_lock(&mut acts);
        acts
    }

    /// A person's order.
    ///
    /// Locking is refused while the door is known to be open: the bolt would stick out, hit the
    /// frame, and the lock would say "locked" about an open door. It is allowed while the door
    /// is unknown, because a sensor with an empty battery must not keep a person from locking
    /// up at night. Unlocking is never refused, so that nobody is kept in.
    fn person(&mut self, order: BoltOrder, acts: &mut Vec<Act>) {
        if order.turn() == Turn::Lock && self.door() == Door::Open {
            acts.push(Act::Refuse);
            return;
        }
        self.end(Outcome::Replaced, acts);
        self.waiting_since = None;
        self.sent = Some(Sent {
            turn: order.turn(),
            by_rule: false,
            at: self.now,
            taken: None,
        });
        acts.push(Act::Move(order));
    }

    fn forget(&mut self, now: Duration, acts: &mut Vec<Act>) {
        self.end(Outcome::Forgotten, acts);
        self.door.forget(now);
        self.bolt.forget(now);
        self.good_at = self.good_at.min(now);
    }

    fn end(&mut self, outcome: Outcome, acts: &mut Vec<Act>) {
        if self.sent.take().is_some() {
            acts.push(Act::End(outcome));
        }
    }

    fn check_waiting(&mut self) {
        if self.door() == Door::Closed && self.bolt() == Bolt::Unlocked {
            self.waiting_since.get_or_insert(self.now);
        } else {
            self.waiting_since = None;
        }
    }

    /// Is the order on its way over?
    fn check_sent(&mut self, acts: &mut Vec<Act>) {
        let Some(sent) = self.sent else { return };
        // What the lock said before its driver took a person's order is no answer to it: it can
        // still be about the order before. Auto-lock only sends one while the bolt is known to be
        // unlocked, so for that any other state is news.
        let about_it = sent.taken.is_some_and(|taken| self.bolt.report.at > taken);
        let answer = if sent.by_rule || about_it {
            self.bolt()
        } else {
            Bolt::Unknown
        };
        let outcome = match (sent.turn, answer, self.door()) {
            (Turn::Lock, Bolt::Locked, _) | (Turn::Unlock, Bolt::Unlocked, _) => Outcome::Done,
            (_, Bolt::Jammed, _) => Outcome::Jammed,
            (Turn::Lock, _, Door::Open) => Outcome::DoorNotClosed,
            (Turn::Lock, _, Door::Unknown) if sent.by_rule => Outcome::DoorNotClosed,
            _ if self.now.saturating_sub(sent.at) >= self.limits.confirm_within => {
                Outcome::NotConfirmed
            }
            _ => return,
        };
        self.end(outcome, acts);
    }

    /// Only a locked bolt or an open door gives auto-lock new tries. A connection that comes
    /// and goes doesn't, and a jam uses them all up.
    fn check_tries(&mut self) {
        let locked = (self.bolt() == Bolt::Locked).then_some(self.bolt.report.at);
        let open = (self.door() == Door::Open).then_some(self.door.report.at);
        if let Some(at) = locked.max(open) {
            self.tries = 0;
            self.alert = None;
            self.good_at = self.good_at.max(at);
        }
        if self.bolt() == Bolt::Jammed {
            self.jammed();
        }
        // Whatever is known by now: the last try is over, and nobody saw the bolt lock.
        if self.sent.is_none() && self.tries >= self.limits.tries {
            self.alert.get_or_insert(Alert::NotLocking);
        }
    }

    fn jammed(&mut self) {
        self.tries = self.limits.tries;
        self.alert = Some(Alert::Jammed);
    }

    /// The only place a rule moves the bolt.
    fn auto_lock(&mut self, acts: &mut Vec<Act>) {
        let (Some(delay), Some(since)) = (self.limits.delay, self.waiting_since) else {
            return;
        };
        if self.sent.is_some() || self.now.saturating_sub(since) < delay {
            return;
        }
        if self.tries >= self.limits.tries {
            return;
        }
        self.tries += 1;
        self.sent = Some(Sent {
            turn: Turn::Lock,
            by_rule: true,
            at: self.now,
            taken: None,
        });
        acts.push(Act::Move(BoltOrder::lock()));
    }
}
