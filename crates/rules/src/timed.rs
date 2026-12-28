//! The rules at a set time of day: turn these fans, lights and plugs off, or on.
//!
//! What comes out is a [`Setting`], and there is none for a lock. So no rule here can move the bolt.

use std::sync::Arc;
use std::time::Duration;

use crate::device::{Kind, Setting};

/// Local time, as the clock on the wall shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    /// Days since January 1, 1970.
    pub day: i64,
    /// Seconds since midnight.
    pub second: u32,
}

/// How long after the set time a rule may still act.
pub const WINDOW_SECONDS: u32 = 10 * 60;
/// How long to wait before the next try, and before believing that a device was off all along.
const MINUTE: u32 = 60;
/// An order is over after this long. What a device said before that can be from before the order.
const ORDER_TAKES: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

/// On which days of the week a rule runs: one bit for each, from Monday on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Days(u8);

impl Days {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(0b111_1111);

    #[must_use]
    pub const fn with(self, day: Weekday) -> Self {
        Self(self.0 | (1 << day as u8))
    }

    #[must_use]
    pub const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether each day of `other` is one of these.
    #[must_use]
    pub const fn cover(self, other: Self) -> bool {
        other.0 & !self.0 == 0
    }

    const fn meet(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    const fn has(self, day: i64) -> bool {
        // The first day of 1970 was a Thursday.
        (self.0 >> (day + 3).rem_euclid(7)) & 1 == 1
    }
}

/// What is known about a device: whether it is on, and how long ago it said so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    pub on: bool,
    pub age: Duration,
}

/// What there is to do for a rule.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Due {
    /// To send now.
    pub orders: Vec<(Arc<str>, Setting)>,
    /// Given up on until the next date. Said once.
    pub missed: Vec<Arc<str>>,
    /// On, although a rule should have turned them off today and nobody was there to do it. Said once.
    pub still_on: Vec<Arc<str>>,
}

/// One rule, for one time of day.
///
/// **Off:** in the ten minutes from the set time, a device that is on is told to turn off, and again
/// every minute until it is known to be off. From then on it is left alone until the next date, so
/// somebody can turn it on again.
///
/// - An "off" from the first minute doesn't settle it, unless the device was just told: it can be old
///   news. So one that somebody turns on in that minute is turned off once.
/// - Starting or waking up later than that skips the day: by then somebody may have turned it on
///   because they want it.
/// - A restart inside the ten minutes looks again, and may turn a device off twice. The other way
///   round, a power cut at that time would leave it on all day.
/// - When the clock skips the whole ten minutes, that day is skipped. When it goes back and
///   shows them twice, the date is the same and nothing happens the second time.
/// - When a day was skipped, a device that [`Timed::watch`] names is looked at once more on that date,
///   as soon as anything is known about it. If it is on, that is said, and it gets no order.
///
/// **On** may heat something, so in doubt it does nothing: rather no hot water than an empty kettle that
/// heats twice.
///
/// - It begins only when the time comes while somebody looks, and once a date. After a start, a sleep
///   or a clock that jumped, a time that has passed is over.
/// - Only a device that is known to be off gets an order. It gets another after a minute, for ten
///   minutes, if it said "off" again since the last one was over.
/// - It ends for the day as soon as the device is known to be on, somebody else gives it an order, or
///   nothing is known about it after an order. In that time it could have been on and off again.
#[derive(Clone, Debug)]
pub struct Timed {
    /// Seconds since midnight.
    at: u32,
    days: Days,
    turn: Turn,
}

#[derive(Clone, Debug)]
enum Turn {
    Off(Vec<Stop>),
    On {
        /// When it looked last. `None`: nobody knows what happened before now.
        looked: Option<LocalTime>,
        devices: Vec<Start>,
    },
}

