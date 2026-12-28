//! Turns off a plug when what is behind it starts to heat again.
//!
//! A machine with a warming plate heats once because somebody wants it, and then again and again, to
//! keep warm what nobody drinks. All times here count from the same moment, such as the start of the
//! service. The time of day doesn't matter.

use std::sync::Arc;
use std::time::Duration;

use crate::device::Setting;
use crate::timed::Known;

/// How long to wait before the next try.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// An order is over after this long. What the plug said before that can be from before the order.
const ORDER_TAKES: Duration = Duration::from_secs(10);
/// So many orders in a row that didn't turn it off are enough.
const TRIES: u8 = 5;
/// The same when nobody knows whether they did.
const GIVE_UP_AFTER: Duration = Duration::from_secs(10 * 60);

/// What counts as heating again.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// From here on it heats.
    pub watts: u32,
    /// It has to go on heating for this long.
    pub lasts: Duration,
    /// A start counts only when the plug has been on for this long without a break.
    pub after: Duration,
    /// Watts that were said longer ago than this aren't known any more.
    pub max_age: Duration,
}

/// What there is to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Send this order. It always turns the plug off.
    Order(Setting),
    /// It was never seen to be off. Said once.
    GiveUp,
}

/// Looks after one plug.
///
/// - **Only a new start counts:** the watts were known to be below the limit, and then weren't, after the
///   plug had been on for the whole time. So a first heating can be as long as it wants.
/// - It gives an order only while both the plug and its watts are known, and the plug is on.
/// - Everything starts over when the plug is off, somebody else gives an order, or the clock jumped. When
///   nobody knows whether the plug is on, the time that it was on starts over.
/// - An order that didn't work comes again after a minute, if the plug said "on" since. Not knowing
///   anything for a while doesn't end that, because the first order may have been lost.
#[derive(Clone, Debug)]
pub struct HeatsAgain {
    plug: Arc<str>,
    limits: Limits,
    /// Since when it is known to be on without a break.
    on_since: Option<Duration>,
    heat: Heat,
    trying: Trying,
}

#[derive(Clone, Copy, Debug)]
enum Heat {
    Unknown,
    Below {
        said: Duration,
    },
    /// Not known to be below before that, so nobody knows when it began.
    Above {
        said: Duration,
    },
    Started {
        at: Duration,
        said: Duration,
    },
}

#[derive(Clone, Copy, Debug)]
enum Trying {
    No,
    Yes {
        first: Duration,
        last: Duration,
        tries: u8,
    },
    GaveUp,
}

impl HeatsAgain {
    #[must_use]
    pub const fn new(plug: Arc<str>, limits: Limits) -> Self {
        Self {
            plug,
            limits,
            on_since: None,
            heat: Heat::Unknown,
            trying: Trying::No,
        }
    }

    #[must_use]
    pub const fn plug(&self) -> &Arc<str> {
        &self.plug
    }

    /// Call it for every change of the plug, so that nothing is missed between two ticks.
    pub fn changed(&mut self, now: Duration, is_on: Option<bool>) {
        match is_on {
            Some(true) => {
                self.on_since.get_or_insert(now);
            }
            Some(false) => {
                self.on_since = None;
                self.trying = Trying::No;
            }
            None => {
                self.on_since = None;
                if matches!(self.trying, Trying::GaveUp) {
                    self.trying = Trying::No;
                }
            }
        }
    }

    /// What the plug said about its watts, and when. `None`: it makes no sense.
    pub fn measured(&mut self, at: Duration, watts: Option<u32>) {
        let said = self.heat.said();
        if said.is_some_and(|said| at < said) {
            // It came late.
            return;
        }
        let is_gap = said.is_none_or(|said| at - said > self.limits.max_age);
        let before = if is_gap { Heat::Unknown } else { self.heat };
        self.heat = match (watts, before) {
            (None, _) => Heat::Unknown,
            (Some(watts), _) if watts < self.limits.watts => Heat::Below { said: at },
            (_, Heat::Below { .. }) => Heat::Started { at, said: at },
            (_, Heat::Started { at: began, .. }) => Heat::Started {
                at: began,
                said: at,
            },
            (_, Heat::Unknown | Heat::Above { .. }) => Heat::Above { said: at },
        };
    }

    /// Somebody else gave an order for the plug. `true`: this ended the tries to turn it off.
    pub fn overruled(&mut self, now: Duration) -> bool {
        self.on_since = self.on_since.map(|_| now);
        let trying = std::mem::replace(&mut self.trying, Trying::No);
        matches!(trying, Trying::Yes { .. })
    }

    /// The computer slept, or its clock jumped: nobody knows what happened.
    pub fn forget(&mut self) {
        self.on_since = None;
        self.heat = Heat::Unknown;
        self.trying = Trying::No;
    }

    /// Call it every second or so. `plug` is `None` when its state isn't known.
    pub fn tick(&mut self, now: Duration, plug: Option<Known>) -> Option<Act> {
        // Most of the time nothing is new. After a jump of the clock, nobody says it another way.
        self.changed(now, plug.map(|plug| plug.on));
        let known = plug.filter(|plug| plug.on);
        let watts_known =
            (self.heat.said()).is_some_and(|said| now.saturating_sub(said) <= self.limits.max_age);
        let can = known.filter(|_| watts_known);
        match self.trying {
            Trying::No => {
                can?;
                let Heat::Started { at, said } = self.heat else {
                    return None;
                };
                let long_on = at.saturating_sub(self.on_since?) >= self.limits.after;
                // The plug itself has to say so at the end, not only at the start.
                let lasts = said.saturating_sub(at) >= self.limits.lasts;
                (long_on && lasts).then(|| self.order(now, now, 0))
            }
            Trying::Yes { first, last, tries } => {
                let since = now.saturating_sub(last);
                let is_over = tries >= TRIES && since >= TRY_AGAIN;
                if is_over || now.saturating_sub(first) >= GIVE_UP_AFTER {
                    self.trying = Trying::GaveUp;
                    return Some(Act::GiveUp);
                }
                let is_new = can?.age < since.saturating_sub(ORDER_TAKES);
                (since >= TRY_AGAIN && is_new).then(|| self.order(now, first, tries))
            }
            Trying::GaveUp => None,
        }
    }

    fn order(&mut self, now: Duration, first: Duration, tries: u8) -> Act {
        self.trying = Trying::Yes {
            first,
            last: now,
            tries: tries + 1,
        };
        Act::Order(Setting::Plug { on: false })
    }
}

impl Heat {
    const fn said(self) -> Option<Duration> {
        match self {
            Self::Unknown => None,
            Self::Below { said } | Self::Above { said } | Self::Started { said, .. } => Some(said),
        }
    }
}
