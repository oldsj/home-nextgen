//! What the bridge can show, and how that looks to `HomeKit`.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::Error;

/// Where something is in `HomeKit`: the accessory's ID, then the characteristic's.
pub(crate) type Place = (u64, u64);

/// The bridge's own accessory ID.
pub(crate) const BRIDGE: u64 = 1;

/// A device to show in Apple Home.
#[derive(Debug, Clone)]
pub struct Accessory {
    /// 2 or more, and different for every accessory. Apple Home hangs the room, the name, the scenes and the
    /// automations on it. So keep it beside the device in your settings, don't count it off a list, and
    /// never give a removed device's number to another one.
    pub id: u64,
    pub info: Info,
    pub kind: Kind,
}

/// What Apple Home shows under a device's settings.
#[derive(Debug, Clone)]
pub struct Info {
    /// Apple Home asks for it once. After that people rename things there.
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    /// At least 2 characters.
    pub serial: String,
    /// Numbers with dots, such as `1.0.2`.
    pub firmware: String,
}

/// An accessory does one thing. A fan with a lamp is two accessories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Light {
        dimmable: bool,
    },
    Fan,
    Outlet,
    Switch,
    ContactSensor,
    LeakSensor,
    Lock {
        /// Only take a new target when it comes within the time its sender gave, so that a request that got
        /// stuck can't open the door later. Say `true` for a real lock: Apple's own example lock does, and
        /// Apple's controllers then do it by themselves. Some other controllers can't, and get an error.
        timed: bool,
    },
}

/// Something about an accessory that can be read, and maybe written or followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Property {
    On,
    Brightness,
    Active,
    Speed,
    Contact,
    Leak,
    Working,
    Fault,
    Lock,
    LockTarget,
}

/// The value of a [`Property`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// A light, an outlet or a switch.
    On(bool),
    /// Percent.
    Brightness(u8),
    /// A fan.
    Active(bool),
    /// Percent.
    Speed(u8),
    Contact(Contact),
    Leak(Leak),
    /// A sensor that works. Apple's "Status Active": false when nobody hears from it. It can still be read
    /// then, unlike what the sensor says.
    Working(bool),
    /// A sensor with a fault that may keep it from doing its job. Apple's "Status Fault".
    Fault(bool),
    /// Where the bolt is.
    Lock(LockState),
    /// Where the bolt should go.
    LockTarget(LockTarget),
}

/// `HomeKit` has no word for "don't know" here. Answer [`Refusal::Unreachable`](crate::Refusal) instead, and
/// tell it with [`State::Working`] and [`State::Fault`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contact {
    Closed,
    Open,
}

/// The same goes for "don't know" here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leak {
    Dry,
    Wet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    Unlocked,
    Locked,
    Jammed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockTarget {
    Unlocked,
    Locked,
}

impl State {
    #[must_use]
    pub fn property(self) -> Property {
        match self {
            Self::On(_) => Property::On,
            Self::Brightness(_) => Property::Brightness,
            Self::Active(_) => Property::Active,
            Self::Speed(_) => Property::Speed,
            Self::Contact(_) => Property::Contact,
            Self::Leak(_) => Property::Leak,
            Self::Working(_) => Property::Working,
            Self::Fault(_) => Property::Fault,
            Self::Lock(_) => Property::Lock,
            Self::LockTarget(_) => Property::LockTarget,
        }
    }

    pub(crate) fn to_json(self) -> Value {
        match self {
            Self::On(on) | Self::Working(on) => on.into(),
            Self::Brightness(percent) | Self::Speed(percent) => percent.min(100).into(),
            Self::Active(flag) | Self::Fault(flag) => u8::from(flag).into(),
            Self::Contact(Contact::Closed) | Self::Leak(Leak::Dry) => 0.into(),
            Self::Contact(Contact::Open) | Self::Leak(Leak::Wet) => 1.into(),
            Self::Lock(LockState::Unlocked) | Self::LockTarget(LockTarget::Unlocked) => 0.into(),
            Self::Lock(LockState::Locked) | Self::LockTarget(LockTarget::Locked) => 1.into(),
            Self::Lock(LockState::Jammed) => 2.into(),
            Self::Lock(LockState::Unknown) => 3.into(),
        }
    }

