//! Who may do what. Nothing is allowed unless a caller's own list says so.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::device::{Command, Kind, Setting, Turn};
use crate::goal::Goal;
use crate::passes::{PURPOSES, Purpose};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// See devices and their state. The lock needs `SeeLock` or `Lock` too, and so do a garage door and an alarm
    /// with theirs.
    Read,
    /// Change fans, lights and plugs, and nothing else.
    Control,
    /// See the lock, on top of `Read`, and nothing more. Without this or `Lock`, the lock doesn't exist for this
    /// caller.
    SeeLock,
    /// Lock, and see the lock like `SeeLock`.
    Lock,
    /// Unlock without a PIN, on top of `Lock`. Nothing else implies it.
    Unlock,
    /// Unlock with a parent's PIN, on top of `Lock`. By itself it gives no order at all: see [`crate::pins`].
    UnlockWithPin,
    /// See a garage door, on top of `Read`, and nothing more.
    SeeGarage,
    /// See a garage door like `SeeGarage`, and open it with a parent's PIN. By itself it gives no order at all, and there
    /// is no right to open one without a PIN, or to close one.
    OpenGarageWithPin,
    /// See an alarm, on top of `Read`, and nothing more.
    SeeAlarm,
    /// See an alarm like `SeeAlarm`, turn it on, and turn it off with a parent's PIN. There is no right to turn it off
    /// without one.
    SetAlarm,
    /// Get a pass for this with a parent's PIN. By itself it gives nothing: see [`crate::passes`].
    PassWithPin(Purpose),
    /// Ask whether a pass that somebody shows is good. It gives no way to get one.
    CheckPasses,
    /// Play the part of the world for a pretend device: open the door, jam the bolt.
    Pretend,
}

/// The devices a caller's permissions apply to. An empty list allows none.
#[derive(Clone, Debug)]
pub enum Devices {
    All,
    Only(BTreeSet<String>),
}

/// Someone or something that asks, with the list of what it may do.
#[derive(Clone, Debug)]
pub struct Caller {
    name: Arc<str>,
    may: Vec<Permission>,
    devices: Devices,
}

/// An order for the bolt, already allowed.
///
/// The inside is private to this file. A caller who may unlock without a PIN gets an unlock from
/// [`Caller::allow`]. Everything else in this crate, the rules included, can only make
/// [`BoltOrder::lock`], or needs the word of the crate `pin` for an unlock. So a rule that unlocks, or a
/// way around the PIN, can't be written by mistake.
#[derive(Debug, PartialEq, Eq)]
pub struct BoltOrder(Turn);

impl BoltOrder {
    pub(crate) const fn lock() -> Self {
        Self(Turn::Lock)
    }

    /// An unlock for a right PIN. It uses up the word for it, which only a guard in the crate `pin` can
    /// give, and which nobody can copy.
    pub(crate) fn unlock(_word: ::pin::Unlock) -> Self {
        Self(Turn::Unlock)
    }

    #[must_use]
    pub const fn turn(&self) -> Turn {
        self.0
    }
}

/// An order for a garage door or an alarm, already allowed.
///
/// The inside is private to this file, as in [`BoltOrder`]. Here even [`Caller::allow`] can only turn an alarm on. For
/// everything else there must be the word of the crate `pin` for just that, and each has a type of its own.
#[derive(Debug, PartialEq, Eq)]
pub struct GoalOrder(Goal);

impl GoalOrder {
    pub(crate) fn open_garage(_word: ::pin::OpenGarage) -> Self {
        Self(Goal::GarageOpen)
    }

    pub(crate) fn alarm_off(_word: ::pin::AlarmOff) -> Self {
        Self(Goal::AlarmOff)
    }

    #[must_use]
    pub const fn goal(&self) -> Goal {
        self.0
    }
}

/// A command that its caller may give.
#[derive(Debug, PartialEq, Eq)]
pub enum Allowed {
    Set(Setting),
    Bolt(BoltOrder),
    Goal(GoalOrder),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    /// The answer must be the same as for a device that doesn't exist.
    Unseen,
    /// The caller knows the device, but may not do this to it.
    Forbidden,
    /// The caller may do that, but only with a parent's PIN: see [`crate::pins`].
    NeedsPin,
    /// This kind of device can't do that.
    WrongKind,
}

