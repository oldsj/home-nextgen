//! The morning fan rule: at a set time of day, turn off the fans that are on.

use std::sync::Arc;

/// Local time, as the clock on the wall shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    /// Any number that is different for every date.
    pub day: i64,
    /// Seconds since midnight.
    pub second: u32,
}

/// How long after the set time the rule may still act.
pub const WINDOW_SECONDS: u32 = 10 * 60;
/// How long to wait before the next try, and before believing that a fan was off all along.
const MINUTE: u32 = 60;

/// In the ten minutes from the set time, a fan that is on is told to turn off, and again every
/// minute until it is known to be off. From then on it is left alone until the next date, so
/// somebody can turn it on again.
///
/// - An "off" from the first minute doesn't settle it, unless the fan was just told: it can be old
///   news. So a fan that somebody turns on in that minute is turned off once.
/// - Starting or waking up later than that skips the day: by then somebody may have turned the
///   fan on because they want it.
/// - A restart inside the ten minutes looks again, and may turn a fan off twice. The other way
///   round, a power cut at that time would leave it on all day.
/// - When the clock skips the whole ten minutes, that day is skipped. When it goes back and
///   shows them twice, the date is the same and nothing happens the second time.
#[derive(Clone, Debug)]
pub struct MorningFans {
    /// Seconds since midnight.
    at: u32,
    fans: Vec<Watched>,
}

#[derive(Clone, Debug)]
struct Watched {
    fan: Arc<str>,
    /// The date it was last seen to be off, or given up on.
    done: Option<i64>,
    /// When it was last told to turn off.
    asked: Option<LocalTime>,
    /// The date on which it began, while it wasn't seen to be off yet.
    open: Option<i64>,
}

/// What there is to do for the fans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Morning {
    /// To turn off now.
    pub off: Vec<Arc<str>>,
    /// The time is up, and these were never seen to be off. Said once.
    pub missed: Vec<Arc<str>>,
}

impl MorningFans {
    /// The ten minutes have to end on the same date.
    #[must_use]
    pub fn new(at_second: u32, fans: impl IntoIterator<Item = Arc<str>>) -> Self {
        Self {
            at: at_second,
            fans: fans
                .into_iter()
                .map(|fan| Watched {
                    fan,
                    done: None,
                    asked: None,
                    open: None,
                })
                .collect(),
        }
    }

    /// `is_on` is `None` for a fan whose state isn't known.
    pub fn tick(&mut self, now: LocalTime, is_on: impl Fn(&str) -> Option<bool>) -> Morning {
        let mut morning = Morning::default();
        let late = now.second.saturating_sub(self.at) >= WINDOW_SECONDS;
        let in_time = now.second >= self.at && !late;
        for Watched {
            fan,
            done,
            asked,
            open,
        } in &mut self.fans
        {
            // A clock that went back a little, to before the time, ends nothing.
            if let Some(day) = open.take_if(|day| *day != now.day || late) {
                *done = Some(day);
                morning.missed.push(Arc::clone(fan));
            }
            if !in_time || *done == Some(now.day) {
                continue;
            }
            *open = Some(now.day);
            let before = asked.filter(|before| before.day == now.day);
            let waited = |since: u32| now.second.saturating_sub(since) >= MINUTE;
            match is_on(fan) {
                Some(true) if before.is_none_or(|before| waited(before.second)) => {
                    *asked = Some(now);
                    morning.off.push(Arc::clone(fan));
                }
                // Before the first order, "off" can be up to half a minute old.
                Some(false) if before.is_some() || waited(self.at) => {
                    *done = Some(now.day);
                    *open = None;
                }
                _ => {}
            }
        }
        morning
    }
}
