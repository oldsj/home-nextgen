//! How a rule turns something off that may not listen: several tries, and then it gives up.

use std::time::Duration;

use crate::device::Setting;
use crate::timed::Known;

/// How long to wait before the next try.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// An order is over after this long. What the device said before that can be from before the order.
const ORDER_TAKES: Duration = Duration::from_secs(10);
/// So many orders in a row that didn't turn it off are enough.
const TRIES: u8 = 5;
/// The same when nobody knows whether they did.
const GIVE_UP_AFTER: Duration = Duration::from_secs(10 * 60);

/// What there is to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Send this order. It always turns the device off.
    Order(Setting),
    /// It was never seen to be off. Said once.
    GiveUp,
}

/// An order that didn't work comes again after a minute, if the device said "on" since. Not knowing
/// anything for a while doesn't end that, because the first order may have been lost.
#[derive(Clone, Debug)]
pub(crate) struct Tries {
    off: Setting,
    trying: Trying,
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

impl Tries {
    /// `off` turns the device off.
    pub const fn new(off: Setting) -> Self {
        let trying = Trying::No;
        Self { off, trying }
    }

    /// For every change of the device.
    pub const fn changed(&mut self, is_on: Option<bool>) {
        match (is_on, self.trying) {
            (Some(false), _) | (None, Trying::GaveUp) => self.trying = Trying::No,
            _ => {}
        }
    }

    /// `true`: there was something to end.
    pub fn end(&mut self) -> bool {
        let trying = std::mem::replace(&mut self.trying, Trying::No);
        matches!(trying, Trying::Yes { .. })
    }

    /// `on` is `None` when the device isn't known to be on, or something else is missing for an order.
    /// `is_time`: whether to begin.
    pub fn tick(&mut self, now: Duration, on: Option<Known>, is_time: bool) -> Option<Act> {
        let on = on.filter(|known| known.on);
        match self.trying {
            Trying::No => (on.is_some() && is_time).then(|| self.order(now, now, 0)),
            Trying::Yes { first, last, tries } => {
                let since = now.saturating_sub(last);
                let is_over = tries >= TRIES && since >= TRY_AGAIN;
                if is_over || now.saturating_sub(first) >= GIVE_UP_AFTER {
                    self.trying = Trying::GaveUp;
                    return Some(Act::GiveUp);
                }
                let is_new = on?.age < since.saturating_sub(ORDER_TAKES);
                (since >= TRY_AGAIN && is_new).then(|| self.order(now, first, tries))
            }
            Trying::GaveUp => None,
        }
    }

    const fn order(&mut self, now: Duration, first: Duration, tries: u8) -> Act {
        self.trying = Trying::Yes {
            first,
            last: now,
            tries: tries + 1,
        };
        Act::Order(self.off)
    }
}