#[derive(Clone, Debug)]
struct Stop {
    device: Arc<str>,
    off: Setting,
    /// The date it was last seen to be off, or given up on.
    done: Option<i64>,
    /// When it was last told to turn off.
    asked: Option<LocalTime>,
    /// The date on which it began, while it wasn't seen to be off yet.
    open: Option<i64>,
    /// Whether to look at it after a day that was skipped.
    watched: bool,
    /// The last such day, and whether it was on. Apart from `done`: when the clock goes back to before
    /// the time, the rule still has to run.
    late: Option<(i64, bool)>,
}

#[derive(Clone, Debug)]
struct Start {
    device: Arc<str>,
    on: Setting,
    /// The last date on which it began, or on which it was too late to.
    begun: Option<i64>,
    /// While it may still give an order.
    open: Option<Open>,
}

#[derive(Clone, Debug, Default)]
struct Open {
    /// The second of the last order.
    asked: Option<u32>,
    /// After an order, nothing was known about the device.
    lost: bool,
}

impl Timed {
    /// `None` when a device can't be switched, such as a lock or a sensor, or when the ten minutes
    /// don't end on the same date.
    #[must_use]
    pub fn new(
        at_second: u32,
        days: Days,
        on: bool,
        devices: impl IntoIterator<Item = (Arc<str>, Kind)>,
    ) -> Option<Self> {
        if at_second > 24 * 3600 - WINDOW_SECONDS {
            return None;
        }
        let devices = devices.into_iter();
        let devices = devices.map(|(device, kind)| Some((device, Setting::switch(kind, on)?)));
        let turn = if on {
            let start = |(device, on)| Start {
                device,
                on,
                begun: None,
                open: None,
            };
            Turn::On {
                looked: None,
                devices: devices.map(|it| it.map(start)).collect::<Option<_>>()?,
            }
        } else {
            let stop = |(device, off)| Stop {
                device,
                off,
                done: None,
                asked: None,
                open: None,
                watched: false,
                late: None,
            };
            Turn::Off(devices.map(|it| it.map(stop)).collect::<Option<_>>()?)
        };
        Some(Self {
            at: at_second,
            days,
            turn,
        })
    }

    /// This device matters when nobody was there to turn it off, such as because a rule turns it on.
    /// Only for a rule that turns off.
    pub fn watch(&mut self, device: &str) {
        if let Turn::Off(devices) = &mut self.turn {
            for stop in devices.iter_mut().filter(|stop| *stop.device == *device) {
                stop.watched = true;
            }
        }
    }

    #[must_use]
    pub const fn at(&self) -> u32 {
        self.at
    }

    #[must_use]
    pub const fn days(&self) -> Days {
        self.days
    }

    #[must_use]
    pub const fn turns_on(&self) -> bool {
        matches!(self.turn, Turn::On { .. })
    }

    /// Whether there is a moment at which both rules may act.
    #[must_use]
    pub const fn overlaps(&self, other: &Self) -> bool {
        self.at.abs_diff(other.at) < WINDOW_SECONDS && self.days.meet(other.days)
    }

    /// `known` is `None` for a device whose state isn't known.
    pub fn tick(&mut self, now: LocalTime, known: impl Fn(&str) -> Option<Known>) -> Due {
        let mut due = Due::default();
        let (at, today) = (self.at, self.days.has(now.day));
        match &mut self.turn {
            Turn::Off(devices) => {
                for device in devices {
                    let is_on = known(&device.device).map(|known| known.on);
                    device.tick(at, today, now, is_on, &mut due);
                }
            }
            Turn::On { looked, devices } => {
                let before = looked.replace(now);
                for device in devices {
                    let known = known(&device.device);
                    device.tick(at, today, (before, now), known, &mut due);
                }
            }
        }
        due
    }

    /// From here to the next tick, anything may have happened, and the clock may show another time:
    /// the computer slept, somebody set the clock, or it isn't right yet.
    pub fn lose_sight(&mut self) {
        if let Turn::On { looked, .. } = &mut self.turn {
            *looked = None;
        }
    }

