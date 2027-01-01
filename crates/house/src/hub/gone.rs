//! Which fans, lights and plugs haven't been known for so long that somebody should hear of it.

use std::sync::Arc;
use std::time::Duration;

use rules::Kind;

use super::Core;
use crate::log;
use crate::warnings::{News, What};

/// Once one has been gone for long enough, the text waits this long for others. When a broker or a radio is
/// down, its devices don't all become unknown in the same second.
const GATHER: Duration = Duration::from_secs(10 * 60);

/// A device that comes and goes, such as a lamp with a switch on the wall, is told this often at most. What is
/// still gone after that is told then.
const A_WEEK: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long a device hasn't been known.
pub(super) struct Gone {
    hours: u64,
    /// Since when it is gone. `None` while it is known.
    since: Option<Duration>,
    /// Somebody was told, this time.
    told: bool,
    /// When somebody was told the last time.
    last: Option<Duration>,
}

impl Gone {
    /// Only for what gets orders. A text about a door could say who is home.
    pub fn new(kind: Kind, hours: Option<u64>) -> Option<Self> {
        let hours = hours.filter(|_| matches!(kind, Kind::Fan | Kind::Light | Kind::Plug))?;
        Some(Self {
            hours,
            since: None,
            told: false,
            last: None,
        })
    }

    /// After a sleep or a jump of the clock, nobody knows how long it has been.
    pub const fn forget(&mut self) {
        self.since = None;
    }

    /// Call it after each change, or a device that was known for a moment still counts as gone. It gives the
    /// warning that is over now, if there was one.
    pub fn look(&mut self, now: Duration, is_unknown: bool) -> Option<What> {
        if is_unknown {
            self.since.get_or_insert(now);
            return None;
        }
        self.since = None;
        std::mem::take(&mut self.told).then_some(What::Gone(self.hours))
    }

    /// Whether it has been gone for long enough, and for so much longer, and nobody was told.
    fn is_due(&self, now: Duration, longer: Duration) -> bool {
        let after = Duration::from_secs(self.hours.saturating_mul(3600)) + longer;
        let for_long = |since, long| now.saturating_sub(since) >= long;
        !self.told
            && self.since.is_some_and(|since| for_long(since, after))
            && self.last.is_none_or(|last| for_long(last, A_WEEK))
    }

    const fn tell(&mut self, now: Duration) {
        (self.told, self.last) = (true, Some(now));
    }
}

impl Core {
    /// Everything that is gone by now is told at once, so that it is one text.
    pub(super) fn gone(&mut self, now: Duration) {
        let mut all = self.devices.iter().filter_map(|slot| slot.gone.as_ref());
        if !all.any(|gone| gone.is_due(now, GATHER)) {
            return;
        }
        let news = self.devices.iter_mut().filter_map(|slot| {
            let gone = slot.gone.as_mut();
            let gone = gone.filter(|gone| gone.is_due(now, Duration::ZERO))?;
            gone.tell(now);
            let (device, hours) = (Arc::clone(&slot.name), gone.hours);
            log(format_args!("ALERT {device}: no answer for {hours} h"));
            let (what, over) = (What::Gone(hours), false);
            Some(News { what, device, over })
        });
        let news: Vec<_> = news.collect();
        if let Some(to) = &self.warnings.0 {
            to.tell_all(news);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    #[test]
    fn one_that_comes_and_goes_is_told_once_a_week_and_one_that_dies_always() {
        let mut lamp = Gone::new(Kind::Light, Some(24)).unwrap();
        let (mut texts, mut told) = (0, false);
        // Every other day somebody uses it for an hour. In the fourth week it is used once more, and never again.
        for hour in 0..24 * 50 {
            let now = HOUR * hour;
            let is_used = hour % 48 == 0 && hour < 24 * 25;
            assert_eq!(lamp.look(now, !is_used).is_some(), is_used && told);
            told &= !is_used;
            if lamp.is_due(now, Duration::ZERO) {
                lamp.tell(now);
                (texts, told) = (texts + 1, true);
            }
        }
        assert_eq!((texts, told), (4, true));
    }
}
