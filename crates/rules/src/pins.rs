//! A parent's PIN: who types it, what for, and what it gives.
//!
//! What is decided here is decided in the crate `pin`, where a prover checks it. This is only the way in: it
//! turns callers and devices into numbers, times into nanoseconds, and a right PIN into a [`BoltOrder`], a [`GoalOrder`]
//! or an [`Earned`] pass, whichever its ticket was for. A PIN itself never gets here.
//!
//! One try goes like this:
//!
//! 1. [`Guard::ask`] with a new number that nobody can guess. That is the ticket.
//! 2. [`Guard::try_pin`] when a PIN comes in with that number. If it says [`Answer::Look`]:
//! 3. Save [`Guard::to_save`], so that the try counts whatever happens next. If that fails, go on with `false`.
//! 4. Look at the PIN, and say with [`Guard::looked`] whether it is right.
//!
//! Each screen has a count of its own beside the one for the whole house. The crate `pin` knows a screen by its
//! number, and what is saved knows it by its name, because a change of the settings can give it another number.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use pin::Event;

use crate::access::{BoltOrder, Caller, Denied, GoalOrder, Permission};
use crate::device::{Command, Kind, Turn};
use crate::goal::Goal;
use crate::lock::nanoseconds;
use crate::passes::{self, Earned, Purpose};

/// More callers than this can't have a ticket.
pub const MOST_SCREENS: usize = pin::SCREENS;
/// There are never more counts than this, those of screens that are gone from the settings included.
pub const MOST_COUNTS: usize = 64;
/// How long a ticket is good.
pub const TICKET_LASTS: Duration = Duration::from_nanos(pin::TICKET_LASTS);

/// What somebody wants, and needs a right PIN for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want<'a> {
    /// To unlock this lock, once.
    Unlock(&'a str),
    /// To open this garage door, once.
    OpenGarage(&'a str),
    /// To turn this alarm off, once.
    AlarmOff(&'a str),
    /// A pass for this.
    Pass(Purpose),
}

impl<'a> Want<'a> {
    /// What a right PIN can be for with this device. For one that never needs a PIN, whoever asks gets no ticket.
    #[must_use]
    pub const fn with(name: &'a str, kind: Kind) -> Self {
        match kind {
            Kind::Garage => Self::OpenGarage(name),
            Kind::Alarm => Self::AlarmOff(name),
            _ => Self::Unlock(name),
        }
    }

    /// The device, what kind it has to be, and the order for it. `None`: it isn't about a device.
    #[must_use]
    pub const fn order(self) -> Option<(&'a str, Kind, Command)> {
        Some(match self {
            Self::Unlock(name) => (name, Kind::Lock, Command::Turn(Turn::Unlock)),
            Self::OpenGarage(name) => (name, Kind::Garage, Command::Reach(Goal::GarageOpen)),
            Self::AlarmOff(name) => (name, Kind::Alarm, Command::Reach(Goal::AlarmOff)),
            Self::Pass(_) => return None,
        })
    }
}

/// For the log.
impl fmt::Display for Want<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unlock(name) | Self::OpenGarage(name) | Self::AlarmOff(name) => f.write_str(name),
            Self::Pass(purpose) => write!(f, "a pass for {}", passes::name(*purpose)),
        }
    }
}

/// Looks after all tries, from all screens and for everything. There must be one for the whole house.
pub struct Guard {
    guard: pin::Guard,
    /// Every caller who [takes PINs](Caller::takes_pins). Its place is its number.
    screens: Vec<Arc<str>>,
    /// The counts of those who can't any more. They stay as they are, so that taking a screen out of the settings
    /// and putting it back wins nothing. That goes for the rest of a pause too.
    gone: BTreeMap<Arc<str>, Tries>,
    /// Everything that a PIN can be for. Its place is its number, so no two devices share one, whatever they are.
    devices: Vec<(Arc<str>, Kind)>,
}

/// What has to outlive a restart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// How many PINs in a row were wrong, or never turned out to be right.
    pub wrong: u32,
    /// How much time has passed for sure since the last of them. Less is always safe.
    pub waited: Duration,
    /// The same for each screen alone. Who isn't in here has no wrong ones.
    pub screens: BTreeMap<Arc<str>, Tries>,
}

/// What has to outlive a restart about one screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tries {
    pub wrong: u32,
    pub waited: Duration,
}

