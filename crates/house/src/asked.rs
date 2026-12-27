//! The level somebody asked for, in their own number.

use rules::Level;

/// A fan with 6 speeds turns "40" into its third speed, which is 50. Apple Home would see its slider
/// jump. So as long as the fan is where that order put it, it is shown as 40. A light may round the
/// same way.
///
/// And a level for a device that is off mustn't turn it on. Then it waits here until somebody turns
/// the device on.
#[derive(Default)]
pub(crate) struct Asked {
    level: Option<Level>,
    waits: bool,
}

impl Asked {
    /// Keeps this level for when the device is on. `None` changes nothing.
    pub fn wait(&mut self, level: Option<Level>) {
        if level.is_some() {
            *self = Self { level, waits: true };
        }
    }

    /// The device has got it.
    pub fn done(&mut self, level: Level) {
        *self = Self {
            level: Some(level),
            waits: false,
        };
    }

    pub fn waiting(&self) -> Option<Level> {
        self.level.filter(|_| self.waits)
    }

    /// What to show for a device that is really at `real`. `same`: whether an order for this level
    /// would have put it there.
    pub fn shown(&mut self, on: bool, real: Level, same: impl Fn(Level) -> bool) -> Level {
        if let Some(level) = self.waiting().filter(|_| !on) {
            return level;
        }
        self.waits = false;
        self.level = self.level.filter(|level| same(*level));
        self.level.unwrap_or(real)
    }
}
