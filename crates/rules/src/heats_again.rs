//! Turns off a plug when what is behind it starts to heat again.
//!
//! A machine with a warming plate heats once because somebody wants it, and then again and again, to
//! keep warm what nobody drinks. All times here count from the same moment, such as the start of the
//! service. The time of day doesn't matter.

use std::sync::Arc;
use std::time::Duration;

use crate::device::Setting;
use crate::timed::Known;
use crate::tries::Tries;

pub use crate::tries::Act;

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
    tries: Tries,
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

impl HeatsAgain {
    #[must_use]
    pub const fn new(plug: Arc<str>, limits: Limits) -> Self {
        Self {
            plug,
            limits,
            on_since: None,
            heat: Heat::Unknown,
            tries: Tries::new(Setting::Plug { on: false }),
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
            Some(false) | None => self.on_since = None,
        }
        self.tries.changed(is_on);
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
        self.tries.end()
    }

    /// The computer slept, or its clock jumped: nobody knows what happened.
    pub fn forget(&mut self) {
        self.on_since = None;
        self.heat = Heat::Unknown;
        self.tries.end();
    }

    /// Call it every second or so. `plug` is `None` when its state isn't known.
    pub fn tick(&mut self, now: Duration, plug: Option<Known>) -> Option<Act> {
        // Most of the time nothing is new. After a jump of the clock, nobody says it another way.
        self.changed(now, plug.map(|plug| plug.on));
        let watts_known =
            (self.heat.said()).is_some_and(|said| now.saturating_sub(said) <= self.limits.max_age);
        let can = plug.filter(|_| watts_known);
        self.tries.tick(now, can, self.heats_again())
    }

    /// Whether a new start lasted long enough, after the plug had been on for long enough.
    fn heats_again(&self) -> bool {
        let (Heat::Started { at, said }, Some(on_since)) = (self.heat, self.on_since) else {
            return false;
        };
        let long_on = at.saturating_sub(on_since) >= self.limits.after;
        // The plug itself has to say so at the end, not only at the start.
        long_on && said.saturating_sub(at) >= self.limits.lasts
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