/// There wouldn't be room to count for every screen. To drop a count could give somebody new tries, so there is no
/// guard at all then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooMany {
    /// How many are for screens that are gone from the settings.
    pub gone: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The ticket is good from now on.
    Good,
    /// Save, then look at the PIN.
    Look(Looking),
    /// The PIN is right. This order is for this lock. `wrong`: how many PINs were wrong since the last right one,
    /// from all screens together, or never turned out to be right.
    Unlock {
        lock: Arc<str>,
        order: BoltOrder,
        wrong: u32,
    },
    /// The PIN is right. This order is for this garage door or this alarm. `wrong` is the same as above.
    Goal {
        device: Arc<str>,
        order: GoalOrder,
        wrong: u32,
    },
    /// The PIN is right, and its ticket was for a pass. `wrong` is the same as above.
    Pass { earned: Earned, wrong: u32 },
    /// It is wrong. After as many more there is a pause, and with 0 it has begun.
    Wrong { tries_left: u32 },
    /// For this long, nobody looks at a PIN from this screen. This one wasn't looked at.
    Paused { left: Duration },
    /// Somebody is looking at another PIN right now. This one wasn't looked at and doesn't count.
    Busy,
    /// The ticket isn't good, or not any more.
    NoTicket,
}

/// A PIN that somebody may look at now. It has to come back with the result.
#[derive(Debug, PartialEq, Eq)]
pub struct Looking(pin::Ticket);

