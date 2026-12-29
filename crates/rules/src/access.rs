//! Who may do what. Nothing is allowed unless a caller's own list says so.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::device::{Command, Kind, Setting, Turn};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// See devices and their state. The lock needs `Lock` too.
    Read,
    /// Change fans, lights and plugs. Never the lock.
    Control,
    /// Lock. Without it the lock doesn't exist for this caller.
    Lock,
    /// Unlock, on top of `Lock`. Nothing else implies it.
    Unlock,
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
/// The inside is private to this file. A caller who may unlock gets an unlock from
/// [`Caller::allow`]; everything else in this crate, the rules included, can only make
/// [`BoltOrder::lock`]. So a rule that unlocks can't be written by mistake.
#[derive(Debug, PartialEq, Eq)]
pub struct BoltOrder(Turn);

impl BoltOrder {
    pub(crate) const fn lock() -> Self {
        Self(Turn::Lock)
    }

    #[must_use]
    pub const fn turn(&self) -> Turn {
        self.0
    }
}

/// A command that its caller may give.
#[derive(Debug, PartialEq, Eq)]
pub enum Allowed {
    Set(Setting),
    Bolt(BoltOrder),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    /// The answer must be the same as for a device that doesn't exist.
    Unseen,
    /// The caller knows the device, but may not do this to it.
    Forbidden,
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

    /// Whether this caller may know the state of such a device.
    #[must_use]
    pub fn sees(&self, kind: Kind) -> bool {
        self.may(Permission::Read) && (kind != Kind::Lock || self.may(Permission::Lock))
    }

    /// Whether this caller may know that such a device exists: it can see it or control it.
    #[must_use]
    pub fn reaches(&self, kind: Kind) -> bool {
        self.sees(kind)
            || match kind {
                Kind::Fan | Kind::Light | Kind::Plug => self.may(Permission::Control),
                Kind::Lock => self.may(Permission::Lock),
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
            (Kind::Lock, Command::Turn(turn)) => {
                let may = match turn {
                    Turn::Lock => self.may(Permission::Lock),
                    Turn::Unlock => self.may(Permission::Lock) && self.may(Permission::Unlock),
                };
                if may {
                    Ok(Allowed::Bolt(BoltOrder(turn)))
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
            _ => Err(Denied::WrongKind),
        }
    }
}
