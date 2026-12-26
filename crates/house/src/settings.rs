//! The settings file. Everything is checked at the start, and one mistake refuses the file:
//! a service that guesses what was meant is worse than one that doesn't start.

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rules::fans::MorningFans;
use rules::lock::Limits;
use rules::{Caller, Kind, Permission};
use serde::Deserialize;

use crate::keys::KeyHash;

/// An order that the lock doesn't confirm in this time is over.
const CONFIRM_WITHIN: Duration = Duration::from_secs(20);
/// Auto-lock stops after this many orders in a row that didn't lock.
const TRIES: u8 = 3;

pub struct Settings {
    pub listen: SocketAddr,
    pub(crate) devices: Vec<DeviceSettings>,
    pub(crate) callers: Vec<Known>,
    pub(crate) fans: Option<MorningFans>,
    /// Shows the house in Apple Home. See [`crate::apple`].
    pub apple: Option<Apple>,
}

/// How to show the house in Apple Home.
pub struct Apple {
    pub(crate) caller: String,
    pub(crate) name: String,
    pub(crate) listen: SocketAddr,
    /// The network interface to announce the bridge on. Without one, only this computer can use it.
    pub(crate) announce_on: Option<String>,
    pub(crate) state_file: PathBuf,
    pub(crate) setup_code_file: PathBuf,
    /// The devices with a `homekit_id`.
    pub(crate) shown: Vec<(u64, Arc<str>, Kind)>,
}

impl Apple {
    /// Who has what is in this file can pair, as long as nobody is paired.
    #[must_use]
    pub fn setup_code_file(&self) -> &Path {
        &self.setup_code_file
    }
}

pub(crate) struct DeviceSettings {
    pub name: Arc<str>,
    pub role: Role,
}

pub(crate) enum Role {
    /// A fan, a light or a plug.
    Ordinary(Kind),
    Door {
        max_age: Duration,
    },
    Lock {
        door: Arc<str>,
        limits: Limits,
    },
}

impl Role {
    pub const fn kind(&self) -> Kind {
        match self {
            Self::Ordinary(kind) => *kind,
            Self::Door { .. } => Kind::Door,
            Self::Lock { .. } => Kind::Lock,
        }
    }
}

pub(crate) struct Known {
    pub caller: Arc<Caller>,
    pub key: Option<KeyHash>,
}

/// Why the settings are refused.
#[derive(Debug)]
pub struct BadSettings(String);

impl fmt::Display for BadSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BadSettings {}