impl Guard {
    /// Goes on with what was saved before. `callers` and `devices` can be all there are.
    ///
    /// # Errors
    /// When there wouldn't be room to count for every screen.
    pub fn start<'a>(
        callers: impl IntoIterator<Item = &'a Caller>,
        devices: Vec<(Arc<str>, Kind)>,
        saved: Saved,
        now: Duration,
    ) -> Result<Self, TooMany> {
        let callers = callers.into_iter();
        let screens = callers.filter(|caller| caller.takes_pins());
        let screens: Vec<_> = screens.map(|caller| Arc::clone(caller.name())).collect();
        let mut gone = saved.screens;
        let mut before = pin::Saved {
            wrong: saved.wrong,
            waited: nanoseconds(saved.waited),
            ..pin::Saved::default()
        };
        for (name, own) in screens.iter().zip(&mut before.screens) {
            if let Some(tries) = gone.remove(name) {
                own.wrong = tries.wrong;
                own.waited = nanoseconds(tries.waited);
            }
        }
        if gone.len() + screens.len() > MOST_COUNTS {
            return Err(TooMany { gone: gone.len() });
        }
        Ok(Self {
            screens,
            gone,
            devices,
            guard: pin::Guard::start(before, nanoseconds(now)),
        })
    }

    #[must_use]
    pub fn to_save(&self) -> Saved {
        let saved = self.guard.to_save();
        let mut screens = self.gone.clone();
        for (name, own) in self.screens.iter().zip(saved.screens) {
            // Who isn't in it starts with none.
            if own.wrong > 0 {
                let tries = Tries {
                    wrong: own.wrong,
                    waited: Duration::from_nanos(own.waited),
                };
                screens.insert(Arc::clone(name), tries);
            }
        }
        Saved {
            wrong: saved.wrong,
            waited: Duration::from_nanos(saved.waited),
            screens,
        }
    }

    /// For how much longer nobody looks at a PIN from any screen. `None`: there is no pause for the whole house.
    #[must_use]
    pub fn pause_left(&self) -> Option<Duration> {
        some(self.guard.pause_left())
    }

    /// For how much longer nobody looks at a PIN from this caller: the longer one of the house's pause and its own.
    #[must_use]
    pub fn pause_left_for(&self, caller: &Caller) -> Option<Duration> {
        let screen = place(&self.screens, caller.name());
        some(screen.map_or_else(
            || self.guard.pause_left(),
            |screen| self.guard.pause_left_for(screen),
        ))
    }

    /// Whether there is a pause now, for the house or for any screen.
    #[must_use]
    pub fn is_any_pause(&self) -> bool {
        let mut screens = 0..self.screens.len();
        self.guard.pause_left() > 0 || screens.any(|screen| self.guard.pause_left_for(screen) > 0)
    }

    /// Somebody wants something, and asks for a ticket. `number` is new, and nobody can guess it.
    ///
    /// # Errors
    /// When the caller may not have that with a PIN.
    pub fn ask(
        &mut self,
        now: Duration,
        caller: &Caller,
        want: Want<'_>,
        number: u128,
    ) -> Result<Answer, Denied> {
        let ticket = self.ticket(caller, want, number)?;
        Ok(self.step(now, Event::Ask(ticket)))
    }

    /// A PIN came in, with the number of a ticket. That has to be one for the same.
    ///
    /// # Errors
    /// When the caller may not have that with a PIN.
    pub fn try_pin(
        &mut self,
        now: Duration,
        caller: &Caller,
        want: Want<'_>,
        number: u128,
    ) -> Result<Answer, Denied> {
        let ticket = self.ticket(caller, want, number)?;
        Ok(self.step(now, Event::Try(ticket)))
    }

    /// Somebody has looked at it. `right` is `false` too when that didn't work.
    pub fn looked(&mut self, now: Duration, looking: Looking, right: bool) -> Answer {
        let Looking(ticket) = looking;
        self.step(now, Event::Looked { ticket, right })
    }

    /// Time passed. Send one now and then, or a clock that is set back later hides how much of a pause was
    /// over.
    pub fn tick(&mut self, now: Duration) {
        self.guard.step(nanoseconds(now), Event::Tick);
    }

    /// Nobody knows how much time has passed, such as after the computer slept.
    pub fn forget(&mut self, now: Duration) {
        self.guard.step(nanoseconds(now), Event::Forget);
    }

    fn ticket(&self, caller: &Caller, want: Want<'_>, number: u128) -> Result<pin::Ticket, Denied> {
        let device = || self.device(caller, want);
        let want = match want {
            Want::Unlock(_) => pin::Want::Unlock { device: device()? },
            Want::OpenGarage(_) => pin::Want::OpenGarage { device: device()? },
            Want::AlarmOff(_) => pin::Want::AlarmOff { device: device()? },
            Want::Pass(purpose) => {
                if !caller.may(Permission::PassWithPin(purpose)) {
                    return Err(Denied::Unseen);
                }
                pin::Want::Pass(purpose)
            }
        };
        Ok(pin::Ticket {
            screen: place(&self.screens, caller.name()).ok_or(Denied::Unseen)?,
            want,
            number,
        })
    }

    /// The number of the device that this is about, for a caller who needs a PIN for it.
    fn device(&self, caller: &Caller, want: Want<'_>) -> Result<usize, Denied> {
        let (name, kind, command) = want.order().ok_or(Denied::WrongKind)?;
        needs_pin(caller, kind, command)?;
        if !caller.includes(name) {
            return Err(Denied::Unseen);
        }
        let mut devices = self.devices.iter();
        let place = devices.position(|(its_name, its)| **its_name == *name && *its == kind);
        place.ok_or(Denied::Unseen)
    }

    /// A right PIN gave this order for the device with this number.
    fn gives(&self, device: usize, wrong: u32, order: GoalOrder) -> Answer {
        // It was in the list when it got its ticket.
        self.devices
            .get(device)
            .map_or(Answer::NoTicket, |(device, _)| Answer::Goal {
                device: Arc::clone(device),
                order,
                wrong,
            })
    }

    fn step(&mut self, now: Duration, event: Event) -> Answer {
        let asked = match event {
            Event::Try(ticket) => Some(ticket),
            _ => None,
        };
        match self.guard.step(nanoseconds(now), event) {
            pin::Answer::Good => Answer::Good,
            // It only says so to a try.
            pin::Answer::Look => asked.map_or(Answer::NoTicket, |it| Answer::Look(Looking(it))),
            pin::Answer::Unlock(word) => match self.devices.get(word.device()) {
                Some((lock, _)) => Answer::Unlock {
                    lock: Arc::clone(lock),
                    wrong: word.wrong(),
                    order: BoltOrder::unlock(word),
                },
                // It was in the list when it got its ticket.
                None => Answer::NoTicket,
            },
            pin::Answer::OpenGarage(word) => {
                self.gives(word.device(), word.wrong(), GoalOrder::open_garage(word))
            }
            pin::Answer::AlarmOff(word) => {
                self.gives(word.device(), word.wrong(), GoalOrder::alarm_off(word))
            }
            pin::Answer::Pass(word) => match self.screens.get(word.screen()) {
                Some(screen) => Answer::Pass {
                    wrong: word.wrong(),
                    earned: Earned::new(Arc::clone(screen), word),
                },
                None => Answer::NoTicket,
            },
            pin::Answer::Wrong { tries_left } => Answer::Wrong { tries_left },
            pin::Answer::Paused { left } => Answer::Paused {
                left: Duration::from_nanos(left),
            },
            pin::Answer::Busy => Answer::Busy,
            // It says nothing only when nobody asked.
            pin::Answer::NoTicket | pin::Answer::Nothing => Answer::NoTicket,
        }
    }
}

fn place(names: &[Arc<str>], name: &str) -> Option<usize> {
    names.iter().position(|it| **it == *name)
}

fn some(left: u64) -> Option<Duration> {
    (left > 0).then_some(Duration::from_nanos(left))
}

/// Whether this caller may give this order, and only with a PIN. Somebody who may do it without one gets no ticket.
///
/// # Errors
/// Why not.
pub fn needs_pin(caller: &Caller, kind: Kind, command: Command) -> Result<(), Denied> {
    match caller.allow(kind, command) {
        Err(Denied::NeedsPin) => Ok(()),
        Ok(_) => Err(Denied::WrongKind),
        Err(denied) => Err(denied),
    }
}
