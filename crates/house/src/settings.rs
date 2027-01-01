//! The settings file. Everything is checked at the start, and one mistake refuses the file:
//! a service that guesses what was meant is worse than one that doesn't start.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rules::access::Devices;
use rules::heats_again::{self, HeatsAgain};
use rules::lock::Limits;
use rules::on_too_long::OnTooLong;
use rules::passes::Purpose;
use rules::pins::MOST_SCREENS;
use rules::timed::{Days, Timed, WINDOW_SECONDS, Weekday};
use rules::{Caller, Kind, Permission};
use serde::Deserialize;

use crate::keys::KeyHash;
use crate::outside::Address;
use crate::pins;

/// An order that the lock, the garage door or the alarm doesn't confirm in this time is over.
pub(crate) const CONFIRM_WITHIN: Duration = Duration::from_secs(20);
/// Auto-lock stops after this many orders in a row that didn't lock.
const TRIES: u8 = 3;
/// Somebody hears of it when the door wasn't known to be locked for auto-lock's delay and this many
/// minutes, unless the settings say otherwise. Long enough for most of what people do at an open door.
const ALERT_AFTER_MINUTES: u64 = 120;
/// The least of that. After auto-lock's delay, this is enough for all its tries.
const ALERT_AFTER_AT_LEAST: u64 = 10;
/// The most, together with the time that a silent lock or door sensor is still believed. So no whole
/// night goes by without it, whatever is wrong.
const ALERT_AFTER_AT_MOST: u64 = 12 * 60;
/// That time only starts over when the door is known to be locked for this long.
const BELIEVE_AFTER: Duration = Duration::from_secs(60);
/// A fan, a light or a plug that said nothing for this long is unknown, unless the settings say
/// otherwise. A Bond is asked every 10 seconds, and a device on a radio every minute.
const SILENT_AFTER: Duration = Duration::from_secs(5 * 60);
/// More than any plug can take. A meter that says more is wrong.
pub(crate) const MAX_WATTS: u32 = 20_000;
/// Longer than any name that somebody gives a device.
const MAX_TOPIC: usize = 200;

pub struct Settings {
    pub listen: SocketAddr,
    pub(crate) devices: Vec<DeviceSettings>,
    pub(crate) bonds: Vec<Bond>,
    /// The devices on a radio.
    pub(crate) mqtt: Option<Mqtt>,
    /// The lights and plugs on Z-Wave behind the program `zwave-lights`.
    pub(crate) zwave_lights: Option<ZWaveLights>,
    pub(crate) callers: Vec<Known>,
    /// The rules at a set time, each with its name.
    pub(crate) timed: Vec<(Arc<str>, Timed)>,
    /// The rules for plugs that heat again, each with its name.
    pub(crate) heats_again: Vec<(Arc<str>, HeatsAgain)>,
    /// The rules for what has been on for too long, each with its name.
    pub(crate) on_too_long: Vec<(Arc<str>, OnTooLong)>,
    /// The time zone that the rules at a set time mean.
    pub(crate) zone: TimeZone,
    /// Until this file is there, the computer's clock can be wrong, and they don't run.
    pub(crate) clock_is_set_file: Option<PathBuf>,
    /// Shows the house in Apple Home. See [`crate::apple`].
    pub apple: Option<Apple>,
    /// Without this, warnings only reach the log, and only a pretend lock may be in the house.
    pub warnings: Option<Warnings>,
    /// A fan, a light or a plug that hasn't been known for so long is a warning.
    pub(crate) gone_after_hours: Option<u64>,
    /// Tells a screen-time app whether a TV is on. See [`crate::screen_time`].
    pub(crate) screen_time: Option<ScreenTime>,
    /// The files for parents' PINs. See [`crate::pins`].
    pub(crate) pins: Option<PinFiles>,
}

/// Parents' PINs, and the secret that goes into each hash. Apart, so that nobody gets both from one copy.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinFiles {
    pub file: PathBuf,
    pub secret_file: PathBuf,
}

/// Where warnings go. See [`crate::warnings`].
pub struct Warnings {
    /// A message service that passes texts on to a phone.
    pub(crate) send_to: Address,
    pub(crate) key_file: PathBuf,
    /// Holds the address that wants to hear regularly that the house still runs.
    pub(crate) still_here_file: PathBuf,
}

/// The screen-time app, and the TVs that it wants to hear about.
///
/// They aren't devices: no caller can see them or knows that they are there.
pub(crate) struct ScreenTime {
    pub send_to: Address,
    pub key_file: PathBuf,
    pub tvs: Vec<Tv>,
}

pub(crate) struct Tv {
    pub name: Arc<str>,
    /// What the app calls it.
    pub id: String,
    pub source: TvSource,
}

pub(crate) enum TvSource {
    Pretend(PathBuf),
    Google(IpAddr),
    Apple { address: IpAddr, keys_file: PathBuf },
}

/// How to show the house in Apple Home.
pub struct Apple {
    pub(crate) caller: String,
    pub(crate) name: String,
    pub(crate) listen: SocketAddr,
    /// The network interface to announce the bridge on. Without one, only this computer can use it.
    pub(crate) announce_on: Option<String>,
    /// There is a home hub, so somebody hears of it when none gets in.
    pub(crate) home_hub: bool,
    pub(crate) state_file: PathBuf,
    pub(crate) setup_code_file: PathBuf,
    /// The devices with a `homekit_id`.
    pub(crate) shown: Vec<Shown>,
}

/// A device in Apple Home.
pub(crate) struct Shown {
    pub id: u64,
    pub name: Arc<str>,
    pub kind: Kind,
    pub dimmable: bool,
    pub model: &'static str,
}

/// A Bond that runs a fan, its light or both, over its Local API.
pub(crate) struct Bond {
    pub name: Arc<str>,
    /// Requests go here over TCP, and it pushes over UDP.
    pub http: SocketAddrV4,
    pub push: SocketAddrV4,
    /// What the Bond calls the fan: hexadecimal digits, as they are in the settings.
    pub device: String,
    pub token_file: PathBuf,
    pub fan: Option<Arc<str>>,
    pub light: Option<Arc<str>>,
}

/// The MQTT broker through which Zigbee2MQTT and Z-Wave JS UI talk, and what they run. See
/// [`crate::radio`].
pub(crate) struct Mqtt {
    pub address: SocketAddrV4,
    pub user: String,
    pub password_file: PathBuf,
    /// What every topic of Zigbee2MQTT starts with.
    pub zigbee2mqtt: Option<String>,
    pub zwave: Option<ZWave>,
    pub devices: Vec<OnRadio>,
}

