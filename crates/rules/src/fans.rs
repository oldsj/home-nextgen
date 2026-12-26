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
const WINDOW_SECONDS: u32 = 10 * 60;

/// Each fan is looked at once per date, the first time its state is known in the ten minutes
/// from the set time. If it is on then, it is turned off.
///
/// - Starting or waking up later than that skips the day: by then somebody may have turned the
///   fan on because they want it.
/// - A restart inside the ten minutes looks again, and may turn a fan off twice.
/// - When the clock skips the whole ten minutes, that day is skipped. When it goes back and
///   shows them twice, the date is the same and nothing happens the second time.
#[derive(Clone, Debug)]
pub struct MorningFans {
    /// Seconds since midnight.
    at: u32,
    /// Each fan, and the date it was last looked at.
    fans: Vec<(Arc<str>, Option<i64>)>,
}

impl MorningFans {
    #[must_use]
    pub fn new(at_second: u32, fans: impl IntoIterator<Item = Arc<str>>) -> Self {
        Self {
            at: at_second,
            fans: fans.into_iter().map(|fan| (fan, None)).collect(),
        }
    }

    /// Returns the fans to turn off now. `is_on` is `None` for a fan whose state isn't known.
    pub fn tick(&mut self, now: LocalTime, is_on: impl Fn(&str) -> Option<bool>) -> Vec<Arc<str>> {
        let mut off = Vec::new();
        if now.second < self.at || now.second - self.at >= WINDOW_SECONDS {
            return off;
        }
        for (fan, looked_at) in &mut self.fans {
            if *looked_at == Some(now.day) {
                continue;
            }
            if let Some(on) = is_on(fan) {
                *looked_at = Some(now.day);
                if on {
                    off.push(Arc::clone(fan));
                }
            }
        }
        off
    }
}
