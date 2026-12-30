//! Passes: what a parent's PIN opens that isn't a device. Each is for one screen and one [`Purpose`], and ends by
//! itself.
//!
//! A pass is worth nothing for a device. [`Passes::give`] needs an [`Earned`] one, an unlock needs a
//! [`BoltOrder`](crate::BoltOrder), a garage door and an alarm need a [`GoalOrder`](crate::GoalOrder), and for each the
//! crate `pin` has a word of its own type.
//!
//! What a pass looks like isn't known here: whoever hands one out also says what to keep about it.

use std::sync::Arc;
use std::time::Duration;

pub use pin::Purpose;

/// All there are.
pub const PURPOSES: [Purpose; 3] = [Purpose::Cameras, Purpose::Wall, Purpose::Family];

const CAMERAS: Duration = Duration::from_secs(5 * 60);
const WALL: Duration = Duration::from_secs(15 * 60);
/// When nobody asked about a pass for the wall for this long, nobody is changing it any more.
const WALL_UNUSED: Duration = Duration::from_secs(2 * 60);
const FAMILY: Duration = Duration::from_secs(60);

/// What people and programs call it.
#[must_use]
pub const fn name(purpose: Purpose) -> &'static str {
    match purpose {
        Purpose::Cameras => "cameras",
        Purpose::Wall => "wall",
        Purpose::Family => "family",
    }
}

/// The one with this name.
#[must_use]
pub fn named(text: &str) -> Option<Purpose> {
    PURPOSES.into_iter().find(|it| name(*it) == text)
}

/// A right PIN has earned a pass for this screen and this purpose.
///
/// The inside is private to this file, and only a word of the crate `pin` makes one.
#[derive(Debug, PartialEq, Eq)]
pub struct Earned {
    screen: Arc<str>,
    purpose: Purpose,
}

impl Earned {
    pub(crate) fn new(screen: Arc<str>, word: ::pin::Pass) -> Self {
        let purpose = word.purpose();
        Self { screen, purpose }
    }
}

/// All passes that are good, in memory only. A screen has at most one for each purpose.
pub struct Passes<Kept> {
    now: Duration,
    good: Vec<Pass<Kept>>,
}

struct Pass<Kept> {
    screen: Arc<str>,
    purpose: Purpose,
    given: Duration,
    /// When somebody last asked about it, or when it was given.
    asked: Duration,
    kept: Kept,
}

impl<Kept> Pass<Kept> {
    fn is_for(&self, screen: &str, purpose: Purpose) -> bool {
        *self.screen == *screen && self.purpose == purpose
    }

    /// For how much longer it is good, when nobody asks about it.
    fn left(&self, now: Duration) -> Duration {
        let age = now.saturating_sub(self.given);
        match self.purpose {
            Purpose::Cameras => CAMERAS.saturating_sub(age),
            Purpose::Wall => {
                let unused = now.saturating_sub(self.asked);
                WALL.saturating_sub(age)
                    .min(WALL_UNUSED.saturating_sub(unused))
            }
            Purpose::Family => FAMILY.saturating_sub(age),
        }
    }
}

impl<Kept> Default for Passes<Kept> {
    fn default() -> Self {
        Self {
            now: Duration::ZERO,
            good: Vec::new(),
        }
    }
}

impl<Kept> Passes<Kept> {
    /// Gives this screen a pass, in place of the one that it had for the same. Returns for how long it is good.
    pub fn give(&mut self, now: Duration, earned: Earned, kept: Kept) -> Duration {
        let Earned { screen, purpose } = earned;
        self.end(&screen, purpose);
        self.wait_until(now);
        let pass = Pass {
            screen,
            purpose,
            given: now,
            asked: now,
            kept,
        };
        let left = pass.left(now);
        self.good.push(pass);
        left
    }

    /// This screen shows a pass for this. For how much longer it is good, when nobody asks again. The first good answer
    /// uses up one for [`Purpose::Family`], so there it is no time at all: it was for one thing, and that is now.
    ///
    /// `None` when it isn't good, whatever the reason, and then nothing happens to any pass. One of another screen isn't
    /// good either.
    pub fn ask(
        &mut self,
        now: Duration,
        screen: &str,
        purpose: Purpose,
        is_it: impl Fn(&Kept) -> bool,
    ) -> Option<Duration> {
        self.wait_until(now);
        let is_it = |it: &Pass<Kept>| it.is_for(screen, purpose) && is_it(&it.kept);
        let place = self.good.iter().position(is_it)?;
        let pass = self.good.get_mut(place)?;
        pass.asked = now;
        Some(match purpose {
            Purpose::Cameras | Purpose::Wall => pass.left(now),
            Purpose::Family => {
                self.good.remove(place);
                Duration::ZERO
            }
        })
    }

    /// Ends the one that this screen has for this, if there is one.
    pub fn end(&mut self, screen: &str, purpose: Purpose) {
        self.good.retain(|it| !it.is_for(screen, purpose));
    }

    /// Ends all but these.
    pub fn end_unless(&mut self, stays: impl Fn(&Kept) -> bool) {
        self.good.retain(|it| stays(&it.kept));
    }

    /// Nobody knows how much time has passed, such as after the computer slept. So none is good any more.
    pub fn forget(&mut self) {
        self.good.clear();
    }

    fn wait_until(&mut self, now: Duration) {
        if now < self.now {
            self.forget();
        }
        self.now = now;
        self.good.retain(|it| it.left(now) > Duration::ZERO);
    }
}