    /// A value to write. `None` when it isn't one this property can have.
    pub(crate) fn from_json(property: Property, value: &Value) -> Option<Self> {
        let flag = || {
            value.as_bool().or_else(|| {
                [false, true]
                    .get(usize::try_from(value.as_u64()?).ok()?)
                    .copied()
            })
        };
        let percent = || {
            let number = value
                .as_f64()
                .filter(|number| (0.0..=100.0).contains(number))?;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "it is 0 to 100"
            )]
            Some(number.round() as u8)
        };
        Some(match property {
            Property::On => Self::On(flag()?),
            Property::Active => Self::Active(flag()?),
            Property::Brightness => Self::Brightness(percent()?),
            Property::Speed => Self::Speed(percent()?),
            Property::LockTarget if flag()? => Self::LockTarget(LockTarget::Locked),
            Property::LockTarget => Self::LockTarget(LockTarget::Unlocked),
            Property::Contact
            | Property::Leak
            | Property::Working
            | Property::Fault
            | Property::Lock => return None,
        })
    }
}

/// What is behind a characteristic.
pub(crate) enum Source {
    Fixed(Value),
    /// Writing to it makes the accessory show which one it is.
    Identify,
    Live(Property),
}

pub(crate) struct Characteristic {
    id: u64,
    /// Apple's short ID for the type.
    kind: &'static str,
    format: &'static str,
    /// `pr`: read, `pw`: write, `ev`: follow, `tw`: write only in time.
    perms: &'static [&'static str],
    highest: Option<u8>,
    pub(crate) source: Source,
}

impl Characteristic {
    pub(crate) fn may(&self, perm: &str) -> bool {
        self.perms.contains(&perm)
    }

    pub(crate) fn kind(&self) -> &'static str {
        self.kind
    }

    pub(crate) fn perms(&self) -> &'static [&'static str] {
        self.perms
    }

    /// Everything but the value.
    pub(crate) fn describe(&self, into: &mut Map<String, Value>) {
        into.insert("format".into(), self.format.into());
        if let Some(highest) = self.highest {
            into.insert("minValue".into(), 0.into());
            into.insert("maxValue".into(), highest.into());
            into.insert("minStep".into(), 1.into());
            if highest == 100 {
                into.insert("unit".into(), "percentage".into());
            }
        }
    }
}

struct Service {
    id: u64,
    kind: &'static str,
    characteristics: Vec<Characteristic>,
}

/// Every accessory, in `HomeKit`'s terms.
pub(crate) struct Database(Vec<(u64, Vec<Service>)>);

impl Database {
    pub(crate) fn new(bridge: &Info, accessories: &[Accessory]) -> Result<Self, Error> {
        let mut ids = BTreeSet::from([BRIDGE]);
        for accessory in accessories {
            if accessory.id == 0 || !ids.insert(accessory.id) {
                return Err(Error::Accessory(accessory.id, "its ID is 0, 1 or taken"));
            }
        }
        let protocol = Service {
            id: 8,
            kind: "A2",
            characteristics: vec![text(9, "37", "1.1.0")],
        };
        let mut all = vec![(BRIDGE, vec![information(BRIDGE, bridge)?, protocol])];
        for Accessory { id, info, kind } in accessories {
            all.push((*id, vec![information(*id, info)?, service(*kind)]));
        }
        Ok(Self(all))
    }

    fn all(&self) -> impl Iterator<Item = (Place, &Characteristic)> {
        self.0.iter().flat_map(|(accessory, services)| {
            let characteristics = services.iter().flat_map(|service| &service.characteristics);
            characteristics.map(|characteristic| ((*accessory, characteristic.id), characteristic))
        })
    }

    pub(crate) fn find(&self, place: Place) -> Option<&Characteristic> {
        self.all()
            .find_map(|(at, characteristic)| (at == place).then_some(characteristic))
    }

    pub(crate) fn place(&self, accessory: u64, property: Property) -> Option<Place> {
        let mut live = self.all().filter(|(place, _)| place.0 == accessory);
        live.find_map(|(place, it)| {
            matches!(it.source, Source::Live(found) if found == property).then_some(place)
        })
    }

    /// Everything that can be read.
    pub(crate) fn readable(&self) -> Vec<Place> {
        self.all()
            .filter(|(_, it)| it.may("pr"))
            .map(|(place, _)| place)
            .collect()
    }

    /// The answer to `/accessories`. `value` gives null for what can't be read now.
    pub(crate) fn to_json(&self, value: impl Fn(Place) -> Value) -> Value {
        let accessories = self.0.iter().map(|(accessory, services)| {
            let services = services.iter().map(|service| {
                let characteristics = service.characteristics.iter().map(|it| {
                    let mut json = Map::new();
                    json.insert("iid".into(), it.id.into());
                    json.insert("type".into(), it.kind.into());
                    json.insert("perms".into(), it.perms.into());
                    it.describe(&mut json);
                    if it.may("pr") {
                        json.insert("value".into(), value((*accessory, it.id)));
                    }
                    Value::Object(json)
                });
                let characteristics: Vec<Value> = characteristics.collect();
                json!({ "iid": service.id, "type": service.kind, "characteristics": characteristics })
            });
            json!({ "aid": accessory, "services": services.collect::<Vec<_>>() })
        });
        json!({ "accessories": accessories.collect::<Vec<_>>() })
    }

