//! Turns off a fan, a light or a plug that has been on for too long, whoever turned it on.
//!
//! What comes out is a [`Setting`], and there is none for a lock. So this rule can't move the bolt. All
//! times here count from the same moment, such as the start of the service. The time of day doesn't matter.

use std::sync::Arc;
use std::time::Duration;

use crate::device::{Kind, Setting};
use crate::timed::Known;
use crate::tries::Tries;

pub use crate::tries::Act;

/// Looks after one device.
///
/// - The time counts from when it was first known to be on, and only "off" ends it. **Not knowing anything
///   for a while doesn't:** otherwise a device that is often silent would stay on for ever. So one that was
///   off and on again in such a gap is turned off too early.
/// - It starts over when somebody else gives an order that wants it on, or after [`OnTooLong::forget`].
/// - It gives an order only while the device is known to be on. One that didn't work comes again after a
///   minute, and after five it gives up, until the device was off or unknown.
#[derive(Clone, Debug)]
pub struct OnTooLong {
    device: Arc<str>,
    after: Duration,
    /// When it was first known to be on, and not known to be off since.
    on_since: Option<Duration>,
    tries: Tries,
}

impl OnTooLong {
    /// `None` when such a device can't be switched, such as a lock or a sensor.
    #[must_use]
    pub fn new(device: Arc<str>, kind: Kind, after: Duration) -> Option<Self> {
        Some(Self {
            device,
            after,
            on_since: None,
            tries: Tries::new(Setting::switch(kind, false)?),
        })
    }

    #[must_use]
    pub const fn device(&self) -> &Arc<str> {
        &self.device
    }

    /// Call it for every change of the device, so that nothing is missed between two ticks.
    pub fn changed(&mut self, now: Duration, is_on: Option<bool>) {
        match is_on {
            Some(true) => {
                self.on_since.get_or_insert(now);
            }
            Some(false) => self.on_since = None,
            None => {}
        }
        self.tries.changed(is_on);
    }

    /// Somebody else gave this order for the device. `true`: this ended the tries to turn it off.
    ///
    /// One to turn it off changes nothing here: when it gets lost, the device is still on for too long.
    pub fn overruled(&mut self, now: Duration, order: Setting) -> bool {
        if !order.wants_on() {
            return false;
        }
        self.on_since = self.on_since.map(|_| now);
        self.tries.end()
    }

    /// The computer slept, or its clock jumped: nobody knows what happened.
    pub fn forget(&mut self) {
        self.on_since = None;
        self.tries.end();
    }

    /// Call it every second or so. `known` is `None` when the state of the device isn't known.
    pub fn tick(&mut self, now: Duration, known: Option<Known>) -> Option<Act> {
        // Most of the time nothing is new. After a jump of the clock, nobody says it another way.
        self.changed(now, known.map(|known| known.on));
        let too_long = (self.on_since).is_some_and(|since| now.saturating_sub(since) >= self.after);
        self.tries.tick(now, known, too_long)
    }
}
