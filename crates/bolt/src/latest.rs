//! What a sensor said last, and for how long that counts.
use vstd::prelude::*;

verus! {

/// Something a sensor said, with the time it was true, which can be before it arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report<T> {
    pub value: T,
    pub at: u64,
}

/// The newest report, for as long as it can be trusted.
#[derive(Clone, Copy, Debug)]
pub struct Latest<T> {
    /// `None`: nothing was heard, or it was thrown away.
    pub value: Option<T>,
    pub at: u64,
    pub max_age: u64,
}

impl<T: Copy> Latest<T> {
    /// What it says about a time. Too old is unknown, and so is a time before the report.
    pub open spec fn says(self, time: int) -> Option<T> {
        if self.at <= time <= self.at + self.max_age {
            self.value
        } else {
            None
        }
    }

    pub open spec fn without(self, now: u64) -> Self {
        Latest { value: None, at: now, max_age: self.max_age }
    }

    pub open spec fn with(self, now: u64, report: Report<T>) -> Self {
        if report.at > now {
            self.without(now)
        } else if report.at >= self.at {
            Latest { value: Some(report.value), at: report.at, max_age: self.max_age }
        } else {
            self
        }
    }

    pub fn new(max_age: u64, now: u64) -> (new: Self)
        ensures
            new == (Latest { value: None::<T>, at: now, max_age }),
    {
        Latest { value: None, at: now, max_age }
    }

    /// Unknown from now on. A report from before now won't change that.
    pub fn forget(&mut self, now: u64)
        ensures
            *final(self) == old(self).without(now),
    {
        self.value = None;
        self.at = now;
    }

    /// Takes a report in. One that is older than the newest is late and doesn't count, and one from the future makes no sense,
    /// so the state is unknown.
    pub fn take(&mut self, now: u64, report: Report<T>)
        ensures
            *final(self) == old(self).with(now, report),
    {
        if report.at > now {
            self.forget(now);
        } else if report.at >= self.at {
            self.value = Some(report.value);
            self.at = report.at;
        }
    }

    /// What is known now. `None` is unknown.
    pub fn get(&self, now: u64) -> (value: Option<T>)
        ensures
            value == self.says(now as int),
    {
        if now >= self.at && now - self.at <= self.max_age {
            self.value
        } else {
            None
        }
    }
}

} // verus!