/// Z-Wave JS UI, as its own MQTT settings have it.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ZWave {
    /// What all its topics start with.
    pub prefix: String,
    pub name: String,
}

/// The program `zwave-lights`, and what it runs. See [`crate::zwave_lights`].
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ZWaveLights {
    /// Where we listen for it.
    pub listen: SocketAddr,
    /// The network interface that it calls on, such as `eth0`, when nobody else may even knock.
    pub only_on: Option<String>,
    /// Our certificate and key for it. `zwave-lights new-keys` makes this file.
    pub keys_file: PathBuf,
    pub devices: Vec<String>,
}

/// Which program runs a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Speech {
    /// Zigbee2MQTT.
    Zigbee,
    /// Z-Wave JS UI.
    ZWave,
}

pub(crate) struct OnRadio {
    pub name: Arc<str>,
    pub speech: Speech,
    pub unit: Option<Unit>,
    /// What Zigbee2MQTT calls it. On Z-Wave the name of the device and of its value, such as
    /// `lantern-fish/level`.
    pub topic: String,
    /// When it said nothing for this long, it is unknown.
    pub max_age: Duration,
    /// Its watts matter to a rule.
    pub measured: bool,
}

/// The unit in a thermometer's radio messages.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Unit {
    Celsius,
    Fahrenheit,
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
    pub label: Arc<str>,
    pub room: Option<Arc<str>>,
    pub role: Role,
    /// `false`: a light that can't dim.
    pub dimmable: bool,
}

pub(crate) enum Role {
    /// A fan, light, plug, leak sensor or thermometer.
    Ordinary {
        kind: Kind,
        max_age: Duration,
    },
    Door {
        max_age: Duration,
    },
    Lock {
        door: Arc<str>,
        limits: Limits,
    },
    /// A garage door or an alarm.
    Goal {
        kind: Kind,
        max_age: Duration,
    },
}