fn bad<T>(why: impl Into<String>) -> Result<T, BadSettings> {
    Err(BadSettings(why.into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    listen: SocketAddr,
    devices: Vec<DeviceEntry>,
    morning_fans: Option<MorningFansEntry>,
    #[serde(default)]
    auto_lock: Vec<AutoLockEntry>,
    #[serde(default)]
    callers: Vec<CallerEntry>,
    homekit: Option<HomekitEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceEntry {
    name: String,
    kind: KindEntry,
    door: Option<String>,
    silent_after_minutes: Option<u64>,
    homekit_id: Option<u64>,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum KindEntry {
    Fan,
    Light,
    Plug,
    Door,
    Lock,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HomekitEntry {
    caller: String,
    name: String,
    listen: SocketAddr,
    announce_on: Option<String>,
    state_file: PathBuf,
    setup_code_file: PathBuf,
}

impl HomekitEntry {
    /// Who can reach the bridge is a choice, never an accident: other computers only when the
    /// settings name the network, and then no lock and no door sensor. That the network really has
    /// this address is checked at the start.
    fn check_reach(&self, lock_or_door: Option<&str>) -> Result<(), BadSettings> {
        let Some(network) = &self.announce_on else {
            return if self.listen.ip().is_loopback() {
                Ok(())
            } else {
                bad("homekit: without `announce_on`, `listen` is only an address of this computer")
            };
        };
        if network.trim().is_empty() {
            return bad("homekit: `announce_on` is a network interface, such as \"eth0\"");
        }
        let at_home = match self.listen.ip() {
            IpAddr::V4(ip) => ip.is_private() || ip.is_documentation(),
            IpAddr::V6(_) => false,
        };
        if !at_home {
            return bad(
                "homekit: with `announce_on`, `listen` is this computer's own IPv4 address on \
                 the home network, such as 192.0.2.7:7118",
            );
        }
        lock_or_door.map_or(Ok(()), |name| {
            bad(format!(
                "homekit: {name}: no lock or door sensor on a network yet. docs/homekit.md says \
                 what is missing"
            ))
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MorningFansEntry {
    at: String,
    fans: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AutoLockEntry {
    lock: String,
    delay_minutes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallerEntry {
    name: String,
    key_hash: Option<String>,
    #[serde(default)]
    may: Vec<PermissionEntry>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PermissionEntry {
    Read,
    Control,
    Lock,
    Unlock,
    Pretend,
}

impl From<PermissionEntry> for Permission {
    fn from(entry: PermissionEntry) -> Self {
        match entry {
            PermissionEntry::Read => Self::Read,
            PermissionEntry::Control => Self::Control,
            PermissionEntry::Lock => Self::Lock,
            PermissionEntry::Unlock => Self::Unlock,
            PermissionEntry::Pretend => Self::Pretend,
        }
    }
}

impl Settings {
    /// Reads and checks a settings file.
    ///
    /// # Errors
    /// For anything that is unknown, missing, double or makes no sense.
    pub fn parse(text: &str) -> Result<Self, BadSettings> {
        let file: File = toml::from_str(text).map_err(|error| {
            // Not the error's own text: it quotes the line, and there could be a key in it.
            let before = error.span().and_then(|span| text.get(..span.start));
            let line = before.map_or(0, |before| before.matches('\n').count() + 1);
            BadSettings(format!("line {line}: {}", error.message()))
        })?;
        if !file.listen.ip().is_loopback() {
            return bad("listen: only an address of this computer, such as 127.0.0.1");
        }
        unique("device", file.devices.iter().map(|device| &device.name))?;
        unique("caller", file.callers.iter().map(|caller| &caller.name))?;
        unique(
            "auto_lock for",
            file.auto_lock.iter().map(|rule| &rule.lock),
        )?;
        for rule in &file.auto_lock {
            file.find(&rule.lock, KindEntry::Lock, "auto_lock")?;
        }
        let devices: Vec<DeviceSettings> = file
            .devices
            .iter()
            .map(|device| file.device(device))
            .collect::<Result<_, _>>()?;
        let callers = callers(&file.callers)?;
        Ok(Self {
            listen: file.listen,
            fans: file.morning_fans()?,
            apple: file.apple(&devices, &callers)?,
            devices,
            callers,
        })
    }
}

impl File {
    /// Refuses a name that isn't a device of this kind.
    fn find(&self, name: &str, kind: KindEntry, place: &str) -> Result<&DeviceEntry, BadSettings> {
        match self.devices.iter().find(|device| device.name == name) {
            Some(device) if device.kind == kind => Ok(device),
            Some(_) => bad(format!("{place}: {name} is the wrong kind of device")),
            None => bad(format!("{place}: there is no device {name}")),
        }
    }

    fn device(&self, entry: &DeviceEntry) -> Result<DeviceSettings, BadSettings> {
        let name = &entry.name;
        let max_age = match entry.silent_after_minutes {
            Some(minutes) => Some(minutes_between(name, minutes, 1, 24 * 60)?),
            None => None,
        };
        let role = match (entry.kind, &entry.door, max_age) {
            (KindEntry::Fan, None, None) => Role::Ordinary(Kind::Fan),
            (KindEntry::Light, None, None) => Role::Ordinary(Kind::Light),
            (KindEntry::Plug, None, None) => Role::Ordinary(Kind::Plug),
            (KindEntry::Door, None, Some(max_age)) => Role::Door { max_age },
            (KindEntry::Lock, Some(door), Some(max_age)) => {
                let sensor = self.find(door, KindEntry::Door, name)?;
                let door_max_age = sensor.silent_after_minutes.map_or(Duration::ZERO, minutes);
                let rule = self.auto_lock.iter().find(|rule| rule.lock == *name);
                let delay = match rule {
                    Some(rule) => Some(minutes_between("auto_lock", rule.delay_minutes, 1, 240)?),
                    None => None,
                };
                Role::Lock {
                    door: door.as_str().into(),
                    limits: Limits {
                        delay,
                        door_max_age,
                        bolt_max_age: max_age,
                        confirm_within: CONFIRM_WITHIN,
                        tries: TRIES,
                    },
                }
            }
            (KindEntry::Lock, ..) => {
                return bad(format!(
                    "{name}: a lock needs `door` and `silent_after_minutes`"
                ));
            }
            (KindEntry::Door, ..) => {
                return bad(format!(
                    "{name}: a door needs `silent_after_minutes` and no `door`"
                ));
            }
            _ => {
                return bad(format!(
                    "{name}: only doors and locks have `door` or `silent_after_minutes`"
                ));
            }
        };
        Ok(DeviceSettings {
            name: name.as_str().into(),
            role,
        })
    }

    fn apple(
        &self,
        devices: &[DeviceSettings],
        callers: &[Known],
    ) -> Result<Option<Apple>, BadSettings> {
        let ids = self.devices.iter().zip(devices);
        let shown: Vec<_> = ids
            .filter_map(|(entry, device)| {
                Some((entry.homekit_id?, device.name.clone(), device.role.kind()))
            })
            .collect();
        let Some(entry) = &self.homekit else {
            return if shown.is_empty() {
                Ok(None)
            } else {
                bad("a device has a `homekit_id`, and there is no [homekit]")
            };
        };
        if shown.is_empty() {
            return bad("homekit: no device has a `homekit_id`");
        }
        // docs/homekit.md says what the others still need.
        let ready = |kind| match kind {
            Kind::Fan | Kind::Light | Kind::Plug => true,
            Kind::Door | Kind::Lock => false,
        };
        let not_ready = shown.iter().find(|(_, _, kind)| !ready(*kind));
        entry.check_reach(not_ready.map(|(_, name, _)| &**name))?;
        let caller = callers
            .iter()
            .find(|known| **known.caller.name() == *entry.caller);
        let Some(caller) = caller else {
            return bad(format!("homekit: there is no caller {}", entry.caller));
        };
        let mut seen = HashSet::new();
        for (id, name, kind) in &shown {
            // 1 is the bridge itself.
            if *id < 2 || !seen.insert(id) {
                return bad(format!("{name}: `homekit_id` is 2 or more, and used once"));
            }
            if !caller.caller.sees(*kind) {
                return bad(format!("homekit: {} may not see {name}", entry.caller));
            }
        }
        Ok(Some(Apple {
            caller: entry.caller.clone(),
            name: entry.name.clone(),
            listen: entry.listen,
            announce_on: entry.announce_on.clone(),
            state_file: entry.state_file.clone(),
            setup_code_file: entry.setup_code_file.clone(),
            shown,
        }))
    }

    fn morning_fans(&self) -> Result<Option<MorningFans>, BadSettings> {
        let Some(rule) = &self.morning_fans else {
            return Ok(None);
        };
        let Some(at) = second_of_day(&rule.at) else {
            return bad("morning_fans: `at` is a time such as \"10:30\"");
        };
        if rule.fans.is_empty() {
            return bad("morning_fans: no fans");
        }
        unique("morning_fans fan", &rule.fans)?;
        for fan in &rule.fans {
            self.find(fan, KindEntry::Fan, "morning_fans")?;
        }
        let fans = rule.fans.iter().map(|fan| Arc::from(fan.as_str()));
        Ok(Some(MorningFans::new(at, fans)))
    }
}

fn callers(entries: &[CallerEntry]) -> Result<Vec<Known>, BadSettings> {
    let mut known: Vec<Known> = Vec::new();
    for entry in entries {
        let name = &entry.name;
        let may: Vec<Permission> = entry.may.iter().map(|&may| may.into()).collect();
        let caller = Caller::new(name, &may);
        if caller.may(Permission::Unlock) && !caller.may(Permission::Lock) {
            return bad(format!("caller {name}: `unlock` needs `lock` too"));
        }
        let key = match &entry.key_hash {
            None => None,
            Some(hex) => match KeyHash::parse(hex) {
                Some(hash) => Some(hash),
                None => return bad(format!("caller {name}: `key_hash` is not from new-key")),
            },
        };
        if key.is_some() && known.iter().any(|other| other.key == key) {
            return bad(format!("caller {name}: somebody else has this key"));
        }
        known.push(Known {
            caller: Arc::new(caller),
            key,
        });
    }
    Ok(known)
}

/// Names go into addresses and logs, so they are simple, and each is used once.
fn unique<'a>(what: &str, names: impl IntoIterator<Item = &'a String>) -> Result<(), BadSettings> {
    let mut seen = HashSet::new();
    for name in names {
        let simple = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.len() > 40 || !name.chars().all(simple) {
            return bad(format!(
                "{what} {name:?}: a name is 1 to 40 lower-case letters, digits and dashes"
            ));
        }
        if !seen.insert(name) {
            return bad(format!("{what} {name}: there are two"));
        }
    }
    Ok(())
}

const fn minutes(minutes: u64) -> Duration {
    Duration::from_secs(minutes.saturating_mul(60))
}

fn minutes_between(place: &str, value: u64, min: u64, max: u64) -> Result<Duration, BadSettings> {
    if (min..=max).contains(&value) {
        Ok(minutes(value))
    } else {
        bad(format!(
            "{place}: {value} minutes isn't between {min} and {max}"
        ))
    }
}

/// Reads "10:30".
fn second_of_day(text: &str) -> Option<u32> {
    let (hour, minute) = text.split_once(':')?;
    let digits = |part: &str| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return None;
    }
    let (hour, minute): (u32, u32) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 3600 + minute * 60)
}