impl Caller {
    #[must_use]
    pub fn new(name: &str, may: &[Permission], devices: Devices) -> Self {
        Self {
            name: name.into(),
            may: may.to_vec(),
            devices,
        }
    }

    #[must_use]
    pub fn includes(&self, name: &str) -> bool {
        match &self.devices {
            Devices::All => true,
            Devices::Only(names) => names.contains(name),
        }
    }

    #[must_use]
    pub fn sees_device(&self, name: &str, kind: Kind) -> bool {
        self.includes(name) && self.sees(kind)
    }

    #[must_use]
    pub const fn name(&self) -> &Arc<str> {
        &self.name
    }

    #[must_use]
    pub fn may(&self, permission: Permission) -> bool {
        self.may.contains(&permission)
    }

    /// Whether somebody types PINs there, for whatever. All their wrong ones count together: see [`crate::pins`].
    #[must_use]
    pub fn takes_pins(&self) -> bool {
        let mut passes = PURPOSES.into_iter().map(Permission::PassWithPin);
        self.may(Permission::UnlockWithPin)
            || self.may(Permission::OpenGarageWithPin)
            || self.may(Permission::SetAlarm)
            || passes.any(|pass| self.may(pass))
    }

    /// Whether this caller may know the state of such a device.
    #[must_use]
    pub fn sees(&self, kind: Kind) -> bool {
        let either = |one, other| self.may(one) || self.may(other);
        self.may(Permission::Read)
            && match kind {
                Kind::Lock => either(Permission::SeeLock, Permission::Lock),
                Kind::Garage => either(Permission::SeeGarage, Permission::OpenGarageWithPin),
                Kind::Alarm => either(Permission::SeeAlarm, Permission::SetAlarm),
                Kind::Fan
                | Kind::Light
                | Kind::Plug
                | Kind::Door
                | Kind::Leak
                | Kind::Temperature => true,
            }
    }

    /// Whether this caller may know that such a device exists: it can see it or control it.
    #[must_use]
    pub fn reaches(&self, kind: Kind) -> bool {
        self.sees(kind)
            || match kind {
                Kind::Fan | Kind::Light | Kind::Plug => self.may(Permission::Control),
                Kind::Lock => self.may(Permission::Lock),
                Kind::Garage => self.may(Permission::OpenGarageWithPin),
                Kind::Alarm => self.may(Permission::SetAlarm),
                Kind::Door | Kind::Leak | Kind::Temperature => false,
            }
    }

    /// Checks one command for one kind of device.
    ///
    /// # Errors
    /// When the caller may not give it, or the device can't do it.
    pub fn allow(&self, kind: Kind, command: Command) -> Result<Allowed, Denied> {
        if !self.reaches(kind) {
            return Err(Denied::Unseen);
        }
        match (kind, command) {
            (Kind::Lock, Command::Turn(_)) if !self.may(Permission::Lock) => Err(Denied::Forbidden),
            (Kind::Lock, Command::Turn(Turn::Lock)) => Ok(Allowed::Bolt(BoltOrder::lock())),
            (Kind::Lock, Command::Turn(Turn::Unlock)) => {
                if self.may(Permission::Unlock) {
                    Ok(Allowed::Bolt(BoltOrder(Turn::Unlock)))
                } else if self.may(Permission::UnlockWithPin) {
                    Err(Denied::NeedsPin)
                } else {
                    Err(Denied::Forbidden)
                }
            }
            (Kind::Fan | Kind::Light | Kind::Plug, Command::Set(setting))
                if setting.kind() == kind =>
            {
                if self.may(Permission::Control) {
                    Ok(Allowed::Set(setting))
                } else {
                    Err(Denied::Forbidden)
                }
            }
            // Never without a PIN, whoever asks.
            (Kind::Garage, Command::Reach(Goal::GarageOpen)) => {
                Err(if self.may(Permission::OpenGarageWithPin) {
                    Denied::NeedsPin
                } else {
                    Denied::Forbidden
                })
            }
            (Kind::Alarm, Command::Reach(goal @ (Goal::AlarmOn | Goal::AlarmOff))) => {
                if !self.may(Permission::SetAlarm) {
                    Err(Denied::Forbidden)
                } else if goal == Goal::AlarmOn {
                    Ok(Allowed::Goal(GoalOrder(Goal::AlarmOn)))
                } else {
                    Err(Denied::NeedsPin)
                }
            }
            _ => Err(Denied::WrongKind),
        }
    }
}
