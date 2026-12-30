//! Unlocking with a parent's PIN: who asks, for which lock, and whether it unlocks.
//!
//! What is decided here is decided in the crate `pin`, where a prover checks it. This is only the way in: it
//! turns callers and locks into numbers, times into nanoseconds, and a right PIN into a [`BoltOrder`]. A PIN
//! itself never gets here.
//!
//! One try goes like this:
//!
//! 1. [`Guard::ask`] with a new number that nobody can guess. That is the ticket.
//! 2. [`Guard::try_pin`] when a PIN comes in with that number. If it says [`Answer::Look`]:
//! 3. Save [`Guard::to_save`], so that the try counts whatever happens next. If that fails, go on with `false`.
//! 4. Look at the PIN, and say with [`Guard::looked`] whether it is right.

use std::sync::Arc;
use std::time::Duration;

use pin::Event;

use crate::access::{BoltOrder, Caller, Denied};
use crate::device::{Command, Kind, Turn};
use crate::lock::nanoseconds;

/// More callers than this can't have a ticket.
pub const MOST_SCREENS: usize = pin::SCREENS;
/// How long a ticket is good.
pub const TICKET_LASTS: Duration = Duration::from_nanos(pin::TICKET_LASTS);

/// Looks after all tries, from all screens together. There must be one for the whole house.
pub struct Guard {
    guard: pin::Guard,
    /// Every caller who may unlock with a PIN. Its place is its number.
    screens: Vec<Arc<str>>,
    locks: Vec<Arc<str>>,
}

/// What has to outlive a restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// How many PINs in a row were wrong, or never turned out to be right.
    pub wrong: u32,
    /// How much time has passed for sure since the last of them. Less is always safe.
    pub waited: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The ticket is good from now on.
    Good,
    /// Save, then look at the PIN.
    Look(Looking),
    /// The PIN is right. This order is for this lock. `wrong`: how many PINs were wrong since the last right one,
    /// from all screens together, or never turned out to be right.
    Unlock {
        lock: Arc<str>,
        order: BoltOrder,
        wrong: u32,
    },
    /// It is wrong. After as many more there is a pause, and with 0 it has begun.
    Wrong { tries_left: u32 },
    /// For this long, nobody looks at a PIN. This one wasn't looked at.
    Paused { left: Duration },
    /// Somebody is looking at another PIN right now. This one wasn't looked at and doesn't count.
    Busy,
    /// The ticket isn't good, or not any more.
    NoTicket,
}

/// A PIN that somebody may look at now. It has to come back with the result.
#[derive(Debug, PartialEq, Eq)]
pub struct Looking(pin::Ticket);

impl Guard {
    /// Goes on with what was saved before. `callers` can be all there are.
    #[must_use]
    pub fn start<'a>(
        callers: impl IntoIterator<Item = &'a Caller>,
        locks: Vec<Arc<str>>,
        saved: Saved,
        now: Duration,
    ) -> Self {
        let callers = callers.into_iter();
        let screens = callers.filter(|caller| needs_pin(caller).is_ok());
        let saved = pin::Saved {
            wrong: saved.wrong,
            waited: nanoseconds(saved.waited),
        };
        Self {
            screens: screens.map(|caller| Arc::clone(caller.name())).collect(),
            locks,
            guard: pin::Guard::start(saved, nanoseconds(now)),
        }
    }

    #[must_use]
    pub fn to_save(&self) -> Saved {
        let saved = self.guard.to_save();
        Saved {
            wrong: saved.wrong,
            waited: Duration::from_nanos(saved.waited),
        }
    }

    /// For how much longer nobody looks at a PIN. `None`: there is no pause.
    #[must_use]
    pub fn pause_left(&self) -> Option<Duration> {
        let left = Duration::from_nanos(self.guard.pause_left());
        (!left.is_zero()).then_some(left)
    }

    /// Somebody wants to unlock, and asks for a ticket. `number` is new, and nobody can guess it.
    ///
    /// # Errors
    /// When the caller may not unlock with a PIN.
    pub fn ask(
        &mut self,
        now: Duration,
        caller: &Caller,
        lock: &str,
        number: u128,
    ) -> Result<Answer, Denied> {
        let ticket = self.ticket(caller, lock, number)?;
        Ok(self.step(now, Event::Ask(ticket)))
    }

    /// A PIN came in, with the number of a ticket.
    ///
    /// # Errors
    /// When the caller may not unlock with a PIN.
    pub fn try_pin(
        &mut self,
        now: Duration,
        caller: &Caller,
        lock: &str,
        number: u128,
    ) -> Result<Answer, Denied> {
        let ticket = self.ticket(caller, lock, number)?;
        Ok(self.step(now, Event::Try(ticket)))
    }

    /// Somebody has looked at it. `right` is `false` too when that didn't work.
    pub fn looked(&mut self, now: Duration, looking: Looking, right: bool) -> Answer {
        let Looking(ticket) = looking;
        self.step(now, Event::Looked { ticket, right })
    }

    /// Time passed. Send one now and then, or a clock that is set back later hides how much of a pause was
    /// over.
    pub fn tick(&mut self, now: Duration) {
        self.guard.step(nanoseconds(now), Event::Tick);
    }

    /// Nobody knows how much time has passed, such as after the computer slept.
    pub fn forget(&mut self, now: Duration) {
        self.guard.step(nanoseconds(now), Event::Forget);
    }

    fn ticket(&self, caller: &Caller, lock: &str, number: u128) -> Result<pin::Ticket, Denied> {
        needs_pin(caller)?;
        if !caller.includes(lock) {
            return Err(Denied::Unseen);
        }
        let place = |names: &[Arc<str>], name: &str| names.iter().position(|it| **it == *name);
        Ok(pin::Ticket {
            screen: place(&self.screens, caller.name()).ok_or(Denied::Unseen)?,
            device: place(&self.locks, lock).ok_or(Denied::Unseen)?,
            number,
        })
    }

    fn step(&mut self, now: Duration, event: Event) -> Answer {
        let asked = match event {
            Event::Try(ticket) => Some(ticket),
            _ => None,
        };
        match self.guard.step(nanoseconds(now), event) {
            pin::Answer::Good => Answer::Good,
            // It only says so to a try.
            pin::Answer::Look => asked.map_or(Answer::NoTicket, |it| Answer::Look(Looking(it))),
            pin::Answer::Unlock(word) => match self.locks.get(word.ticket().device) {
                Some(lock) => Answer::Unlock {
                    lock: Arc::clone(lock),
                    wrong: word.wrong(),
                    order: BoltOrder::unlock(word),
                },
                // It was in the list when it got its ticket.
                None => Answer::NoTicket,
            },
            pin::Answer::Wrong { tries_left } => Answer::Wrong { tries_left },
            pin::Answer::Paused { left } => Answer::Paused {
                left: Duration::from_nanos(left),
            },
            pin::Answer::Busy => Answer::Busy,
            // It says nothing only when nobody asked.
            pin::Answer::NoTicket | pin::Answer::Nothing => Answer::NoTicket,
        }
    }
}

/// Whether this caller may unlock, and only with a PIN. Somebody who may do it without one gets no ticket.
fn needs_pin(caller: &Caller) -> Result<(), Denied> {
    match caller.allow(Kind::Lock, Command::Turn(Turn::Unlock)) {
        Err(Denied::NeedsPin) => Ok(()),
        Ok(_) => Err(Denied::WrongKind),
        Err(denied) => Err(denied),
    }
}