    /// Call it for every change, so that nothing is missed between two ticks.
    pub fn changed(&mut self, device: &str, is_on: Option<bool>) {
        let Some(start) = self.start(device) else {
            return;
        };
        match (is_on, &mut start.open) {
            (Some(true), open) => *open = None,
            (None, Some(open)) => open.lost |= open.asked.is_some(),
            _ => {}
        }
    }

    /// Somebody else gave an order for this device. `true`: this ended the rule for today.
    pub fn overruled(&mut self, device: &str) -> bool {
        let start = self.start(device);
        start.is_some_and(|start| start.open.take().is_some())
    }

    fn start(&mut self, device: &str) -> Option<&mut Start> {
        match &mut self.turn {
            Turn::Off(_) => None,
            Turn::On { devices, .. } => devices.iter_mut().find(|start| *start.device == *device),
        }
    }
}

impl Stop {
    fn tick(&mut self, at: u32, today: bool, now: LocalTime, is_on: Option<bool>, due: &mut Due) {
        let late = now.second.saturating_sub(at) >= WINDOW_SECONDS;
        let in_time = today && now.second >= at && !late;
        // A clock that went back a little, to before the time, ends nothing.
        if let Some(day) = self.open.take_if(|day| *day != now.day || late) {
            self.done = Some(day);
            if self.late != Some((day, true)) {
                due.missed.push(Arc::clone(&self.device));
            }
        }
        let looked = self.done == Some(now.day) || self.late.is_some_and(|(day, _)| day == now.day);
        if self.watched
            && today
            && late
            && !looked
            && let Some(on) = is_on
        {
            self.late = Some((now.day, on));
            if on {
                due.still_on.push(Arc::clone(&self.device));
            }
        }
        if !in_time || self.done == Some(now.day) {
            return;
        }
        self.open = Some(now.day);
        let before = self.asked.filter(|before| before.day == now.day);
        let waited = |since: u32| now.second.saturating_sub(since) >= MINUTE;
        match is_on {
            Some(true) if before.is_none_or(|before| waited(before.second)) => {
                self.asked = Some(now);
                due.orders.push((Arc::clone(&self.device), self.off));
            }
            // Before the first order, "off" can be up to half a minute old.
            Some(false) if before.is_some() || waited(at) => {
                self.done = Some(now.day);
                self.open = None;
            }
            _ => {}
        }
    }
}

impl Start {
    fn tick(
        &mut self,
        at: u32,
        today: bool,
        (before, now): (Option<LocalTime>, LocalTime),
        known: Option<Known>,
        due: &mut Due,
    ) {
        let new_day = self.begun != Some(now.day);
        let comes = match before {
            // The clock can skip the set time. Then it comes with the first second after it, or not at
            // all when that is more than a minute later.
            Some(before) => {
                (before.day != now.day || before.second < at)
                    && now.second >= at
                    && now.second - at < MINUTE
            }
            None => {
                // Somebody may have looked before, and turned it on. That can't happen again, not even
                // when the clock goes back to before the time.
                if now.second >= at {
                    self.begun = Some(now.day);
                }
                false
            }
        };
        // A little before the time is fine: a clock can go back by a second.
        let in_time = now.second + MINUTE >= at && now.second < at + WINDOW_SECONDS;
        let over = |open: &mut Open| new_day || before.is_none() || !in_time || open.lost;
        if self.open.take_if(over).is_some() {
            due.missed.push(Arc::clone(&self.device));
        }
        if comes && new_day && today {
            self.begun = Some(now.day);
            self.open = Some(Open::default());
        }
        let Some(open) = &mut self.open else { return };
        match (known, open.asked) {
            (Some(Known { on: true, .. }), _) => self.open = None,
            (Some(Known { on: false, age }), asked) => {
                let ready = asked.is_none_or(|asked| {
                    let since = now.second.saturating_sub(asked);
                    let over = u64::from(since.saturating_sub(ORDER_TAKES));
                    since >= MINUTE && age < Duration::from_secs(over)
                });
                if ready {
                    open.asked = Some(now.second);
                    due.orders.push((Arc::clone(&self.device), self.on));
                }
            }
            (None, _) => {}
        }
    }
}