impl Role {
    pub const fn kind(&self) -> Kind {
        match self {
            Self::Ordinary { kind, .. } | Self::Goal { kind, .. } => *kind,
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
pub struct BadSettings(pub(crate) String);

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
    #[serde(default)]
    bonds: Vec<BondEntry>,
    mqtt: Option<MqttEntry>,
    zwave_lights: Option<ZWaveLights>,
    time_zone: Option<String>,
    clock_is_set_file: Option<PathBuf>,
    #[serde(default)]
    timed: Vec<TimedEntry>,
    #[serde(default)]
    heats_again: Vec<HeatsAgainEntry>,
    #[serde(default)]
    on_too_long: Vec<OnTooLongEntry>,
    #[serde(default)]
    auto_lock: Vec<AutoLockEntry>,
    #[serde(default)]
    callers: Vec<CallerEntry>,
    homekit: Option<HomekitEntry>,
    warnings: Option<WarningsEntry>,
    screen_time: Option<ScreenTimeEntry>,
    pins: Option<PinFiles>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenTimeEntry {
    send_to: String,
    key_file: PathBuf,
    #[serde(default)]
    tvs: Vec<TvEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TvEntry {
    name: String,
    id: String,
    pretend_file: Option<PathBuf>,
    google_tv: Option<IpAddr>,
    apple_tv: Option<IpAddr>,
    keys_file: Option<PathBuf>,
}

impl TvEntry {
    fn source(&self, addresses: &mut HashSet<IpAddr>) -> Result<TvSource, BadSettings> {
        let name = &self.name;
        let mut check = |ip: IpAddr| {
            let ip = ip.to_canonical();
            if ip.is_unspecified() || ip.is_multicast() || ip == Ipv4Addr::BROADCAST {
                return bad(format!("tv {name}: use the IP address of one TV"));
            }
            if !addresses.insert(ip) {
                return bad(format!("tv {name}: another TV has this address"));
            }
            Ok(ip)
        };
        match (
            &self.pretend_file,
            self.google_tv,
            self.apple_tv,
            &self.keys_file,
        ) {
            (Some(file), None, None, None) => Ok(TvSource::Pretend(file.clone())),
            (None, Some(ip), None, None) => Ok(TvSource::Google(check(ip)?)),
            (None, None, Some(ip), Some(file)) => Ok(TvSource::Apple {
                address: check(ip)?,
                keys_file: file.clone(),
            }),
            _ => bad(format!(
                "tv {name}: choose one of `pretend_file`, `google_tv` or `apple_tv` with `keys_file`"
            )),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WarningsEntry {
    send_to: String,
    key_file: PathBuf,
    still_here_file: PathBuf,
    gone_after_hours: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceEntry {
    name: String,
    label: Option<String>,
    room: Option<String>,
    kind: KindEntry,
    door: Option<String>,
    silent_after_minutes: Option<u64>,
    alert_after_minutes: Option<u64>,
    #[serde(default)]
    pretend: bool,
    homekit_id: Option<u64>,
    dimmable: Option<bool>,
    #[serde(default)]
    has_meter: bool,
    zigbee: Option<String>,
    zwave: Option<String>,
    unit: Option<Unit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MqttEntry {
    address: String,
    user: String,
    password_file: PathBuf,
    zigbee2mqtt: Option<String>,
    zwave: Option<ZWave>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BondEntry {
    name: String,
    address: String,
    device: String,
    token_file: PathBuf,
    fan: Option<String>,
    light: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum KindEntry {
    Fan,
    Light,
    Plug,
    Door,
    Leak,
    Temperature,
    Lock,
    Garage,
    Alarm,
}

impl From<KindEntry> for Kind {
    fn from(entry: KindEntry) -> Self {
        match entry {
            KindEntry::Fan => Self::Fan,
            KindEntry::Light => Self::Light,
            KindEntry::Plug => Self::Plug,
            KindEntry::Door => Self::Door,
            KindEntry::Leak => Self::Leak,
            KindEntry::Temperature => Self::Temperature,
            KindEntry::Lock => Self::Lock,
            KindEntry::Garage => Self::Garage,
            KindEntry::Alarm => Self::Alarm,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HomekitEntry {
    caller: String,
    name: String,
    listen: SocketAddr,
    announce_on: Option<String>,
    #[serde(default)]
    home_hub: bool,
    state_file: PathBuf,
    setup_code_file: PathBuf,
}

impl MqttEntry {
    /// Each program that runs a device has to be named, and no other.
    fn check_programs(&self, devices: &[OnRadio]) -> Result<(), BadSettings> {
        for (speech, setting, is_there) in [
            (Speech::Zigbee, "zigbee", self.zigbee2mqtt.is_some()),
            (Speech::ZWave, "zwave", self.zwave.is_some()),
        ] {
            if is_there != devices.iter().any(|device| device.speech == speech) {
                return bad(format!(
                    "mqtt: devices with `{setting}` and the program that runs them belong together"
                ));
            }
        }
        if (self.zigbee2mqtt.as_ref()).is_some_and(|base| !is_plain_topic(base)) {
            return bad(
                "mqtt: `zigbee2mqtt` is the `base_topic` of Zigbee2MQTT, such as \"zigbee2mqtt\"",
            );
        }
        let Some(ZWave { prefix, name }) = &self.zwave else {
            return Ok(());
        };
        // Z-Wave JS UI leaves everything else out of its name.
        let plain = |letter: char| letter.is_ascii_alphanumeric() || ['-', '_'].contains(&letter);
        let is_name = (1..=MAX_TOPIC).contains(&name.len()) && name.chars().all(plain);
        if !is_plain_topic(prefix) || !is_name {
            return bad(
                "mqtt: `zwave` has the `prefix` and the `name` from the MQTT settings of Z-Wave JS UI",
            );
        }
        // One program must not get the orders for the other.
        let within = |one: &str, other: &str| format!("{one}/").starts_with(&format!("{other}/"));
        let base = self.zigbee2mqtt.as_ref();
        if base.is_some_and(|base| within(base, prefix) || within(prefix, base)) {
            return bad("mqtt: Zigbee2MQTT and Z-Wave JS UI need topics that start differently");
        }
        Ok(())
    }
}

impl HomekitEntry {
    /// Who can reach the bridge is a choice, never an accident: other computers only when the
    /// settings name the network, and then only for lights and fans. That the network really has
    /// this address is checked at the start.
    fn check_reach(&self, not_ready: Option<&str>) -> Result<(), BadSettings> {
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
        not_ready.map_or(Ok(()), |name| {
            bad(format!(
                "homekit: {name}: only lights and fans on a network yet, see docs/homekit.md"
            ))
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TimedEntry {
    name: String,
    at: String,
    days: Option<Vec<DayEntry>>,
    turn: TurnEntry,
    devices: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeatsAgainEntry {
    name: String,
    plug: String,
    watts: u32,
    seconds: u64,
    after_minutes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnTooLongEntry {
    name: String,
    device: String,
    after_minutes: u64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TurnEntry {
    On,
    Off,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum DayEntry {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl From<DayEntry> for Weekday {
    fn from(entry: DayEntry) -> Self {
        match entry {
            DayEntry::Mon => Self::Monday,
            DayEntry::Tue => Self::Tuesday,
            DayEntry::Wed => Self::Wednesday,
            DayEntry::Thu => Self::Thursday,
            DayEntry::Fri => Self::Friday,
            DayEntry::Sat => Self::Saturday,
            DayEntry::Sun => Self::Sunday,
        }
    }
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
    devices: Option<DeviceList>,
    #[serde(default)]
    may: Vec<PermissionEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DeviceList {
    Word(String),
    Names(Vec<String>),
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PermissionEntry {
    Read,
    Control,
    SeeLock,
    Lock,
    Unlock,
    UnlockWithPin,
    SeeGarage,
    OpenGarageWithPin,
    SeeAlarm,
    SetAlarm,
    CamerasWithPin,
    WallWithPin,
    FamilyWithPin,
    CheckPasses,
    Pretend,
}

impl From<PermissionEntry> for Permission {
    fn from(entry: PermissionEntry) -> Self {
        match entry {
            PermissionEntry::Read => Self::Read,
            PermissionEntry::Control => Self::Control,
            PermissionEntry::SeeLock => Self::SeeLock,
            PermissionEntry::Lock => Self::Lock,
            PermissionEntry::Unlock => Self::Unlock,
            PermissionEntry::UnlockWithPin => Self::UnlockWithPin,
            PermissionEntry::SeeGarage => Self::SeeGarage,
            PermissionEntry::OpenGarageWithPin => Self::OpenGarageWithPin,
            PermissionEntry::SeeAlarm => Self::SeeAlarm,
            PermissionEntry::SetAlarm => Self::SetAlarm,
            PermissionEntry::CamerasWithPin => Self::PassWithPin(Purpose::Cameras),
            PermissionEntry::WallWithPin => Self::PassWithPin(Purpose::Wall),
            PermissionEntry::FamilyWithPin => Self::PassWithPin(Purpose::Family),
            PermissionEntry::CheckPasses => Self::CheckPasses,
            PermissionEntry::Pretend => Self::Pretend,
        }
    }
}

impl Settings {
    /// Reads and checks a settings file. The other files it names count from its own folder, not from
    /// wherever the service was started: elsewhere, a second bridge could come up unnoticed.
    ///
    /// # Errors
    /// When it can't be read, and for the same reasons as [`Self::parse`].
    pub fn read(path: &Path) -> Result<Self, BadSettings> {
        let text = fs::read_to_string(path).map_err(|error| BadSettings(error.to_string()))?;
        let mut settings = Self::parse(&text)?;
        let folder = path.parent().unwrap_or(Path::new(""));
        let tokens = settings.bonds.iter_mut().map(|bond| &mut bond.token_file);
        let apple = settings.apple.iter_mut();
        let apple = apple.flat_map(|apple| [&mut apple.state_file, &mut apple.setup_code_file]);
        let warnings = settings.warnings.iter_mut();
        let warnings = warnings.flat_map(|it| [&mut it.key_file, &mut it.still_here_file]);
        let mqtt = settings.mqtt.iter_mut().map(|it| &mut it.password_file);
        let mqtt = mqtt.chain(settings.zwave_lights.iter_mut().map(|it| &mut it.keys_file));
        let clock = settings.clock_is_set_file.iter_mut();
        let screen_time = settings.screen_time.iter_mut().flat_map(|it| {
            let tvs = it.tvs.iter_mut().filter_map(|tv| match &mut tv.source {
                TvSource::Pretend(file)
                | TvSource::Apple {
                    keys_file: file, ..
                } => Some(file),
                TvSource::Google(_) => None,
            });
            tvs.chain([&mut it.key_file])
        });
        let files = tokens.chain(apple).chain(warnings).chain(screen_time);
        let pins = settings.pins.iter_mut();
        let pins = pins.flat_map(|pins| [&mut pins.file, &mut pins.secret_file]);
        let mut named = vec![path.to_owned()];
        for file in files.chain(mqtt).chain(clock).chain(pins) {
            // The service makes such files itself, and removes them again.
            if file.as_os_str().as_encoded_bytes().ends_with(b".new") {
                let file = file.display();
                return bad(format!("{file}: no name here may end in `.new`"));
            }
            *file = folder.join(&*file);
            named.push(file.clone());
        }
        if let Some(apple) = &settings.apple {
            // It makes this one itself.
            named.push(pins::beside(&apple.state_file, ".lock"));
        }
        if let Some(pins) = &settings.pins {
            let written = pins::written(&pins.file);
            // Once is the file itself.
            if named.iter().filter(|file| written.contains(file)).count() > 1 {
                return bad("pins: `file` needs a name that nothing else here has");
            }
        }
        Ok(settings)
    }

    /// Checks the text of a settings file.
    ///
    /// # Errors
    /// For anything that is unknown, missing, double or makes no sense.
    pub fn parse(text: &str) -> Result<Self, BadSettings> {
        let file: File = toml::from_str(text).map_err(|error| {
            // Not the error's own text: it quotes the line, and there could be a key in it.
            let before = error.span().and_then(|span| text.get(..span.start));
            let line = before.map_or(0, |before| before.matches('\n').count() + 1);
            // And when a value is of the wrong type, its message quotes that.
            let message = error.message();
            let expected = message.rsplit_once(", expected ");
            BadSettings(match expected.filter(|_| message.starts_with("invalid ")) {
                Some((_, expected)) => format!("line {line}: this should be {expected}"),
                None => format!("line {line}: {message}"),
            })
        })?;
        if !file.listen.ip().is_loopback() {
            return bad("listen: only an address of this computer, such as 127.0.0.1");
        }
        unique("device", file.devices.iter().map(|device| &device.name))?;
        unique("bond", file.bonds.iter().map(|bond| &bond.name))?;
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
        let callers = callers(&file)?;
        let zone = file.zone()?;
        Ok(Self {
            listen: file.listen,
            bonds: file.bonds()?,
            mqtt: file.mqtt(&devices)?,
            zwave_lights: file.zwave_lights()?,
            timed: file.timed(&zone)?,
            heats_again: file.heats_again(&devices)?,
            on_too_long: file.on_too_long()?,
            zone,
            clock_is_set_file: file.clock_is_set_file.clone(),
            apple: file.apple(&devices, &callers)?,
            warnings: file.warnings()?,
            gone_after_hours: file.warnings.as_ref().and_then(|it| it.gone_after_hours),
            screen_time: file.screen_time()?,
            pins: file.pins(&callers)?,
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
        for (field, text) in [("label", &entry.label), ("room", &entry.room)] {
            let Some(text) = text else { continue };
            if text.trim().is_empty()
                || text.chars().count() > 64
                || text
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return bad(format!(
                    "{name}: `{field}` is one line of 1 to 64 characters"
                ));
            }
        }
        if entry.kind == KindEntry::Temperature && entry.homekit_id.is_some() {
            return bad(format!(
                "{name}: thermometers aren't in Apple Home yet. Remove `homekit_id`"
            ));
        }
        let is_goal = matches!(entry.kind, KindEntry::Garage | KindEntry::Alarm);
        if is_goal && entry.homekit_id.is_some() {
            return bad(format!(
                "{name}: garage doors and alarms aren't in Apple Home. Remove `homekit_id`"
            ));
        }
        if is_goal && !entry.pretend {
            return bad(format!(
                "{name}: there is no driver for a real garage door or a real alarm yet. Only a pretend one with \
                 `pretend = true` works"
            ));
        }
        let thermometer = entry.kind == KindEntry::Temperature
            && (entry.zigbee.is_some() || entry.zwave.is_some());
        if thermometer && entry.unit.is_none() {
            return bad(format!(
                "{name}: set `unit` to \"celsius\" or \"fahrenheit\" to match the radio"
            ));
        }
        if !thermometer && entry.unit.is_some() {
            return bad(format!(
                "{name}: only a thermometer on a radio takes `unit`"
            ));
        }
        let max_age = match entry.silent_after_minutes {
            Some(minutes) => Some(minutes_between(name, minutes, 1, 24 * 60)?),
            None => None,
        };
        let role = match (entry.kind, &entry.door, max_age) {
            (KindEntry::Fan, None, max_age) => ordinary(Kind::Fan, max_age),
            (KindEntry::Light, None, max_age) => ordinary(Kind::Light, max_age),
            (KindEntry::Plug, None, max_age) => ordinary(Kind::Plug, max_age),
            (KindEntry::Door, None, Some(max_age)) => Role::Door { max_age },
            // No usual value: some speak every few minutes and some once a day.
            (KindEntry::Leak, None, max_age @ Some(_)) => ordinary(Kind::Leak, max_age),
            (KindEntry::Temperature, None, Some(age)) => ordinary(Kind::Temperature, Some(age)),
            (KindEntry::Temperature, None, None) => {
                return bad(format!(
                    "{name}: a thermometer needs `silent_after_minutes`"
                ));
            }
            // No usual value either: until then it would be "closed" or "off" without anybody knowing.
            (KindEntry::Garage | KindEntry::Alarm, None, Some(max_age)) => Role::Goal {
                kind: entry.kind.into(),
                max_age,
            },
            (KindEntry::Garage | KindEntry::Alarm, None, None) => {
                return bad(format!(
                    "{name}: a garage door or an alarm needs `silent_after_minutes`"
                ));
            }
            (KindEntry::Lock, Some(door), Some(max_age)) => {
                let sensor = self.find(door, KindEntry::Door, name)?;
                let has_it = |other: &&DeviceEntry| other.door.as_ref() == Some(door);
                if self.devices.iter().filter(has_it).count() > 1 {
                    return bad(format!(
                        "{name}: another lock has {door} too. Each lock needs a door sensor of its own"
                    ));
                }
                let door_max_age = sensor.silent_after_minutes.map_or(Duration::ZERO, minutes);
                let rule = self.auto_lock.iter().find(|rule| rule.lock == *name);
                let delay = match rule {
                    Some(rule) => Some(minutes_between("auto_lock", rule.delay_minutes, 1, 240)?),
                    None => None,
                };
                if !entry.pretend {
                    let why = match self.warnings {
                        None => "a lock needs [warnings], or nobody hears that it isn't locked",
                        Some(_) => "there is no driver for a real lock yet",
                    };
                    return bad(format!(
                        "{name}: {why}. Only a pretend one with `pretend = true` works"
                    ));
                }
                let delay_minutes = rule.map_or(0, |rule| rule.delay_minutes);
                let too_long = minutes_between(
                    &format!("{name}: alert_after_minutes"),
                    entry
                        .alert_after_minutes
                        .unwrap_or(delay_minutes + ALERT_AFTER_MINUTES),
                    delay_minutes + ALERT_AFTER_AT_LEAST,
                    ALERT_AFTER_AT_MOST,
                )?;
                if too_long + max_age.max(door_max_age) > minutes(ALERT_AFTER_AT_MOST) {
                    return bad(format!(
                        "{name}: `alert_after_minutes` and the longer `silent_after_minutes` of the \
                         lock and {door} may only be {ALERT_AFTER_AT_MOST} minutes together"
                    ));
                }
                Role::Lock {
                    door: door.as_str().into(),
                    limits: Limits {
                        delay,
                        door_max_age,
                        bolt_max_age: max_age,
                        confirm_within: CONFIRM_WITHIN,
                        tries: TRIES,
                        too_long,
                        believe_after: BELIEVE_AFTER,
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
            (KindEntry::Leak, None, None) => {
                return bad(format!(
                    "{name}: a leak sensor needs `silent_after_minutes`"
                ));
            }
            _ => {
                return bad(format!("{name}: only a lock has `door`"));
            }
        };
        let is_lock = entry.kind == KindEntry::Lock;
        if !is_lock && entry.alert_after_minutes.is_some() {
            return bad(format!("{name}: only a lock has `alert_after_minutes`"));
        }
        if entry.pretend && !is_lock && !is_goal {
            return bad(format!(
                "{name}: only a lock, a garage door and an alarm say `pretend`"
            ));
        }
        if entry.dimmable.is_some() && entry.kind != KindEntry::Light {
            return bad(format!("{name}: only a light has `dimmable`"));
        }
        if entry.has_meter && (entry.kind != KindEntry::Plug || entry.zwave.is_some()) {
            return bad(format!(
                "{name}: only a plug has a meter, and not on Z-Wave yet"
            ));
        }
        Ok(DeviceSettings {
            name: name.as_str().into(),
            label: entry
                .label
                .clone()
                .unwrap_or_else(|| crate::apple::title(name))
                .into(),
            room: entry.room.as_deref().map(Arc::from),
            role,
            dimmable: entry.dimmable.unwrap_or(true),
        })
    }

    fn bonds(&self) -> Result<Vec<Bond>, BadSettings> {
        let (mut addresses, mut run) = (HashSet::new(), HashSet::new());
        let mut bonds = Vec::new();
        for entry in &self.bonds {
            let name = &entry.name;
            let Some((http, push)) = bond_address(&entry.address) else {
                return bad(format!(
                    "{name}: `address` is a home network's IPv4 address, such as \"192.0.2.10\""
                ));
            };
            if !addresses.insert(http) {
                return bad(format!("{name}: another Bond has this address"));
            }
            let device = &entry.device;
            let digits = device.bytes().all(|byte| byte.is_ascii_hexdigit());
            if !(1..=16).contains(&device.len()) || !digits {
                return bad(format!(
                    "{name}: `device` is the Bond's own ID for the fan, 1 to 16 hexadecimal digits"
                ));
            }
            if entry.fan.is_none() && entry.light.is_none() {
                return bad(format!("{name}: it needs a `fan`, a `light` or both"));
            }
            if let Some(fan) = &entry.fan {
                self.find(fan, KindEntry::Fan, name)?;
            }
            if let Some(light) = &entry.light
                && self.find(light, KindEntry::Light, name)?.dimmable.is_none()
            {
                // Apple Home has to know before the Bond can say so.
                return bad(format!("{light}: on a Bond, say whether it is `dimmable`"));
            }
            for device in entry.fan.iter().chain(&entry.light) {
                if !run.insert(device) {
                    return bad(format!("{device}: two Bonds run it"));
                }
            }
            bonds.push(Bond {
                name: name.as_str().into(),
                http,
                push,
                device: device.clone(),
                token_file: entry.token_file.clone(),
                fan: entry.fan.as_deref().map(Arc::from),
                light: entry.light.as_deref().map(Arc::from),
            });
        }
        Ok(bonds)
    }

    fn mqtt(&self, devices: &[DeviceSettings]) -> Result<Option<Mqtt>, BadSettings> {
        let mut seen = HashSet::new();
        let mut on_radio = Vec::new();
        for (entry, device) in self.devices.iter().zip(devices) {
            let name = &entry.name;
            let (speech, topic) = match (&entry.zigbee, &entry.zwave) {
                (None, None) => continue,
                (Some(topic), None) => (Speech::Zigbee, topic),
                (None, Some(topic)) => (Speech::ZWave, topic),
                _ => return bad(format!("{name}: either `zigbee` or `zwave`")),
            };
            let max_age = match (&device.role, entry.dimmable) {
                (
                    Role::Ordinary {
                        kind: Kind::Light, ..
                    },
                    None,
                ) => {
                    // Apple Home has to know before the light can say so.
                    return bad(format!("{name}: on a radio, say whether it is `dimmable`"));
                }
                (Role::Ordinary { kind, max_age }, _) if *kind != Kind::Fan => *max_age,
                (Role::Door { max_age }, _) => *max_age,
                _ => {
                    return bad(format!(
                        "{name}: only lights, plugs, doors, leak sensors and thermometers on a radio"
                    ));
                }
            };
            // What a lock needs to know about its door is more than a radio program says. See
            // docs/design.md, "What the lock still needs".
            let mut locks = self.devices.iter();
            if let Some(lock) = locks.find(|lock| lock.door.as_ref() == Some(name)) {
                let lock = &lock.name;
                return bad(format!(
                    "{name}: {lock} depends on it, so it can't be on a radio yet"
                ));
            }
            let mut bonds = self.bonds.iter().flat_map(|bond| [&bond.fan, &bond.light]);
            if bonds.any(|run| run.as_ref() == Some(name)) {
                return bad(format!("{name}: a Bond runs it"));
            }
            if speech == Speech::Zigbee && !is_plain_name(topic) {
                return bad(format!(
                    "{name}: `zigbee` is what Zigbee2MQTT calls the device, such as \"lantern-fish\""
                ));
            }
            if speech == Speech::ZWave && !is_zwave_value(topic) {
                return bad(format!(
                    "{name}: `zwave` is the name of the device and of its value in Z-Wave JS UI, such as \
                     \"lantern-fish/level\""
                ));
            }
            if !seen.insert((speech, topic)) {
                return bad(format!("{name}: another device has the same topic"));
            }
            on_radio.push(OnRadio {
                name: device.name.clone(),
                speech,
                unit: entry.unit,
                topic: topic.clone(),
                max_age,
                measured: self.heats_again.iter().any(|rule| rule.plug == *name),
            });
        }
        let Some(entry) = &self.mqtt else {
            return if on_radio.is_empty() {
                Ok(None)
            } else {
                bad("a device is on a radio, and there is no [mqtt]")
            };
        };
        if on_radio.is_empty() {
            return bad("mqtt: no device has `zigbee` or `zwave`");
        }
        entry.check_programs(&on_radio)?;
        let Some(address) = home_address(&entry.address, 1883) else {
            return bad("mqtt: `address` is a home network's IPv4 address, such as \"192.0.2.20\"");
        };
        if entry.user.is_empty() || entry.user.len() > MAX_TOPIC {
            return bad("mqtt: the broker needs a `user`");
        }
        Ok(Some(Mqtt {
            address,
            user: entry.user.clone(),
            password_file: entry.password_file.clone(),
            zigbee2mqtt: entry.zigbee2mqtt.clone(),
            zwave: entry.zwave.clone(),
            devices: on_radio,
        }))
    }

    fn zwave_lights(&self) -> Result<Option<ZWaveLights>, BadSettings> {
        let bonds = self.bonds.iter();
        let mut run: HashSet<_> = bonds
            .flat_map(|it| it.fan.iter().chain(&it.light))
            .collect();
        if let Some(it) = &self.zwave_lights {
            if it.only_on.is_none() && it.listen.ip().to_canonical().is_unspecified() {
                return bad("zwave_lights: `listen` is everywhere. Say one address, or `only_on`");
            }
            // Linux takes an empty name for every interface, also when only a 0 makes it empty, and cuts off a
            // long one.
            let wrong = |it: &String| !(1..16).contains(&it.len()) || it.contains('\0');
            if (it.only_on.as_ref()).is_some_and(|it| !cfg!(target_os = "linux") || wrong(it)) {
                return bad("zwave_lights: `only_on` is the name of an interface, on Linux only");
            }
        }
        for name in self.zwave_lights.iter().flat_map(|it| &it.devices) {
            let Some(entry) = self.devices.iter().find(|entry| entry.name == *name) else {
                return bad(format!("zwave_lights: there is no device {name}"));
            };
            if entry.zigbee.is_some() || entry.zwave.is_some() || !run.insert(name) {
                return bad(format!("{name}: something else runs it, too"));
            }
            match (entry.kind, entry.dimmable) {
                (KindEntry::Plug, _) if !entry.has_meter => {}
                // The program has to know it, too, and Apple Home before the light can say so.
                (KindEntry::Light, Some(_)) => {}
                _ => return bad(format!("{name}: only a light with `dimmable`, or a plug")),
            }
        }
        Ok(self.zwave_lights.clone())
    }

    fn apple(
        &self,
        devices: &[DeviceSettings],
        callers: &[Known],
    ) -> Result<Option<Apple>, BadSettings> {
        let ids = self.devices.iter().zip(devices);
        let shown: Vec<_> = ids
            .filter_map(|(entry, device)| {
                let mut run = self.bonds.iter().flat_map(|bond| [&bond.fan, &bond.light]);
                let on_bond = run.any(|run| run.as_ref() == Some(&entry.name));
                let on_zwave =
                    (self.zwave_lights.iter()).any(|it| it.devices.contains(&entry.name));
                Some(Shown {
                    id: entry.homekit_id?,
                    name: device.name.clone(),
                    kind: device.role.kind(),
                    dimmable: device.dimmable,
                    model: if on_bond {
                        "Bond"
                    } else if entry.zigbee.is_some() {
                        "Zigbee"
                    } else if entry.zwave.is_some() || on_zwave {
                        "Z-Wave"
                    } else {
                        "Pretend"
                    },
                })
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
            Kind::Fan | Kind::Light => true,
            Kind::Plug
            | Kind::Door
            | Kind::Leak
            | Kind::Temperature
            | Kind::Lock
            | Kind::Garage
            | Kind::Alarm => false,
        };
        let not_ready = shown.iter().find(|shown| !ready(shown.kind));
        entry.check_reach(not_ready.map(|shown| &*shown.name))?;
        let caller = callers
            .iter()
            .find(|known| **known.caller.name() == *entry.caller);
        let Some(caller) = caller else {
            return bad(format!("homekit: there is no caller {}", entry.caller));
        };
        let mut seen = HashSet::new();
        for Shown { id, name, kind, .. } in &shown {
            // 1 is the bridge itself.
            if *id < 2 || !seen.insert(id) {
                return bad(format!("{name}: `homekit_id` is 2 or more, and used once"));
            }
            if !caller.caller.sees_device(name, *kind) {
                return bad(format!("homekit: {} may not see {name}", entry.caller));
            }
        }
        Ok(Some(Apple {
            caller: entry.caller.clone(),
            name: entry.name.clone(),
            listen: entry.listen,
            announce_on: entry.announce_on.clone(),
            home_hub: entry.home_hub,
            state_file: entry.state_file.clone(),
            setup_code_file: entry.setup_code_file.clone(),
            shown,
        }))
    }

    fn pins(&self, callers: &[Known]) -> Result<Option<PinFiles>, BadSettings> {
        let screens = callers.iter().filter(|known| known.caller.takes_pins());
        if screens.count() > MOST_SCREENS {
            return bad(format!(
                "callers: only {MOST_SCREENS} may have rights with a PIN"
            ));
        }
        for Known { caller, key } in callers {
            if !caller.takes_pins() && !caller.may(Permission::CheckPasses) {
                continue;
            }
            let name = caller.name();
            if self.pins.is_none() {
                return bad(format!("caller {name}: PINs and passes need [pins]"));
            }
            if key.is_none() {
                return bad(format!(
                    "caller {name}: PINs and passes are only for the API, so it needs a `key_hash`"
                ));
            }
        }
        Ok(self.pins.clone())
    }

    fn warnings(&self) -> Result<Option<Warnings>, BadSettings> {
        let Some(entry) = &self.warnings else {
            return Ok(None);
        };
        let Some(send_to) = Address::parse(&entry.send_to) else {
            return bad(
                "warnings: `send_to` is an address such as \"https://phone.example/tide-cottage\". \
                 Only on this computer may it start with http://",
            );
        };
        if let Some(hours) = entry.gone_after_hours
            && !(1..=168).contains(&hours)
        {
            return bad(format!(
                "warnings: `gone_after_hours` is {hours}, and not between 1 and 168"
            ));
        }
        Ok(Some(Warnings {
            send_to,
            key_file: entry.key_file.clone(),
            still_here_file: entry.still_here_file.clone(),
        }))
    }

    fn screen_time(&self) -> Result<Option<ScreenTime>, BadSettings> {
        let Some(entry) = &self.screen_time else {
            return Ok(None);
        };
        let Some(send_to) = Address::parse(&entry.send_to) else {
            return bad(
                "screen_time: `send_to` is an address such as \"https://app.example/tv\". Only on \
                 this computer may it start with http://",
            );
        };
        if entry.tvs.is_empty() {
            return bad("screen_time: there is no TV in it");
        }
        unique("tv", entry.tvs.iter().map(|tv| &tv.name))?;
        let mut ids = HashSet::new();
        let mut addresses = HashSet::new();
        let mut tvs = Vec::new();
        for tv in &entry.tvs {
            let TvEntry { name, id, .. } = tv;
            if id.trim().is_empty() || id.len() > MAX_TOPIC || id.contains(char::is_control) {
                return bad(format!("tv {name}: `id` is what the app calls the TV"));
            }
            // Each has a line of its own to the app, so an old "on" of one could pass the other's "off".
            if !ids.insert(id) {
                return bad(format!("tv {name}: another TV has this `id`"));
            }
            tvs.push(Tv {
                name: name.as_str().into(),
                id: id.clone(),
                source: tv.source(&mut addresses)?,
            });
        }
        Ok(Some(ScreenTime {
            send_to,
            key_file: entry.key_file.clone(),
            tvs,
        }))
    }

    /// Said here, not taken from the computer: one that was never told would quietly use UTC.
    fn zone(&self) -> Result<TimeZone, BadSettings> {
        match &self.time_zone {
            Some(name) => match TimeZone::get(name) {
                Ok(zone) => Ok(zone),
                Err(_) => bad("`time_zone` is a name such as \"Atlantic/Azores\""),
            },
            None if self.timed.is_empty() => Ok(TimeZone::UTC),
            None => bad("[[timed]] needs `time_zone`, at the top of the file"),
        }
    }

    fn timed(&self, zone: &TimeZone) -> Result<Vec<(Arc<str>, Timed)>, BadSettings> {
        let names = self.timed.iter().map(|entry| &entry.name);
        let names = names.chain(self.heats_again.iter().map(|entry| &entry.name));
        unique(
            "rule",
            names.chain(self.on_too_long.iter().map(|entry| &entry.name)),
        )?;
        let mut rules: Vec<_> = (self.timed.iter())
            .map(|entry| Ok((entry.name.as_str().into(), self.timed_rule(entry)?)))
            .collect::<Result<_, _>>()?;
        let mut heaters = Vec::new();
        for device in &self.devices {
            let name = &device.name;
            let its: Vec<_> = (self.timed.iter().zip(&rules))
                .filter(|(entry, _)| entry.devices.contains(name))
                .map(|(entry, (_, rule))| (&entry.name, rule))
                .collect();
            for (index, (one, rule)) in its.iter().enumerate() {
                let mut others = its.iter().skip(index + 1);
                if let Some((other, _)) = others.find(|(_, other)| rule.overlaps(other)) {
                    return bad(format!(
                        "timed: {one} and {other} both want {name} within ten minutes"
                    ));
                }
                if device.kind != KindEntry::Plug || !rule.turns_on() {
                    continue;
                }
                // Behind a plug can be something that heats.
                heaters.push(name);
                let later = its.iter().map(|(_, other)| *other).filter(|other| {
                    let after = !other.turns_on() && other.at() > rule.at();
                    after && !is_skipped(other.at(), zone)
                });
                let off = later.fold(Days::NONE, |days, other| days.or(other.days()));
                if !off.cover(rule.days()) {
                    return bad(format!(
                        "timed: {one} turns {name} on, so another rule has to turn it off later on \
                         each of its days, and at a time that the clock never skips"
                    ));
                }
            }
        }
        for (_, rule) in &mut rules {
            for name in &heaters {
                rule.watch(name);
            }
        }
        Ok(rules)
    }

    fn heats_again(
        &self,
        devices: &[DeviceSettings],
    ) -> Result<Vec<(Arc<str>, HeatsAgain)>, BadSettings> {
        unique(
            "heats_again for",
            self.heats_again.iter().map(|rule| &rule.plug),
        )?;
        let mut rules = Vec::new();
        for entry in &self.heats_again {
            let place = format!("heats_again {}", entry.name);
            let plug = self.find(&entry.plug, KindEntry::Plug, &place)?;
            if !plug.has_meter {
                return bad(format!(
                    "{place}: {} has to say `has_meter = true`, and to have one",
                    entry.plug
                ));
            }
            if !(1..=MAX_WATTS).contains(&entry.watts) || !(1..=3600).contains(&entry.seconds) {
                return bad(format!(
                    "{place}: `watts` is 1 to {MAX_WATTS}, and `seconds` 1 to 3600"
                ));
            }
            let role = devices.iter().find(|device| *device.name == *entry.plug);
            let max_age = match role.map(|device| &device.role) {
                Some(Role::Ordinary { max_age, .. }) => *max_age,
                _ => SILENT_AFTER,
            };
            let limits = heats_again::Limits {
                watts: entry.watts,
                lasts: Duration::from_secs(entry.seconds),
                after: minutes_between(&place, entry.after_minutes, 1, 24 * 60)?,
                max_age,
            };
            let rule = HeatsAgain::new(entry.plug.as_str().into(), limits);
            rules.push((entry.name.as_str().into(), rule));
        }
        Ok(rules)
    }

    fn on_too_long(&self) -> Result<Vec<(Arc<str>, OnTooLong)>, BadSettings> {
        unique(
            "on_too_long for",
            self.on_too_long.iter().map(|rule| &rule.device),
        )?;
        let mut rules = Vec::new();
        for entry in &self.on_too_long {
            let place = format!("on_too_long {}", entry.name);
            let name = &entry.device;
            let Some(device) = self.devices.iter().find(|device| device.name == *name) else {
                return bad(format!("{place}: there is no device {name}"));
            };
            let after = minutes_between(&place, entry.after_minutes, 5, 24 * 60)?;
            let rule = OnTooLong::new(name.as_str().into(), device.kind.into(), after);
            let Some(rule) = rule else {
                return bad(format!("{place}: only for a fan, a light or a plug"));
            };
            rules.push((entry.name.as_str().into(), rule));
        }
        Ok(rules)
    }

    fn timed_rule(&self, entry: &TimedEntry) -> Result<Timed, BadSettings> {
        let place = format!("timed {}", entry.name);
        let Some(at) = second_of_day(&entry.at) else {
            return bad(format!("{place}: `at` is a time such as \"10:30\""));
        };
        if at + WINDOW_SECONDS > 24 * 3600 {
            return bad(format!(
                "{place}: `at` is 23:50 or earlier, because the rule needs ten minutes"
            ));
        }
        let mut days = Days::ALL;
        if let Some(entries) = &entry.days {
            days = Days::NONE;
            for &day in entries {
                let more = days.with(day.into());
                if more == days {
                    return bad(format!("{place}: a day is there twice"));
                }
                days = more;
            }
            if days == Days::NONE {
                return bad(format!("{place}: no days"));
            }
        }
        if entry.devices.is_empty() {
            return bad(format!("{place}: no devices"));
        }
        unique(&format!("{place} device"), &entry.devices)?;
        let mut devices = Vec::new();
        for name in &entry.devices {
            let Some(device) = self.devices.iter().find(|device| device.name == *name) else {
                return bad(format!("{place}: there is no device {name}"));
            };
            devices.push((Arc::from(name.as_str()), device.kind.into()));
        }
        let on = matches!(entry.turn, TurnEntry::On);
        Timed::new(at, days, on, devices).ok_or_else(|| {
            BadSettings(format!(
                "{place}: only fans, lights and plugs have a set time"
            ))
        })
    }
}

/// Whether the clock skips the ten minutes from this time on some day in the next years, such as when
/// summer time begins. Then a rule for that time doesn't run on that day.
///
/// It counts from a fixed day: at the start the computer's clock can be wrong, and the same file must
/// not be fine on one day and refused on another.
fn is_skipped(at: u32, zone: &TimeZone) -> bool {
    const DAY: i64 = 24 * 3600;
    const SINCE_2026: Timestamp = Timestamp::constant(1_767_225_600, 0);
    let at = i64::from(at);
    let changes = zone.following(SINCE_2026).take(40);
    changes.into_iter().any(|change| {
        let time = change.timestamp();
        let Ok(before) = time.checked_sub(jiff::SignedDuration::from_secs(1)) else {
            return false;
        };
        let before = i64::from(zone.to_offset(before).seconds());
        let after = i64::from(change.offset().seconds());
        // What the clock would have shown, and what it shows instead.
        let from = (time.as_second() + before).rem_euclid(DAY);
        let to = from + after - before;
        // The hour can begin on the day before.
        [at, at + DAY]
            .iter()
            .any(|at| from <= *at && at + i64::from(WINDOW_SECONDS) <= to)
    })
}

fn ordinary(kind: Kind, max_age: Option<Duration>) -> Role {
    let max_age = max_age.unwrap_or(SILENT_AFTER);
    Role::Ordinary { kind, max_age }
}

fn callers(file: &File) -> Result<Vec<Known>, BadSettings> {
    let mut known: Vec<Known> = Vec::new();
    for entry in &file.callers {
        let name = &entry.name;
        let may: Vec<Permission> = entry.may.iter().map(|&may| may.into()).collect();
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
        let devices = match &entry.devices {
            Some(DeviceList::Word(word)) if word == "all" => Devices::All,
            Some(DeviceList::Names(names)) => {
                unique("device on a caller's list", names)?;
                for device in names {
                    if !file.devices.iter().any(|entry| entry.name == *device) {
                        return bad(format!("caller {name}: there is no device {device}"));
                    }
                }
                Devices::Only(names.iter().cloned().collect())
            }
            None if key.is_none() => {
                if file
                    .homekit
                    .as_ref()
                    .is_some_and(|apple| apple.caller == *name)
                {
                    let shown = file
                        .devices
                        .iter()
                        .filter(|device| device.homekit_id.is_some());
                    Devices::Only(shown.map(|device| device.name.clone()).collect())
                } else {
                    Devices::Only(Default::default())
                }
            }
            _ => {
                return bad(format!(
                    "caller {name}: set `devices` to \"all\" or a list of names"
                ));
            }
        };
        let caller = Caller::new(name, &may, devices);
        let (unlock, with_pin) = (Permission::Unlock, Permission::UnlockWithPin);
        if (caller.may(unlock) || caller.may(with_pin)) && !caller.may(Permission::Lock) {
            return bad(format!("caller {name}: to unlock, it needs `lock` too"));
        }
        if caller.may(unlock) && caller.takes_pins() {
            return bad(format!(
                "caller {name}: where somebody types PINs, nobody unlocks without one, so leave out `unlock`"
            ));
        }
        if caller.may(Permission::CheckPasses) && (caller.takes_pins() || caller.may(unlock)) {
            return bad(format!(
                "caller {name}: `check_passes` is for the agent, with a key of its own that never unlocks and takes no PIN"
            ));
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
        if !is_simple(name) {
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

pub(crate) fn is_simple(name: &str) -> bool {
    let simple = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    !name.is_empty() && name.len() <= 40 && name.chars().all(simple)
}

/// Where a Bond takes requests, and from where it pushes. With a port, which only the pretend Bond
/// needs, that is the port of both.
fn bond_address(text: &str) -> Option<(SocketAddrV4, SocketAddrV4)> {
    let http = home_address(text, 80)?;
    let push = match text.parse::<Ipv4Addr>() {
        Ok(ip) => SocketAddrV4::new(ip, 30007),
        Err(_) => http,
    };
    Some((http, push))
}

/// An address on the home network or of this computer, with a port or without one.
///
/// A secret goes there unencrypted, so an address on the internet is refused.
fn home_address(text: &str, usual_port: u16) -> Option<SocketAddrV4> {
    let address = match text.parse::<Ipv4Addr>() {
        Ok(ip) => SocketAddrV4::new(ip, usual_port),
        Err(_) => text.parse().ok()?,
    };
    let ip = address.ip();
    let at_home = ip.is_private() || ip.is_loopback() || ip.is_documentation();
    (at_home && address.port() != 0).then_some(address)
}

/// Whether this can be what the topics of a radio program start with.
fn is_plain_topic(topic: &str) -> bool {
    topic.len() <= MAX_TOPIC && topic.split('/').all(is_plain_name)
}

/// Whether this can only be one device, or one value of it. We send orders to it, with `/set` behind
/// it. The names are all that tells a lamp from everything else on that broker.
///
/// Wildcards mean many devices, and a `/` starts another name. `bridge` is where Zigbee2MQTT itself
/// takes orders, wherever in a topic it stands, and what starts with `_` is where Z-Wave JS UI does:
/// from there somebody can open a lock. With `set` or `get` in it, the order would be for another
/// device. The rest is what the programs say about themselves.
fn is_plain_name(name: &str) -> bool {
    let theirs = [
        "bridge",
        "set",
        "get",
        "availability",
        "status",
        "lastActive",
        "null",
    ];
    !name.is_empty()
        && name.len() <= MAX_TOPIC
        && !name.starts_with(['_', '$'])
        && !name.starts_with("driver")
        && !theirs.contains(&name)
        && !name.contains(['/', '+', '#'])
        && !name.contains(char::is_control)
}

/// What somebody called a device in Z-Wave JS UI, and what they called its value. Everything there that
/// nobody chose has more parts.
fn is_zwave_value(topic: &str) -> bool {
    let named = |(device, value)| is_plain_name(device) && is_plain_name(value);
    topic.split_once('/').is_some_and(named)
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
