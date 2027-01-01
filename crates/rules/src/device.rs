//! Devices, their state, and what can be asked of them.

pub use bolt::{Bolt, Door, Turn};

use crate::goal::Goal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fan,
    Light,
    Plug,
    /// A sensor that says whether a door is open. It can't be controlled.
    Door,
    /// A sensor that says whether there is water where it shouldn't be.
    Leak,
    /// A thermometer. It can't be controlled.
    Temperature,
    Lock,
    /// A garage door. It can only be told to open, and only with a parent's PIN: see [`crate::goal`].
    Garage,
    /// An alarm. Only a parent's PIN turns it off.
    Alarm,
}

/// A speed or a brightness, from 1 to 100. Zero is not a level: that is `on: false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level(u8);

impl Level {
    #[must_use]
    pub const fn new(percent: u8) -> Option<Self> {
        if percent >= 1 && percent <= 100 {
            Some(Self(percent))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn percent(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fan {
    pub on: bool,
    pub speed: Level,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Light {
    pub on: bool,
    /// `None`: this light can't dim.
    pub brightness: Option<Level>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Leak {
    Wet,
    Dry,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Garage {
    Closed,
    Open,
    Moving,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Alarm {
    Off,
    On,
    /// It is on, and has noticed something.
    Ringing,
    #[default]
    Unknown,
}

/// What is known about a device. `None` is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Fan(Option<Fan>),
    Light(Option<Light>),
    Plug(Option<bool>),
    Door(Door),
    Leak(Leak),
    /// Whole degrees Fahrenheit.
    Temperature(Option<i16>),
    Lock(Bolt),
    Garage(Garage),
    Alarm(Alarm),
}

impl State {
    #[must_use]
    pub const fn unknown(kind: Kind) -> Self {
        match kind {
            Kind::Fan => Self::Fan(None),
            Kind::Light => Self::Light(None),
            Kind::Plug => Self::Plug(None),
            Kind::Door => Self::Door(Door::Unknown),
            Kind::Leak => Self::Leak(Leak::Unknown),
            Kind::Temperature => Self::Temperature(None),
            Kind::Lock => Self::Lock(Bolt::Unknown),
            Kind::Garage => Self::Garage(Garage::Unknown),
            Kind::Alarm => Self::Alarm(Alarm::Unknown),
        }
    }

    #[must_use]
    pub const fn kind(self) -> Kind {
        match self {
            Self::Fan(_) => Kind::Fan,
            Self::Light(_) => Kind::Light,
            Self::Plug(_) => Kind::Plug,
            Self::Door(_) => Kind::Door,
            Self::Leak(_) => Kind::Leak,
            Self::Temperature(_) => Kind::Temperature,
            Self::Lock(_) => Kind::Lock,
            Self::Garage(_) => Kind::Garage,
            Self::Alarm(_) => Kind::Alarm,
        }
    }

    /// Whether a fan, a light or a plug is on. `None`: unknown, or it isn't one of these, such as an alarm.
    #[must_use]
    pub fn is_on(self) -> Option<bool> {
        match self {
            Self::Fan(fan) => fan.map(|fan| fan.on),
            Self::Light(light) => light.map(|light| light.on),
            Self::Plug(on) => on,
            Self::Door(_)
            | Self::Leak(_)
            | Self::Temperature(_)
            | Self::Lock(_)
            | Self::Garage(_)
            | Self::Alarm(_) => None,
        }
    }

    #[must_use]
    pub fn is_unknown(self) -> bool {
        self == Self::unknown(self.kind())
    }
}

/// A change to an ordinary device. `None` leaves that part as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Fan {
        on: Option<bool>,
        speed: Option<Level>,
    },
    Light {
        on: Option<bool>,
        brightness: Option<Level>,
    },
    Plug {
        on: bool,
    },
}

impl Setting {
    /// Only on or off. `None` for what isn't an ordinary device, above all a lock, a garage door or an alarm.
    #[must_use]
    pub const fn switch(kind: Kind, on: bool) -> Option<Self> {
        match kind {
            Kind::Fan => Some(Self::Fan {
                on: Some(on),
                speed: None,
            }),
            Kind::Light => Some(Self::Light {
                on: Some(on),
                brightness: None,
            }),
            Kind::Plug => Some(Self::Plug { on }),
            Kind::Door
            | Kind::Leak
            | Kind::Temperature
            | Kind::Lock
            | Kind::Garage
            | Kind::Alarm => None,
        }
    }

    #[must_use]
    pub const fn kind(self) -> Kind {
        match self {
            Self::Fan { .. } => Kind::Fan,
            Self::Light { .. } => Kind::Light,
            Self::Plug { .. } => Kind::Plug,
        }
    }

    /// Whether who gives this order wants the device to be on. A speed or a brightness alone doesn't turn
    /// it on, but it is for a device that is on.
    #[must_use]
    pub const fn wants_on(self) -> bool {
        match self {
            Self::Fan { on, speed: level }
            | Self::Light {
                on,
                brightness: level,
            } => match on {
                Some(on) => on,
                None => level.is_some(),
            },
            Self::Plug { on } => on,
        }
    }
}

/// What a caller asks for. It does nothing by itself: see [`crate::Caller::allow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Set(Setting),
    Turn(Turn),
    Reach(Goal),
}