    /// Changes when a controller must ask for the list again.
    pub(crate) fn layout(&self) -> [u8; 32] {
        let fixed = |place| match self.find(place) {
            Some(Characteristic {
                source: Source::Fixed(value),
                ..
            }) => value.clone(),
            _ => Value::Null,
        };
        Sha256::digest(self.to_json(fixed).to_string()).into()
    }
}

// The IDs of services and characteristics. Apple Home remembers them, so a number never gets another meaning.
// 1 to 9 are in every accessory, and each kind has its own ten.

fn information(accessory: u64, info: &Info) -> Result<Service, Error> {
    // Apple Home refuses the whole bridge over one of these, without saying why.
    let texts = [
        &info.name,
        &info.manufacturer,
        &info.model,
        &info.serial,
        &info.firmware,
    ];
    if texts.iter().any(|text| text.is_empty() || text.len() > 63) || info.serial.len() < 2 {
        return Err(Error::Accessory(
            accessory,
            "a text about it is empty or too long",
        ));
    }
    let mut numbers = info.firmware.split('.');
    if numbers.clone().count() > 3 || !numbers.all(|number| number.parse::<u32>().is_ok()) {
        return Err(Error::Accessory(
            accessory,
            "its firmware version isn't like 1.0.2",
        ));
    }
    let identify = Characteristic {
        id: 2,
        kind: "14",
        format: "bool",
        perms: &["pw"],
        highest: None,
        source: Source::Identify,
    };
    let characteristics = vec![
        identify,
        text(3, "20", &info.manufacturer),
        text(4, "21", &info.model),
        text(5, "23", &info.name),
        text(6, "30", &info.serial),
        text(7, "52", &info.firmware),
    ];
    Ok(Service {
        id: 1,
        kind: "3E",
        characteristics,
    })
}

fn service(kind: Kind) -> Service {
    const CONTROL: &[&str] = &["pr", "pw", "ev"];
    const TIMED: &[&str] = &["pr", "pw", "ev", "tw"];
    const SENSE: &[&str] = &["pr", "ev"];

    let live = |id, kind, format, highest, perms, property| Characteristic {
        id,
        kind,
        format,
        perms,
        highest,
        source: Source::Live(property),
    };
    let on = |id| live(id, "25", "bool", None, CONTROL, Property::On);
    // Whether a sensor can be believed. What it says is an error when nobody hears from it, but these aren't.
    let working = |id| live(id, "75", "bool", None, SENSE, Property::Working);
    let fault = |id| live(id, "77", "uint8", Some(1), SENSE, Property::Fault);
    let (id, kind, characteristics) = match kind {
        Kind::Light { dimmable } => {
            let brightness = live(12, "8", "int", Some(100), CONTROL, Property::Brightness);
            (
                10,
                "43",
                [on(11)]
                    .into_iter()
                    .chain(dimmable.then_some(brightness))
                    .collect(),
            )
        }
        Kind::Fan => {
            let active = live(21, "B0", "uint8", Some(1), CONTROL, Property::Active);
            (
                20,
                "B7",
                vec![
                    active,
                    live(22, "29", "float", Some(100), CONTROL, Property::Speed),
                ],
            )
        }
        Kind::Outlet => {
            // "In use" is required, and means that something is plugged in.
            let in_use = Characteristic {
                id: 32,
                kind: "26",
                format: "bool",
                perms: SENSE,
                highest: None,
                source: Source::Fixed(true.into()),
            };
            (30, "47", vec![on(31), in_use])
        }
        Kind::Switch => (40, "49", vec![on(41)]),
        Kind::ContactSensor => (
            50,
            "80",
            vec![
                live(51, "6A", "uint8", Some(1), SENSE, Property::Contact),
                working(52),
                fault(53),
            ],
        ),
        Kind::LeakSensor => (
            70,
            "83",
            vec![
                live(71, "70", "uint8", Some(1), SENSE, Property::Leak),
                working(72),
                fault(73),
            ],
        ),
        Kind::Lock { timed } => {
            let perms = if timed { TIMED } else { CONTROL };
            let state = live(61, "1D", "uint8", Some(3), SENSE, Property::Lock);
            (
                60,
                "45",
                vec![
                    state,
                    live(62, "1E", "uint8", Some(1), perms, Property::LockTarget),
                ],
            )
        }
    };
    Service {
        id,
        kind,
        characteristics,
    }
}

fn text(id: u64, kind: &'static str, value: &str) -> Characteristic {
    Characteristic {
        id,
        kind,
        format: "string",
        perms: &["pr"],
        highest: None,
        source: Source::Fixed(value.into()),
    }
}
