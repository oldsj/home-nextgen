//! The hub holds what is known about the house. Every report, command and tick goes through it,
//! one at a time, and it does what the rules say.
//!
//! There is no queue in front of it: when a driver says that the door opened, the order to lock
//! it is withdrawn before the call returns.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use jiff::civil::date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use rules::goal::{self, End};
use rules::heats_again::HeatsAgain;
use rules::lock::{Act, Alert, Event, Keeper, Latest, Look, Outcome, Report};
use rules::on_too_long::{Act as TurnOff, OnTooLong};
use rules::timed::{self, LocalTime, Timed};
use rules::{Allowed, Bolt, BoltOrder, Caller, Command, Denied, Door, Goal, Kind, Leak};
use rules::{Permission, Setting, State, Turn};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};

use crate::bond;
use crate::keys::KeyHash;
use crate::pretend::{self, Pretend};
use crate::radio;
use crate::screen_time::{self, App};
use crate::settings::{self, BadSettings, CONFIRM_WITHIN, Known, Role, Settings};
use crate::warnings::{self, News, Phone, Unread, What as Warning};
use crate::zwave_lights;
use crate::{log, record};

mod gone;
mod unlock;

use gone::Gone;
use unlock::Pins;
pub use unlock::{NewPass, PinError, RightPin, Ticket};

/// How often time is looked at.
const TICK: Duration = Duration::from_secs(1);
/// Without a tick for this long, the rules stand still.
const STANDS_STILL: Duration = Duration::from_secs(10);
/// When the wall clock and the steady clock are this far apart, the computer probably slept.
const SLEPT: Duration = Duration::from_secs(2);
/// Without a tick for this long, the program hung.
const HUNG: Duration = Duration::from_secs(3);
/// What comes in this soon after it slept or hung can be from before.
const WAKES_UP: Duration = Duration::from_secs(2);
/// An ordinary device that doesn't answer in this time has failed.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// An order that is still waiting after this time doesn't go out any more. Apple Home hears after 5
/// seconds that it failed. Only an order to lock may be late.
const LEAVE_WITHIN: Duration = Duration::from_secs(4);
/// As long as a door isn't known to be locked, somebody hears it again after this time.
const WARN_AGAIN: Duration = Duration::from_secs(12 * 3600);
/// Orders waiting for one device. More are refused.
const WAITING_ORDERS: usize = 8;
/// Keep at least this many changes, and enough for every device that the caller sees to change twice.
const WAITING_CHANGES: usize = 64;
const STREAMS_PER_CALLER: usize = 2;

/// A device as a front end sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: Arc<str>,
    pub label: Arc<str>,
    pub room: Option<Arc<str>>,
    /// A lock whose bolt may not hold the door is unlocked, wherever the bolt is.
    pub state: State,
    /// Only for the lock: the bolt is out, but it was so while the door was open, and it wasn't seen
    /// unlocked since then. So the door is open, or may only lean on it.
    pub may_not_hold_door: bool,
    /// Only for the lock: something a person should look at.
    pub alert: Option<Alert>,
    /// Only for the lock: whether somebody should look because the door isn't known to be locked.
    pub look: Look,
    /// Only for the lock: the sensor on its door, for a caller who may see that one too. The room doesn't say
    /// it, because two doors can be in one.
    pub door: Option<Arc<str>>,
}

impl Device {
    /// What this caller may know of it. `None`: nothing.
    fn seen_by(&self, caller: &Caller) -> Option<Self> {
        caller.sees_device(&self.name, self.kind()).then(|| {
            let mut device = self.clone();
            device
                .door
                .take_if(|door| !caller.sees_device(door, Kind::Door));
            device
        })
    }

    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.state.kind()
    }
}

/// Why a command didn't work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// There is no such thing, or this caller may not know about it.
    NoSuchDevice,
    Forbidden,
    /// This kind of device can't do that.
    WrongKind,
    /// The bolt doesn't move out while the door is open.
    DoorOpen,
    Offline,
    /// The device said no.
    Failed,
    Jammed,
    /// Nobody knows whether it worked.
    NotConfirmed,
    /// Somebody gave the lock another order.
    Replaced,
    /// Nobody knows how old this unlock is, because the service slept or hung until just now.
    AskAgain,
    /// The lock says that it is locked, but the door may only lean on its bolt.
    UnlockFirst,
    /// This caller does that with a parent's PIN, or not at all: see [`Front::ticket`].
    NeedsPin,
    /// The alarm rings, so it isn't turned on again: that could silence it.
    Ringing,
}

impl From<Denied> for SendError {
    fn from(denied: Denied) -> Self {
        match denied {
            Denied::Unseen => Self::NoSuchDevice,
            Denied::Forbidden => Self::Forbidden,
            Denied::NeedsPin => Self::NeedsPin,
            Denied::WrongKind => Self::WrongKind,
        }
    }
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoSuchDevice => "there is no such device",
            Self::Forbidden => "this caller may not do that",
            Self::WrongKind => "this device can't do that",
            Self::DoorOpen => "the door is open",
            Self::Offline => "the device is not connected",
            Self::Failed => "the device failed",
            Self::Jammed => "the bolt is jammed",
            Self::NotConfirmed => "the device didn't confirm it in time",
            Self::Replaced => "there was a newer order",
            Self::AskAgain => "the service stood still until just now: ask again",
            Self::UnlockFirst => {
                "the bolt was out in an open door: unlock it once, then lock again"
            }
            Self::NeedsPin => "it needs a parent's PIN",
            Self::Ringing => "the alarm is ringing: only a parent's PIN turns it off",
        })
    }
}

impl std::error::Error for SendError {}

pub(crate) type Answer = oneshot::Sender<Result<(), SendError>>;

/// What a driver gets to do.
pub(crate) enum Job {
    Set(SetJob),
    Bolt(BoltJob),
    Goal(GoalJob),
}

/// An order for an ordinary device. It is only worth something for as long as somebody waits.
pub(crate) struct SetJob {
    order: Order,
    /// How often the computer had slept when it was given.
    sleeps: u64,
}

/// What a driver gets when it takes a [`SetJob`].
pub(crate) struct Order {
    pub setting: Setting,
    pub times: Times,
    pub answer: Answer,
}

#[derive(Clone, Copy)]
pub(crate) struct Times {
    /// What hasn't left by then doesn't go out: whoever asked may have heard that it failed.
    pub leave_by: Instant,
    /// When nobody waits for the answer any more.
    pub until: Instant,
}

impl SetJob {
    fn new(setting: Setting, sleeps: u64, answer: Answer) -> Self {
        let now = Instant::now();
        let order = Order {
            setting,
            times: Times {
                leave_by: now + LEAVE_WITHIN,
                until: now + ANSWER_WITHIN,
            },
            answer,
        };
        Self { order, sleeps }
    }

    /// What to do, or `None` when it is too late, and then whoever asked hears that nothing was
    /// sent. Call it right before the device acts. A driver that still has to ask something first
    /// checks `leave_by` again. It doesn't notice a sleep then: good enough for a fan or a light.
    pub fn take(self, link: &Link) -> Option<Order> {
        // Through the hub, which notices that the computer slept: the steady clock stood still.
        let sleeps = link.hub.with(|core, _| core.sleeps);
        if sleeps == self.sleeps && Instant::now() < self.order.times.leave_by {
            return Some(self.order);
        }
        let _ = self.order.answer.send(Err(SendError::Offline));
        None
    }
}

/// Says that there is an order for the bolt. The order itself stays in the hub, so there is only
/// ever the newest one.
pub(crate) struct BoltJob(());

impl BoltJob {
    /// Which way to turn, or `None` when the order is over, such as because the door opened.
    /// There is no other way to find out, so a driver can't forget to ask. Call it last, right
    /// before the bolt moves: a bolt that is moving can't be called back.
    ///
    /// From here on, what the driver says about the bolt is the answer. So it says nothing until
    /// the movement is over, and then always where the bolt is, even if that is nothing new, with
    /// [`Link::report`] and not with the lock's own time.
    pub fn take(self, link: &Link) -> Option<Turn> {
        link.hub.take(&link.name)
    }
}

/// The same for a garage door or an alarm.
pub(crate) struct GoalJob(());

impl GoalJob {
    /// Where it has to go, once, or `None` when the order is over. The same rules hold as for
    /// [`BoltJob::take`], except that it may say while it is on its way that it moves.
    ///
    /// Opening only ever opens: it never closes a door that is open or on its way. And turning an alarm on
    /// never silences one that rings.
    pub fn take(self, link: &Link) -> Option<Goal> {
        link.hub.take_goal(&link.name)
    }
}

/// How a driver tells the hub about its device.
#[derive(Clone)]
pub(crate) struct Link {
    hub: Hub,
    name: Arc<str>,
}

impl Link {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn report(&self, state: State) {
        self.report_at(state, None);
    }

    /// For a report that was already true at an earlier time. One from before the service started
    /// doesn't count: after a restart, nothing is known until a device says it again.
    pub fn report_at(&self, state: State, at: Option<Instant>) {
        self.hub.report(&self.name, Some(state), at);
    }

    /// The whole degree still on display. Silence and sleep both reset the rounding.
    pub fn temperature(&self) -> Option<i16> {
        self.hub.with(|core, now| {
            let What::Ordinary(latest) = &core.slot(&self.name)?.known else {
                return None;
            };
            match latest.get(now)? {
                State::Temperature(degrees) => degrees,
                _ => None,
            }
        })
    }

    /// How many watts a plug used at that time, or `None` when what it says makes no sense. Only a rule
    /// hears of it: it is no part of the state, and no caller can see it.
    pub fn measured(&self, watts: Option<u32>, at: Instant) {
        self.hub.measured(&self.name, watts, at);
    }

    /// This leak sensor was wet, and nobody knows when, or whether it still is. That is worth a warning,
    /// and it changes nothing that is known.
    pub fn was_wet(&self) {
        self.hub.was_wet(&self.name);
    }

    /// The device can't be reached any more, so nothing is known about it.
    pub fn lost(&self) {
        self.hub.report(&self.name, None, None);
    }

    /// Its driver is gone, so from now on nothing is known about it.
    fn over(&self) {
        self.hub.over(&self.name);
    }
}

/// Runs a driver for these devices. A driver never ends by itself. When one does, by a mistake or a
/// panic, its devices are unknown at once, because nobody would hear from them any more. It isn't
/// started again: what broke it is still there.
pub(crate) async fn drive(links: Vec<Link>, driver: impl Future<Output = ()>) {
    let mut on_panic = OnPanic(links);
    driver.await;
    on_panic.end();
}

struct OnPanic(Vec<Link>);

impl OnPanic {
    fn end(&mut self) {
        for link in self.0.drain(..) {
            link.over();
        }
    }
}

impl Drop for OnPanic {
    fn drop(&mut self) {
        // Not when the whole service stops.
        if std::thread::panicking() {
            self.end();
        }
    }
}

/// The driver's end of one device.
pub(crate) struct Driver {
    pub link: Link,
    pub kind: Kind,
    /// Only for a light.
    pub dimmable: bool,
    pub jobs: mpsc::Receiver<Job>,
    pub world: mpsc::Receiver<Pretend>,
}

/// The house. Cheap to clone; every clone is the same house.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

struct Inner {
    /// The times that the rules get count from here.
    start: Instant,
    /// A hidden device must never wake a reader or push a visible change out of its queue.
    callers: Vec<(Known, broadcast::Sender<Device>)>,
    /// For the rules at a set time.
    zone: TimeZone,
    clock_is_set_file: Option<PathBuf>,
    core: Mutex<Core>,
}

struct Core {
    devices: Vec<Slot>,
    /// Oldest first. Dropping a sender ends just that network connection.
    streams: BTreeMap<Arc<str>, VecDeque<oneshot::Sender<()>>>,
    /// The rules at a set time, each with its name.
    timed: Vec<(Arc<str>, Timed)>,
    heats_again: Vec<(Arc<str>, HeatsAgain)>,
    on_too_long: Vec<(Arc<str>, OnTooLong)>,
    /// The steady clock and the wall clock at the last look.
    last: (Instant, SystemTime),
    /// How often the computer slept, or its clock jumped.
    sleeps: u64,
    /// The same at the last tick.
    sleeps_at_tick: u64,
    /// When the program last went on after it had slept or hung.
    woke: Option<Instant>,
    /// When the rules ran last.
    ticked: Option<Instant>,
    warnings: Warnings,
    /// Only when the settings name a file with PINs.
    pins: Option<Pins>,
}

/// The way to the phone, for whoever set one up. Never waits.
#[derive(Default)]
struct Warnings(Option<Arc<Unread>>);

impl Warnings {
    fn tell(&self, what: Warning, device: &Arc<str>, over: bool) {
        let Some(to) = &self.0 else { return };
        let device = Arc::clone(device);
        to.tell(News { what, device, over });
    }
}

struct Slot {
    name: Arc<str>,
    jobs: mpsc::Sender<Job>,
    world: mpsc::Sender<Pretend>,
    known: What,
    /// `false`: a light that can't dim.
    dimmable: bool,
    /// How many orders people have given a lock, a garage door or an alarm. The last one is the one that counts.
    orders: u64,
    /// What the front ends were told last.
    told: Device,
    /// Only for a leak sensor.
    listening: Option<Listening>,
    /// Only for a fan, a light or a plug, and when the settings want it.
    gone: Option<Gone>,
    /// Its driver is gone.
    over: bool,
}

/// A leak sensor with an empty battery looks the same as a dry floor, unless somebody notices that it
/// says nothing any more.
struct Listening {
    max_age: Duration,
    /// When it last said something, or when we began to listen.
    heard: Duration,
    /// It was too long ago, and that was said.
    told: bool,
}

impl Listening {
    fn is_quiet(&self, now: Duration) -> bool {
        now.saturating_sub(self.heard) > self.max_age
    }
}

/// What is known about one device.
enum What {
    /// A fan, light, plug, leak sensor or thermometer.
    Ordinary(Latest<Option<State>>),
    Door(Latest<Door>),
    Lock(Box<Lock>),
    /// A garage door or an alarm.
    Goal(Box<goal::Keeper<Waits>>),
}

/// Whoever waits for the end of an order to a garage door or an alarm, and where the lines about it go.
struct Waits {
    answer: Answer,
    log: fn(fmt::Arguments<'_>),
}

struct Lock {
    keeper: Keeper,
    door: Arc<str>,
    sent: Option<Sent>,
    /// A person's order to lock just failed, and that has to be told.
    failed: bool,
    /// When somebody was last told that something is wrong with it, until all of it is over.
    warned: Option<Duration>,
}

/// Whoever gave an order for a lock, a garage door or an alarm, and waits for the answer.
struct Person {
    came: Came,
    answer: Answer,
}

/// When a person's order came in, and which one it was. Whoever typed a PIN has to wait until somebody has
/// looked at it, so an order doesn't always go out at once.
#[derive(Clone, Copy)]
struct Came {
    at: Duration,
    number: u64,
}

/// The order on its way to the lock.
struct Sent {
    turn: Turn,
    /// Until the driver takes it, or it is too late.
    order: Option<BoltOrder>,
    given: Duration,
    /// Auto-lock gave it.
    by_rule: bool,
    /// The person who still waits for it.
    answer: Option<Answer>,
}

impl Sent {
    /// An unlock is for whoever stands at the door now. When its driver didn't take it in time, the
    /// order is gone, and this is `true` once. The keeper hears nothing of it: for it, the lock never
    /// answers.
    fn drops_late_unlock(&mut self, now: Duration) -> bool {
        let is_late = now.saturating_sub(self.given) >= LEAVE_WITHIN;
        let late = self
            .order
            .take_if(|order| is_late && order.turn() == Turn::Unlock);
        late.is_some()
    }
}

/// What the settings name in files of their own, read and ready.
struct Opened {
    bonds: Vec<(bond::Token, settings::Bond)>,
    mqtt: Option<(radio::Password, settings::Mqtt)>,
    zwave: Option<(zwave_lights::Keys, settings::ZWaveLights)>,
    phone: Option<Phone>,
    app: Option<(App, Vec<settings::Tv>)>,
}

impl Opened {
    fn open(settings: &mut Settings) -> Result<Self, BadSettings> {
        let bonds = std::mem::take(&mut settings.bonds);
        let bonds = bonds
            .into_iter()
            .map(|bond| Ok((bond::read_token(&bond)?, bond)))
            .collect::<Result<_, _>>()?;
        let mqtt = settings.mqtt.take();
        let mqtt = mqtt.map(|mqtt| Ok((radio::read_password(&mqtt)?, mqtt)));
        let zwave = settings.zwave_lights.take();
        let zwave = zwave.map(|it| Ok((zwave_lights::read_keys(&it)?, it)));
        let phone = settings.warnings.take();
        let phone = phone.map(|it| Phone::open(&it));
        let app = settings.screen_time.take();
        let app = app.map(|it| Ok((App::open(&it, screen_time::PACE)?, it.tvs)));
        Ok(Self {
            bonds,
            mqtt: mqtt.transpose()?,
            zwave: zwave.transpose()?,
            phone: phone.transpose()?,
            app: app.transpose()?,
        })
    }
}

impl Hub {
    /// Reads the same files as [`Hub::start`], and starts nothing.
    ///
    /// # Errors
    /// The same.
    pub fn check(mut settings: Settings) -> Result<(), BadSettings> {
        Opened::open(&mut settings).map(drop)
    }

    /// Starts the house. A device is a pretend one unless the settings say what runs it. Call it
    /// inside a Tokio runtime, and then keep [`Hub::run`] going.
    ///
    /// # Errors
    /// When a file with a Bond's token, the broker's password, the keys for Z-Wave, or one for the warnings or
    /// for screen time, is missing or wrong. Then nothing has started.
    pub fn start(settings: Settings) -> Result<Self, BadSettings> {
        Self::start_at(settings, bond::PACE, radio::PACE)
    }

    pub(crate) fn start_at(
        mut settings: Settings,
        pace: bond::Pace,
        radio_pace: radio::Pace,
    ) -> Result<Self, BadSettings> {
        let Opened {
            bonds,
            mqtt,
            zwave,
            phone,
            app,
        } = Opened::open(&mut settings)?;
        let (hub, mut drivers) = Self::new(settings);
        let mut unread = None;
        if let Some(phone) = phone {
            let news = hub.warn();
            unread = Some(Arc::clone(&news));
            tokio::spawn(warnings::run(phone, news, hub.clone(), warnings::PACE));
        }
        if let Some((app, tvs)) = app {
            screen_time::start(app, tvs, unread);
        }
        let mut take = |name: &str| {
            let mut all = drivers.iter();
            let at = all.position(|driver| driver.link.name() == name)?;
            Some(drivers.swap_remove(at))
        };
        for (token, bond) in bonds {
            let fan = bond.fan.as_deref().and_then(&mut take);
            let light = bond.light.as_deref().and_then(&mut take);
            let links = fan.iter().chain(&light).map(|driver| driver.link.clone());
            let links = links.collect();
            tokio::spawn(drive(links, bond::run(bond, token, fan, light, pace)));
        }
        if let Some((password, mqtt)) = mqtt {
            let devices = mqtt.devices.iter();
            let radios: Vec<_> = devices.filter_map(|device| take(&device.name)).collect();
            let links = radios.iter().map(|driver| driver.link.clone()).collect();
            let run = radio::run(mqtt, password, radios, radio_pace);
            tokio::spawn(drive(links, run));
        }
        if let Some((keys, zwave)) = zwave {
            let lights: Vec<_> = zwave.devices.iter().filter_map(|name| take(name)).collect();
            let links = lights.iter().map(|driver| driver.link.clone()).collect();
            tokio::spawn(drive(links, zwave_lights::run(zwave, keys, lights)));
        }
        for driver in drivers {
            tokio::spawn(drive(vec![driver.link.clone()], pretend::run(driver)));
        }
        Ok(hub)
    }

    /// From now on, everything that somebody should be warned about comes out here.
    pub(crate) fn warn(&self) -> Arc<Unread> {
        let unread = Arc::new(Unread::default());
        self.core().warnings = Warnings(Some(Arc::clone(&unread)));
        unread
    }

    /// Apple Home hasn't been able to reach the house for too long, or that is over.
    pub(crate) fn no_apple_home(&self, over: bool) {
        let core = self.core();
        core.warnings
            .tell(Warning::NoAppleHome, &"apple-home".into(), over);
    }

    /// No home hub has got in for too long, or that is over.
    pub(crate) fn no_home_hub(&self, over: bool) {
        let core = self.core();
        core.warnings
            .tell(Warning::NoHomeHub, &"home-hub".into(), over);
    }

    /// How often the computer slept, or its clock jumped, since the start.
    pub(crate) fn sleeps(&self) -> u64 {
        self.core().sleeps
    }

    /// As if the computer had slept for so long: only the wall clock went on.
    #[cfg(test)]
    pub(crate) fn sleeps_for(&self, time: Duration) {
        self.core().last.1 -= time;
    }

    /// Whether the rules still run.
    pub(crate) fn is_ticking(&self) -> bool {
        let ticked = self.core().ticked;
        ticked.is_some_and(|at| at.elapsed() < STANDS_STILL)
    }

    /// The house, and the drivers' ends of its devices.
    pub(crate) fn new(settings: Settings) -> (Self, Vec<Driver>) {
        let mut slots = Vec::new();
        let mut ends = Vec::new();
        for device in settings.devices {
            let (jobs, jobs_end) = mpsc::channel(WAITING_ORDERS);
            let (world, world_end) = mpsc::channel(WAITING_ORDERS);
            let kind = device.role.kind();
            ends.push((
                device.name.clone(),
                kind,
                device.dimmable,
                jobs_end,
                world_end,
            ));
            slots.push(Slot {
                told: Device {
                    name: device.name.clone(),
                    label: device.label,
                    room: device.room,
                    state: State::unknown(kind),
                    may_not_hold_door: false,
                    alert: None,
                    look: Look::default(),
                    door: match &device.role {
                        Role::Lock { door, .. } => Some(Arc::clone(door)),
                        _ => None,
                    },
                },
                over: false,
                orders: 0,
                name: device.name,
                jobs,
                world,
                dimmable: device.dimmable,
                gone: Gone::new(kind, settings.gone_after_hours),
                listening: match device.role {
                    Role::Ordinary {
                        kind: Kind::Leak,
                        max_age,
                    } => Some(Listening {
                        max_age,
                        heard: Duration::ZERO,
                        told: false,
                    }),
                    _ => None,
                },
                known: match device.role {
                    Role::Ordinary { max_age, .. } => {
                        What::Ordinary(Latest::new(max_age, Duration::ZERO))
                    }
                    Role::Door { max_age } => What::Door(Latest::new(max_age, Duration::ZERO)),
                    Role::Lock { door, limits } => What::Lock(Box::new(Lock {
                        keeper: Keeper::new(limits, Duration::ZERO),
                        door,
                        sent: None,
                        failed: false,
                        warned: None,
                    })),
                    Role::Goal { max_age, .. } => {
                        let limits = goal::Limits {
                            max_age,
                            leave_within: LEAVE_WITHIN,
                            confirm_within: CONFIRM_WITHIN,
                        };
                        What::Goal(Box::new(goal::Keeper::new(kind, limits, Duration::ZERO)))
                    }
                },
            });
        }
        let changes = |known: Known| {
            // Only from what this caller may see, or how much it can miss would tell that there is more.
            let sees = |slot: &&Slot| known.caller.sees_device(&slot.name, slot.told.kind());
            let capacity = WAITING_CHANGES.max(2 * slots.iter().filter(sees).count());
            (known, broadcast::Sender::new(capacity))
        };
        let callers = settings.callers.into_iter().map(changes).collect();
        let start = Instant::now();
        let hub = Self {
            inner: Arc::new(Inner {
                start,
                callers,
                zone: settings.zone,
                clock_is_set_file: settings.clock_is_set_file,
                core: Mutex::new(Core {
                    devices: slots,
                    streams: BTreeMap::new(),
                    timed: settings.timed,
                    heats_again: settings.heats_again,
                    on_too_long: settings.on_too_long,
                    last: (start, wall_clock(start)),
                    sleeps: 0,
                    sleeps_at_tick: 0,
                    woke: None,
                    ticked: None,
                    warnings: Warnings::default(),
                    pins: settings.pins.map(Pins::new),
                }),
            }),
        };
        let drivers = ends
            .into_iter()
            .map(|(name, kind, dimmable, jobs, world)| Driver {
                link: Link {
                    hub: hub.clone(),
                    name,
                },
                kind,
                dimmable,
                jobs,
                world,
            })
            .collect();
        (hub, drivers)
    }

    /// Lets time pass: runs the rules every second. It never returns, and without it auto-lock,
    /// the rules at a set time and the age of reports stand still.
    pub async fn run(&self) {
        let mut every = interval(TICK);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let zone = &self.inner.zone;
        let is_needed = !self.core().timed.is_empty();
        let mut file = self.inner.clock_is_set_file.as_deref();
        let mut told = None;
        loop {
            every.tick().await;
            // First the file, then the clock: the other way round, a wrong time could count. Once is
            // enough, because the file can go away with the program that set the clock.
            file = file.filter(|file| !file.exists());
            if is_needed && told != Some(file.is_none()) {
                told = Some(file.is_none());
                if let Some(file) = file {
                    let file = file.display();
                    log(format_args!(
                        "timed: nobody has set the clock yet, so no rule at a set time runs: there is no {file}"
                    ));
                } else {
                    let now = ZonedDateTime::new(Timestamp::now(), zone.clone());
                    let (time, zone) = (now.strftime("%H:%M"), zone.iana_name().unwrap_or("UTC"));
                    log(format_args!("timed: it is {time} in {zone}"));
                }
            }
            self.tick(file.is_none().then(|| local_time(zone)));
        }
    }

    /// The house as the caller with this name from the settings sees it. `None`: no such caller.
    #[must_use]
    pub fn front(&self, caller: &str) -> Option<Front> {
        self.inner
            .callers
            .iter()
            .find(|(known, _)| **known.caller.name() == *caller)
            .map(|(known, changes)| self.front_for(known, changes))
    }

    /// The house as the caller with this key sees it. `None`: nobody has this key.
    #[must_use]
    pub fn front_with_key(&self, key: &str) -> Option<Front> {
        let hash = KeyHash::of(key);
        // Looks at every caller, so the time says nothing about who matched.
        let mut found = None;
        for (known, changes) in &self.inner.callers {
            if known
                .key
                .as_ref()
                .is_some_and(|key| key.matches(&hash).into())
            {
                found = Some((known, changes));
            }
        }
        found.map(|(known, changes)| self.front_for(known, changes))
    }

    fn front_for(&self, known: &Known, changes: &broadcast::Sender<Device>) -> Front {
        Front {
            hub: self.clone(),
            caller: Arc::clone(&known.caller),
            changes: changes.clone(),
        }
    }

    /// `local` is `None` while the clock can be wrong.
    pub(crate) fn tick(&self, local: impl Into<Option<LocalTime>>) {
        let local = local.into();
        let due = self.with(|core, now| {
            // When the clock has jumped since the last tick, nobody knows on which side of the jump this time is.
            let sleeps = std::mem::replace(&mut core.sleeps_at_tick, core.sleeps);
            let local = local.filter(|_| core.sleeps == sleeps);
            core.ticked = Some(Instant::now());
            for slot in &mut core.devices {
                slot.lock_event(now, Event::Tick, None);
                slot.goal_event(now, goal::Event::Tick);
                if slot.went_quiet(now) {
                    log(format_args!(
                        "ALERT {}: it says nothing any more",
                        slot.name
                    ));
                    core.warnings.tell(Warning::QuietSensor, &slot.name, false);
                }
            }
            core.timed(now, local);
            core.heats_again(now);
            core.on_too_long(now);
            core.gone(now);
            core.pins.as_mut().and_then(|pins| pins.tick(now))
        });
        if let Some(due) = due {
            self.keep_pins(due);
        }
    }

    /// The order for this lock, for its driver, once.
    fn take(&self, name: &str) -> Option<Turn> {
        self.with(|core, now| {
            let slot = core.slot(name)?;
            // Time alone can end an order, when a report gets too old between two ticks.
            slot.lock_event(now, Event::Tick, None);
            let What::Lock(lock) = &mut slot.known else {
                return None;
            };
            let order = lock.sent.as_mut()?.order.take()?;
            slot.lock_event(now, Event::Taken, None);
            Some(order.turn())
        })
    }

    /// The same for a garage door or an alarm.
    fn take_goal(&self, name: &str) -> Option<Goal> {
        self.with(|core, now| {
            let slot = core.slot(name)?;
            // When it is too late, whoever asked hears so at once.
            slot.goal_event(now, goal::Event::Tick);
            match &mut slot.known {
                What::Goal(keeper) => keeper.take(now),
                _ => None,
            }
        })
    }

    /// Takes a driver's report in. `None`, and a state that such a device can't have, is unknown.
    /// `at` is `None` for now, which only the hub knows once it is locked.
    fn report(&self, name: &str, state: Option<State>, at: Option<Instant>) {
        // Not `duration_since`: that makes an old report look as if it came at the start.
        let at = at.map(|at| at.checked_duration_since(self.inner.start));
        if at == Some(None) {
            // It says nothing about now. But water is told, whenever it was.
            if state == Some(State::Leak(Leak::Wet)) {
                self.was_wet(name);
            }
            return;
        }
        self.with(|core, now| {
            let at = at.flatten().unwrap_or(now);
            let Some(slot) = core.slot(name) else { return };
            // What is left of a driver that is gone may still say something.
            if slot.over && state.is_some() {
                return;
            }
            let state = state
                .filter(|state| state.kind() == slot.told.kind())
                .unwrap_or(State::unknown(slot.told.kind()));
            match state {
                State::Door(value) => {
                    let report = Report { value, at };
                    if let What::Door(latest) = &mut slot.known {
                        latest.take(now, report);
                    }
                    for slot in &mut core.devices {
                        if matches!(&slot.known, What::Lock(lock) if *lock.door == *name) {
                            slot.lock_event(now, Event::Door(report), None);
                        }
                    }
                }
                State::Lock(value) => slot.lock_event(now, Event::Bolt(Report { value, at }), None),
                State::Garage(_) | State::Alarm(_) => {
                    let report = Report { value: state, at };
                    slot.goal_event(now, goal::Event::Report(report));
                }
                _ => {
                    if let What::Ordinary(latest) = &mut slot.known {
                        latest.take(
                            now,
                            Report {
                                value: Some(state),
                                at,
                            },
                        );
                    }
                    let name = Arc::clone(&slot.name);
                    // Whatever its time says: a sensor that was cut off can pass it on late, and it
                    // was wet.
                    let water = State::Leak(Leak::Wet);
                    let is_new = state == water && slot.told.state != water;
                    let is_back = !state.is_unknown() && slot.is_heard(now, at);
                    if is_new {
                        log(format_args!("ALERT {name}: there is water"));
                        core.warnings.tell(Warning::Water, &name, false);
                    }
                    if is_back {
                        core.warnings.tell(Warning::QuietSensor, &name, true);
                    }
                }
            }
        });
    }

    /// Whether a driver broke, so that nobody hears from its devices any more.
    pub(crate) fn has_broken_driver(&self) -> bool {
        self.core().devices.iter().any(|slot| slot.over)
    }

    fn over(&self, name: &str) {
        if let Some(slot) = self.core().slot(name) {
            slot.over = true;
        }
        log(format_args!(
            "ALERT {name}: its driver broke, so nothing is known about it until the service starts \
             again"
        ));
        self.report(name, None, None);
    }

    fn measured(&self, name: &str, watts: Option<u32>, at: Instant) {
        // From before the start, it says nothing.
        let Some(at) = at.checked_duration_since(self.inner.start) else {
            return;
        };
        self.with(|core, now| {
            for (_, rule) in &mut core.heats_again {
                if **rule.plug() == *name {
                    rule.measured(at.min(now), watts);
                }
            }
        });
    }

    fn was_wet(&self, name: &str) {
        self.with(|core, _| {
            let Some(slot) = core.slot(name) else { return };
            if slot.told.kind() == Kind::Leak && slot.told.state != State::Leak(Leak::Wet) {
                let name = Arc::clone(&slot.name);
                log(format_args!(
                    "ALERT {name}: there was water, and nobody knows whether there still is"
                ));
                core.warnings.tell(Warning::Water, &name, false);
            }
        });
    }

    /// The only way to the core, for whoever reads and for every event. It looks at the clocks first, not only
    /// on a tick: the first thing after a sleep can be a driver that asks whether its order still counts, or a
    /// front end that asks whether the door is locked. After a hang, a read can also be what lets auto-lock give
    /// its order, as the tick at that moment would.
    fn core(&self) -> MutexGuard<'_, Core> {
        // Only a panic poisons it, and then the state is still what the last report said.
        let core = self.inner.core.lock();
        let mut core = core.unwrap_or_else(PoisonError::into_inner);
        let now = self.inner.start.elapsed();
        core.look_at_clocks(self.inner.start, now);
        self.tell(&mut core, now);
        core
    }

    /// Changes something and tells the front ends what is different. The time is read with the
    /// house already locked, so it never goes backwards between two events.
    fn with<T>(&self, change: impl FnOnce(&mut Core, Duration) -> T) -> T {
        let mut core = self.core();
        let now = self.inner.start.elapsed();
        let result = change(&mut core, now);
        self.tell(&mut core, now);
        result
    }

    /// Tells the front ends what is different now.
    fn tell(&self, core: &mut Core, now: Duration) {
        let Core {
            devices,
            warnings,
            timed,
            heats_again,
            on_too_long,
            ..
        } = core;
        for slot in devices {
            let device = slot.device(now);
            slot.warn(now, &device, warnings);
            let is_unknown = device.state.is_unknown();
            let over = (slot.gone.as_mut()).and_then(|gone| gone.look(now, is_unknown));
            if let Some(what) = over {
                warnings.tell(what, &slot.name, true);
            }
            if device != slot.told {
                slot.log_change(&device);
                for (_, rule) in &mut *timed {
                    rule.changed(&device.name, device.state.is_on());
                }
                for (_, rule) in &mut *heats_again {
                    if *rule.plug() == device.name {
                        rule.changed(now, device.state.is_on());
                    }
                }
                for (_, rule) in &mut *on_too_long {
                    if *rule.device() == device.name {
                        rule.changed(now, device.state.is_on());
                    }
                }
                for (known, changes) in &self.inner.callers {
                    if let Some(device) = device.seen_by(&known.caller) {
                        // An error only means that nobody listens.
                        let _ = changes.send(device);
                    }
                }
                slot.told = device;
            }
        }
    }
}

impl Core {
    fn look_at_clocks(&mut self, start: Instant, now: Duration) {
        self.forget_after_sleep(start, now);
        if self.ticked.is_some_and(|at| at.elapsed() > HUNG) {
            self.woke = Some(Instant::now());
            // A keeper only knows how old a report is when it hears that time has passed.
            for slot in &mut self.devices {
                slot.lock_event(now, Event::Tick, None);
            }
        }
    }

    /// The steady clock stops while the computer sleeps, so old reports look new. The wall clock
    /// doesn't stop. Setting it by more than [`SLEPT`] looks the same, forward or back. Then a door
    /// that was known to be open is unknown until its next report, and a person's order to lock
    /// isn't refused.
    fn forget_after_sleep(&mut self, start: Instant, now: Duration) {
        let (steady, wall) = (self.last.0.elapsed(), wall_clock(start));
        let apart = match wall.duration_since(self.last.1) {
            Ok(wall) => wall.abs_diff(steady),
            Err(back) => back.duration() + steady,
        };
        self.last = (Instant::now(), wall);
        if apart <= SLEPT {
            return;
        }
        self.sleeps += 1;
        self.woke = Some(Instant::now());
        log(format_args!(
            "the clock jumped: forgetting how everything was"
        ));
        for (_, rule) in &mut self.timed {
            rule.lose_sight();
        }
        for (_, rule) in &mut self.heats_again {
            rule.forget();
        }
        for (_, rule) in &mut self.on_too_long {
            rule.forget();
        }
        if let Some(pins) = &mut self.pins {
            pins.forget(now);
        }
        for slot in &mut self.devices {
            if let Some(listening) = &mut slot.listening {
                listening.heard = now;
            }
            if let Some(gone) = &mut slot.gone {
                gone.forget();
            }
            match &mut slot.known {
                What::Ordinary(latest) => latest.forget(now),
                What::Door(latest) => latest.forget(now),
                What::Lock(_) => slot.lock_event(now, Event::Forget, None),
                What::Goal(_) => slot.goal_event(now, goal::Event::Forget),
            }
        }
    }

    fn slot(&mut self, name: &str) -> Option<&mut Slot> {
        self.devices.iter_mut().find(|slot| *slot.name == *name)
    }

    /// Whether what comes in now can be from before the service slept or hung.
    fn wakes_up(&self) -> bool {
        self.woke.is_some_and(|at| at.elapsed() < WAKES_UP)
    }

    /// A person's order for this lock, garage door or alarm comes in, and they may give it.
    fn comes(&mut self, now: Duration, name: &str) -> Came {
        let slot = self.slot(name);
        let number = slot.map_or(0, |slot| {
            slot.orders += 1;
            slot.orders
        });
        Came { at: now, number }
    }

    /// Passes a person's order to the lock, the garage door or the alarm, unless a newer one has come in since.
    /// Then somebody has already heard that the door is locked or the alarm on, and an older order must not
    /// undo that.
    fn pass_on(&mut self, now: Duration, name: &str, order: Allowed, person: Person) {
        // Only an order to lock may be late.
        let is_lock = matches!(&order, Allowed::Bolt(order) if order.turn() == Turn::Lock);
        let stands_still = !is_lock && self.wakes_up();
        let Some(slot) = self.slot(name) else { return };
        let is_newest = person.came.number == slot.orders;
        let log = log_for(&order);
        let (why, error) = if stands_still {
            if is_newest {
                // Whoever asked for something else since then must not see the older order carried out. Nothing
                // happens for a lock.
                slot.goal_event(now, goal::Event::Refused);
            }
            let why = "refused, because the service stood still until just now";
            (why, SendError::AskAgain)
        } else if !is_newest {
            let why = "refused, because a person gave a newer order";
            (why, SendError::Replaced)
        } else {
            return match order {
                Allowed::Bolt(order) => slot.lock_event(now, Event::Person(order), Some(person)),
                Allowed::Goal(order) => {
                    let Person { came, answer } = person;
                    let (came, waits) = (came.at, Waits { answer, log });
                    slot.goal_event(now, goal::Event::Person { order, came, waits });
                }
                // It doesn't come this way.
                Allowed::Set(_) => {}
            };
        };
        log(format_args!("order: {name}: {why}"));
        let _ = person.answer.send(Err(error));
    }

    fn timed(&mut self, now: Duration, local: Option<LocalTime>) {
        for (rule, timed) in &mut self.timed {
            let Some(local) = local else {
                timed.lose_sight();
                continue;
            };
            let due = timed.tick(local, |name| {
                let slot = self.devices.iter().find(|slot| *slot.name == *name)?;
                slot.is_on(now)
            });
            let on = timed.turns_on();
            let (turn, is) = if on { ("on", "off") } else { ("off", "on") };
            for name in due.missed {
                log(format_args!(
                    "{rule}: gave up on {name} for today: it wasn't seen to turn {turn}"
                ));
                if !on {
                    self.warnings.tell(Warning::StillOn, &name, false);
                }
            }
            for name in due.still_on {
                log(format_args!(
                    "{rule}: {name} is on, and nobody was there to turn it off at its time"
                ));
                self.warnings.tell(Warning::StillOn, &name, false);
            }
            for (name, setting) in due.orders {
                log(format_args!(
                    "{rule}: turning {turn} {name}: it is {is}, and it is time"
                ));
                let mut slots = self.devices.iter();
                let Some(slot) = slots.find(|slot| slot.name == name) else {
                    continue;
                };
                slot.obey(rule, setting, is, self.sleeps);
            }
        }
    }

    fn heats_again(&mut self, now: Duration) {
        for (rule, heats) in &mut self.heats_again {
            let name = Arc::clone(heats.plug());
            let mut slots = self.devices.iter();
            let Some(slot) = slots.find(|slot| slot.name == name) else {
                continue;
            };
            let act = heats.tick(now, slot.is_on(now));
            let why = "it started to heat again";
            slot.turn_off(rule, act, why, self.sleeps, &self.warnings);
        }
    }

    fn on_too_long(&mut self, now: Duration) {
        for (rule, too_long) in &mut self.on_too_long {
            let name = Arc::clone(too_long.device());
            let mut slots = self.devices.iter();
            let Some(slot) = slots.find(|slot| slot.name == name) else {
                continue;
            };
            let act = too_long.tick(now, slot.is_on(now));
            let why = "it has been on for too long";
            slot.turn_off(rule, act, why, self.sleeps, &self.warnings);
        }
    }
}

impl Slot {
    fn device(&self, now: Duration) -> Device {
        let mut device = Device {
            name: Arc::clone(&self.name),
            label: Arc::clone(&self.told.label),
            room: self.told.room.clone(),
            state: State::unknown(self.told.kind()),
            may_not_hold_door: false,
            alert: None,
            look: Look::default(),
            door: self.told.door.clone(),
        };
        match &self.known {
            What::Ordinary(latest) => device.state = latest.get(now).unwrap_or(device.state),
            What::Door(latest) => device.state = State::Door(latest.get(now)),
            What::Goal(keeper) => device.state = keeper.state(now),
            What::Lock(lock) => {
                let bolt = lock.keeper.bolt();
                device.may_not_hold_door = bolt == Bolt::Locked && lock.keeper.may_lean_on_bolt();
                device.state = State::Lock(if device.may_not_hold_door {
                    Bolt::Unlocked
                } else {
                    bolt
                });
                device.alert = lock.keeper.alert();
                device.look = lock.keeper.needs_a_look();
            }
        }
        device
    }

    /// Whether a fan, a light or a plug is on, and how old that is.
    fn is_on(&self, now: Duration) -> Option<timed::Known> {
        let What::Ordinary(latest) = &self.known else {
            return None;
        };
        Some(timed::Known {
            on: latest.get(now)?.is_on()?,
            age: now.saturating_sub(latest.at()),
        })
    }

    /// Does what a rule says that turns this device off.
    fn turn_off(
        &self,
        rule: &Arc<str>,
        act: Option<TurnOff>,
        why: &str,
        sleeps: u64,
        warnings: &Warnings,
    ) {
        let name = &self.name;
        match act {
            Some(TurnOff::Order(setting)) => {
                log(format_args!("{rule}: turning off {name}: {why}"));
                self.obey(rule, setting, "on", sleeps);
            }
            Some(TurnOff::GiveUp) => {
                log(format_args!(
                    "{rule}: gave up on {name}: it wasn't seen to turn off"
                ));
                warnings.tell(Warning::StillOn, name, false);
            }
            None => {}
        }
    }

    /// Sends a rule's order. `is`: how the device stays when it doesn't work.
    fn obey(&self, rule: &Arc<str>, setting: Setting, is: &'static str, sleeps: u64) {
        let (answer, answered) = oneshot::channel();
        let job = SetJob::new(setting, sleeps, answer);
        let _ = self.jobs.try_send(Job::Set(job));
        let (rule, name) = (Arc::clone(rule), Arc::clone(&self.name));
        tokio::spawn(async move {
            if let Err(why) = wait(answered).await {
                log(format_args!("{rule}: {name} may still be {is}: {why}"));
            }
        });
    }

    /// Something was heard from it. `true`: after it had been quiet for too long.
    fn is_heard(&mut self, now: Duration, at: Duration) -> bool {
        self.listening.as_mut().is_some_and(|listening| {
            listening.heard = listening.heard.max(at);
            // A program can send again what it remembers. That is no sign of the sensor.
            !listening.is_quiet(now) && std::mem::take(&mut listening.told)
        })
    }

    /// `true` once, when a leak sensor has said nothing for too long. After a start or a sleep it
    /// gets the whole time again.
    fn went_quiet(&mut self, now: Duration) -> bool {
        self.listening.as_mut().is_some_and(|listening| {
            listening.is_quiet(now) && !std::mem::replace(&mut listening.told, true)
        })
    }

    /// Never about a door, or about where the bolt is: that would tell who is home.
    ///
    /// Everything that goes wrong is told when it begins, whatever else is still wrong. And as long as
    /// the door isn't known to be locked, it is told again and again.
    fn warn(&mut self, now: Duration, new: &Device, warnings: &Warnings) {
        let What::Lock(lock) = &mut self.known else {
            return;
        };
        let (old, look) = (self.told.look, new.look);
        let begins = new.alert.is_some() && new.alert != self.told.alert
            || look.lock_failed && !old.lock_failed
            || look.too_long && !old.too_long;
        let needs_a_look = look != Look::default();
        let again = |at| needs_a_look && now.saturating_sub(at) >= WARN_AGAIN;
        if std::mem::take(&mut lock.failed) || begins || lock.warned.is_some_and(again) {
            lock.warned = Some(now);
            warnings.tell(Warning::Lock, &self.name, false);
        } else if new.alert.is_none()
            && !needs_a_look
            && !lock.keeper.may_lean_on_bolt()
            && lock.warned.take().is_some()
        {
            warnings.tell(Warning::Lock, &self.name, true);
        }
    }

    /// Only what somebody may have to look at. When a door opens is nobody's business.
    fn log_change(&self, new: &Device) {
        let name = &self.name;
        let log = if new.kind() == Kind::Lock {
            record
        } else {
            log
        };
        if new.state.is_unknown() {
            log(format_args!("{name}: the state isn't known any more"));
        } else if self.told.state.is_unknown() {
            log(format_args!("{name}: the state is known"));
        }
        if new.alert != self.told.alert {
            match new.alert {
                Some(Alert::Jammed) => log(format_args!("ALERT {name}: the bolt is jammed")),
                Some(Alert::NotLocking) => log(format_args!(
                    "ALERT {name}: auto-lock gave up, and nobody saw it lock"
                )),
                None => log(format_args!("{name}: the alert is over")),
            }
        }
        let (old, look) = (self.told.look, new.look);
        if look.lock_failed && !old.lock_failed {
            log(format_args!(
                "ALERT {name}: a person asked to lock it, and nobody saw it lock"
            ));
        }
        if look.too_long && !old.too_long {
            log(format_args!(
                "ALERT {name}: the door wasn't known to be locked for too long"
            ));
        }
        if look == Look::default() && old != look {
            log(format_args!("{name}: the door is known to be locked again"));
        }
    }

    /// Passes an event to the keeper of the lock and does what it says. Nothing happens for
    /// other devices. `person` goes with their order.
    fn lock_event(&mut self, now: Duration, event: Event, mut person: Option<Person>) {
        let What::Lock(lock) = &mut self.known else {
            return;
        };
        let name = &self.name;
        if let Some(sent) = &mut lock.sent
            && sent.drops_late_unlock(now)
        {
            record(format_args!(
                "order: {name}: stopped, because the driver didn't take it in time"
            ));
            if let Some(answer) = sent.answer.take() {
                let _ = answer.send(Err(SendError::Offline));
            }
        }
        for act in lock.keeper.step(now, event) {
            match act {
                Act::Move(order) => {
                    // A person's order comes with somebody who waits for the answer.
                    let person = person.take();
                    let given = person.as_ref().map_or(now, |person| person.came.at);
                    if person.is_none() {
                        record(format_args!(
                            "auto-lock: locking {name}, try {}: {} was closed and the bolt \
                             unlocked for the whole delay",
                            lock.keeper.tries(),
                            lock.door,
                        ));
                    }
                    lock.sent = Some(Sent {
                        turn: order.turn(),
                        order: Some(order),
                        given,
                        by_rule: person.is_none(),
                        answer: person.map(|person| person.answer),
                    });
                    // When it is full, the driver comes for an order anyway, and gets this one.
                    let _ = self.jobs.try_send(Job::Bolt(BoltJob(())));
                }
                Act::End(outcome) => {
                    let Some(sent) = lock.sent.take() else {
                        continue;
                    };
                    let mut result = result(outcome);
                    if sent.turn == Turn::Lock && !sent.by_rule {
                        if result.is_ok() && lock.keeper.may_lean_on_bolt() {
                            result = Err(SendError::UnlockFirst);
                        }
                        lock.failed |= !matches!(result, Ok(()) | Err(SendError::Replaced));
                    }
                    let what = match result {
                        Err(SendError::UnlockFirst) => "the door may only lean on its bolt",
                        _ => describe(outcome),
                    };
                    let who = match sent.answer {
                        Some(answer) => {
                            // An error only means that nobody waits any more.
                            let _ = answer.send(result);
                            "order"
                        }
                        None if sent.by_rule => "auto-lock",
                        // It was too late, and that was said.
                        None => continue,
                    };
                    record(format_args!("{who}: {name}: {what}"));
                }
                Act::Refuse => {
                    record(format_args!(
                        "order: {name}: refused, because the door is open"
                    ));
                    if let Some(person) = person.take() {
                        let _ = person.answer.send(Err(SendError::DoorOpen));
                    }
                }
            }
        }
    }

    /// Whether this order is refused and changes nothing: it is to turn an alarm on, and that one rings.
    fn refuses(&self, now: Duration, order: &Allowed) -> bool {
        match (&self.known, order) {
            (What::Goal(keeper), Allowed::Goal(order)) => keeper.refuses(now, order.goal()),
            _ => false,
        }
    }

    /// The same as [`Slot::lock_event`] for a garage door or an alarm.
    fn goal_event(&mut self, now: Duration, event: goal::Event<Waits>) {
        let What::Goal(keeper) = &mut self.known else {
            return;
        };
        let is_order = matches!(event, goal::Event::Person { .. });
        for (Waits { answer, log }, end) in keeper.step(now, event) {
            let (what, result) = match end {
                End::Done => ("done", Ok(())),
                End::Replaced => (
                    "stopped, because a person gave an order",
                    Err(SendError::Replaced),
                ),
                End::NotSent => (
                    "stopped, because the driver didn't take it in time",
                    Err(SendError::Offline),
                ),
                End::NotConfirmed => (
                    "the device didn't say that it is done",
                    Err(SendError::NotConfirmed),
                ),
                End::Rings => (IT_RINGS, Err(SendError::Ringing)),
            };
            log(format_args!("order: {}: {what}", self.name));
            // An error only means that nobody waits any more.
            let _ = answer.send(result);
        }
        if is_order {
            // When it is full, the driver comes for an order anyway, and gets this one.
            let _ = self.jobs.try_send(Job::Goal(GoalJob(())));
        }
    }
}

const IT_RINGS: &str = "refused, because it is ringing";

/// Where the lines about a person's order go. One to turn an alarm on needs no PIN, so it comes as often as somebody
/// likes, and must not take the room that is kept for the lock.
fn log_for(order: &Allowed) -> fn(fmt::Arguments<'_>) {
    match order {
        Allowed::Goal(order) if order.goal() == Goal::AlarmOn => log,
        _ => record,
    }
}

/// What somebody ordered, for the log.
const fn verb(order: &Allowed) -> &'static str {
    match order {
        Allowed::Set(_) => "change",
        Allowed::Bolt(order) => match order.turn() {
            Turn::Lock => "lock",
            Turn::Unlock => "unlock",
        },
        Allowed::Goal(order) => match order.goal() {
            Goal::GarageOpen => "open",
            Goal::AlarmOn => "turn on",
            Goal::AlarmOff => "turn off",
        },
    }
}

const fn result(outcome: Outcome) -> Result<(), SendError> {
    match outcome {
        Outcome::Done => Ok(()),
        Outcome::Jammed => Err(SendError::Jammed),
        Outcome::DoorNotClosed => Err(SendError::DoorOpen),
        Outcome::Replaced => Err(SendError::Replaced),
        Outcome::NotConfirmed | Outcome::Forgotten => Err(SendError::NotConfirmed),
    }
}

const fn describe(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Jammed => "stopped, because the bolt jammed",
        Outcome::DoorNotClosed => "stopped, because the door isn't known to be closed any more",
        Outcome::Replaced => "stopped, because a person gave an order",
        Outcome::NotConfirmed => "the lock didn't say that it is done",
        Outcome::Forgotten => "stopped, because the clock jumped",
    }
}

async fn wait(answered: oneshot::Receiver<Result<(), SendError>>) -> Result<(), SendError> {
    match timeout(ANSWER_WITHIN, answered).await {
        Ok(Ok(result)) => result,
        // The driver dropped it.
        Ok(Err(_)) => Err(SendError::Failed),
        Err(_) => Err(SendError::NotConfirmed),
    }
}

/// In tests it follows the pretend steady clock. Otherwise every step of that would look like a
/// wall clock that was set back. So no test notices if the service stops asking the real one.
fn wall_clock(start: Instant) -> SystemTime {
    if cfg!(test) {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000) + start.elapsed()
    } else {
        SystemTime::now()
    }
}

fn local_time(zone: &TimeZone) -> LocalTime {
    let now = ZonedDateTime::new(Timestamp::now(), zone.clone());
    let day = now.date().duration_since(date(1970, 1, 1)).as_hours() / 24;
    let part = |value: i8| u32::try_from(value).unwrap_or_default();
    LocalTime {
        day,
        second: part(now.hour()) * 3600 + part(now.minute()) * 60 + part(now.second()),
    }
}

/// The house as one caller sees it. This is all a front end gets, so what the caller may not see
/// or do is the same everywhere. Cheap to clone, and fine to use from any task.
#[derive(Clone)]
pub struct Front {
    hub: Hub,
    caller: Arc<Caller>,
    changes: broadcast::Sender<Device>,
}

impl Front {
    fn slot<'a>(&self, core: &'a mut Core, name: &str) -> Result<&'a mut Slot, SendError> {
        if !self.caller.includes(name) {
            return Err(SendError::NoSuchDevice);
        }
        core.slot(name).ok_or(SendError::NoSuchDevice)
    }

    /// Whether this caller has this right.
    #[must_use]
    pub fn may(&self, permission: Permission) -> bool {
        self.caller.may(permission)
    }

    /// Whoever may not hears what they hear about nothing.
    fn may_or_nothing(&self, permission: Permission) -> Result<(), SendError> {
        let may = self.may(permission);
        may.then_some(()).ok_or(SendError::NoSuchDevice)
    }

    /// Every device this caller may see, in the order of the settings.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        self.visible(&self.hub.core())
    }

    fn visible(&self, core: &Core) -> Vec<Device> {
        let told = core.devices.iter().map(|slot| &slot.told);
        told.filter_map(|device| device.seen_by(&self.caller))
            .collect()
    }

    /// One device. `None` also when this caller may not see it.
    #[must_use]
    pub fn device(&self, name: &str) -> Option<Device> {
        let mut core = self.hub.core();
        self.slot(&mut core, name).ok()?.told.seen_by(&self.caller)
    }

    /// What kind of device this is, for a caller who may see it or control it.
    #[must_use]
    pub fn kind(&self, name: &str) -> Option<Kind> {
        let kind = self.slot(&mut self.hub.core(), name).ok()?.told.kind();
        self.caller.reaches(kind).then_some(kind)
    }

    /// Sends a command and waits until the device says it is done: a few seconds for a lock, a garage door or
    /// an alarm, and up to 20 when it doesn't answer. By then the new state is known.
    ///
    /// The command goes out at the first poll. Dropping the future after that only stops the
    /// waiting, not the command.
    ///
    /// # Errors
    /// When the caller may not, or the device doesn't.
    pub async fn send(&self, name: &str, command: Command) -> Result<(), SendError> {
        let (answer, answered) = oneshot::channel();
        let ordinary = self.hub.with(|core, now| {
            let sleeps = core.sleeps;
            let slot = self.slot(core, name)?;
            match self.caller.allow(slot.told.kind(), command) {
                Ok(Allowed::Set(Setting::Light {
                    brightness: Some(_),
                    ..
                })) if !slot.dimmable => Err(SendError::WrongKind),
                Ok(Allowed::Set(setting)) => {
                    let job = SetJob::new(setting, sleeps, answer);
                    let sent = slot.jobs.try_send(Job::Set(job));
                    for (rule, timed) in &mut core.timed {
                        if timed.overruled(name) {
                            log(format_args!(
                                "{rule}: leaving {name} alone today, because somebody gave it an order"
                            ));
                        }
                    }
                    for (rule, heats) in &mut core.heats_again {
                        if **heats.plug() == *name && heats.overruled(now) {
                            log(format_args!(
                                "{rule}: leaving {name} alone, because somebody gave it an order"
                            ));
                        }
                    }
                    for (rule, too_long) in &mut core.on_too_long {
                        if **too_long.device() == *name && too_long.overruled(now, setting) {
                            log(format_args!(
                                "{rule}: leaving {name} on for now, because somebody gave it an order"
                            ));
                        }
                    }
                    sent.map_err(|_| SendError::Failed)?;
                    Ok(true)
                }
                Ok(order @ (Allowed::Bolt(_) | Allowed::Goal(_))) => {
                    let log = log_for(&order);
                    log(format_args!("{}: {} {name}", self.caller.name(), verb(&order)));
                    // Before it counts as the newest one: a parent's PIN goes on.
                    if slot.refuses(now, &order) {
                        log(format_args!("order: {name}: {IT_RINGS}"));
                        return Err(SendError::Ringing);
                    }
                    let came = core.comes(now, name);
                    core.pass_on(now, name, order, Person { came, answer });
                    Ok(false)
                }
                Err(denied) => Err(denied.into()),
            }
        })?;
        if ordinary {
            wait(answered).await
        } else {
            // The keeper ends every order in time.
            answered.await.unwrap_or(Err(SendError::NotConfirmed))
        }
    }

    /// Changes the world around a pretend device. The caller needs its own permission for that.
    ///
    /// # Errors
    /// When the caller may not, or it makes no sense for this device.
    pub fn pretend(&self, name: &str, what: Pretend) -> Result<(), SendError> {
        let mut core = self.hub.core();
        let slot = self.slot(&mut core, name)?;
        let kind = slot.told.kind();
        if !self.caller.reaches(kind) {
            Err(SendError::NoSuchDevice)
        } else if !self.caller.may(Permission::Pretend) {
            Err(SendError::Forbidden)
        } else if !what.fits(kind) {
            Err(SendError::WrongKind)
        } else {
            slot.world.try_send(what).map_err(|_| SendError::Failed)
        }
    }

    fn subscribe(&self, core: &Core) -> (Vec<Device>, broadcast::Receiver<Device>) {
        // Listen and look under one lock. No change can fall in between or come twice.
        let listen = self.changes.subscribe();
        (self.visible(core), listen)
    }

    /// A caller can always come back, even when its old connection still looks alive.
    pub(crate) fn stream(&self) -> Result<Stream, SendError> {
        if !self.caller.may(Permission::Read) {
            return Err(SendError::Forbidden);
        }
        let mut core = self.hub.core();
        let streams = core
            .streams
            .entry(Arc::clone(self.caller.name()))
            .or_default();
        streams.retain(|end| !end.is_closed());
        if streams.len() >= STREAMS_PER_CALLER {
            streams.pop_front();
        }
        let (end, replaced) = oneshot::channel();
        streams.push_back(end);
        let (first, changes) = self.subscribe(&core);
        Ok(Stream {
            first,
            changes,
            replaced,
        })
    }

    /// First every device as it is now, then each change.
    #[must_use]
    pub fn changes(&self) -> Changes {
        let (first, listen) = self.subscribe(&self.hub.core());
        Changes {
            first: first.into(),
            listen,
            front: self.clone(),
            told: Vec::new(),
        }
    }
}

/// Network readers start again with the whole list after a gap or a replacement.
pub(crate) struct Stream {
    pub first: Vec<Device>,
    pub changes: broadcast::Receiver<Device>,
    pub replaced: oneshot::Receiver<()>,
}

/// The devices one caller may see, as they change.
pub struct Changes {
    front: Front,
    first: VecDeque<Device>,
    listen: broadcast::Receiver<Device>,
    /// What this reader heard last about each device, so that it never hears the same again, even
    /// when it was too slow.
    told: Vec<Device>,
}

impl Changes {
    /// Waits for the next change and returns the whole device. Someone who reads slowly may miss
    /// steps in between, but never the last state. Safe to use in `select!`.
    pub async fn next(&mut self) -> Device {
        loop {
            let device = match self.first.pop_front() {
                Some(device) => device,
                None => match self.listen.recv().await {
                    Ok(device) => device,
                    // Too slow. Skip what is left and start again from how things are now.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let told = std::mem::take(&mut self.told);
                        *self = self.front.changes();
                        self.told = told;
                        continue;
                    }
                    // Can't happen while there is a front, which keeps the hub alive.
                    Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
                },
            };
            match self.told.iter_mut().find(|told| told.name == device.name) {
                Some(told) if *told == device => continue,
                Some(told) => *told = device.clone(),
                None => self.told.push(device.clone()),
            }
            return device;
        }
    }
}

#[cfg(test)]
mod tests {
    use rules::Bolt;
    use tokio::time::advance;

    use super::*;

    #[test]
    fn without_a_key_or_a_list_only_apple_home_gets_its_devices() {
        let example = include_str!("../../../examples/tide-cottage.toml");
        let settings = example.replace("homekit_id = 2\n", "");
        let settings =
            format!("{settings}\n[[callers]]\nname = \"guest\"\nmay = [\"read\", \"control\"]");
        let (hub, _) = Hub::new(Settings::parse(&settings).unwrap());
        let guest = hub.front("guest").unwrap();
        assert!(guest.devices().is_empty());
        assert_eq!(guest.kind("gull-fan"), None);
        let apple = hub.front("homekit").unwrap();
        assert_eq!(apple.kind("gull-fan"), None);
        assert_eq!(apple.kind("porthole-fan"), Some(Kind::Fan));
    }

    // The bolt may be silent for longer than the door, so that a mix-up of the two is noticed.
    const HOUSE: &str = r#"
        listen = "127.0.0.1:0"
        devices = [
            { name = "sea-door", kind = "door", silent_after_minutes = 5 },
            { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 8, pretend = true },
        ]
        auto_lock = [{ lock = "sea-bolt", delay_minutes = 10 }]
        callers = [
            { name = "captain", devices = "all", may = ["read", "lock", "unlock"] },
            { name = "guest", devices = "all", may = ["read", "control"] },
            { name = "button", devices = "all", may = ["control", "lock"] },
        ]
    "#;
    const NOON: LocalTime = LocalTime {
        day: 1,
        second: 12 * 3600,
    };

    /// The test plays both drivers.
    struct House {
        hub: Hub,
        door: Link,
        bolt: Driver,
    }

    impl House {
        fn new() -> Self {
            let (hub, drivers) = Hub::new(Settings::parse(HOUSE).unwrap());
            let [door, bolt] = drivers.try_into().ok().unwrap();
            let door = door.link;
            Self { hub, door, bolt }
        }

        /// Lets this many minutes pass, with a report from both every minute.
        async fn quiet_minutes(&self, minutes: u32) {
            for _ in 0..minutes {
                self.door.report(State::Door(Door::Closed));
                self.bolt.link.report(State::Lock(Bolt::Unlocked));
                for _ in 0..60 {
                    advance(TICK).await;
                    self.hub.tick(NOON);
                }
            }
        }

        fn order(&mut self) -> Option<BoltJob> {
            match self.bolt.jobs.try_recv() {
                Ok(Job::Bolt(job)) => Some(job),
                _ => None,
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn auto_lock_reaches_the_lock_only_after_the_delay() {
        let mut house = House::new();
        house.quiet_minutes(9).await;
        assert!(house.order().is_none());
        house.quiet_minutes(1).await;
        assert_eq!(
            house.order().unwrap().take(&house.bolt.link),
            Some(Turn::Lock)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_order_on_its_way_is_worth_nothing_once_the_door_opens() {
        for gone in [Some(State::Door(Door::Open)), None] {
            let mut house = House::new();
            house.quiet_minutes(10).await;
            let order = house.order().unwrap();
            match gone {
                Some(open) => house.door.report(open),
                None => house.door.lost(),
            }
            assert_eq!(order.take(&house.bolt.link), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_door_sensor_stops_an_order_and_auto_lock() {
        let mut house = House::new();
        house.quiet_minutes(4).await;
        // From here only the bolt reports, for far longer than the delay.
        for _ in 0..60 {
            house.bolt.link.report(State::Lock(Bolt::Unlocked));
            advance(Duration::from_secs(60)).await;
            house.hub.tick(NOON);
        }
        assert!(house.order().is_none());
        let front = house.hub.front("captain").unwrap();
        let door = front.device("sea-door").unwrap();
        assert_eq!(door.state, State::Door(Door::Unknown));
    }

    #[tokio::test(start_paused = true)]
    async fn a_door_report_from_before_the_start_is_worth_nothing() {
        advance(Duration::from_secs(3600)).await;
        let old = Instant::now();
        advance(Duration::from_secs(3600)).await;
        let mut house = House::new();
        house.door.report_at(State::Door(Door::Closed), Some(old));
        let front = house.hub.front("captain").unwrap();
        let door = front.device("sea-door").unwrap();
        assert_eq!(door.state, State::Door(Door::Unknown));
        assert!(house.order().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_order_is_worth_nothing_once_the_door_report_is_too_old() {
        for (more, counts) in [(1, true), (3, false)] {
            let mut house = House::new();
            // The door's last report is 298 seconds old when auto-lock acts. The limit is 300.
            for second in 0..600 {
                if [0, 100, 200, 302].contains(&second) {
                    house.door.report(State::Door(Door::Closed));
                }
                if second % 60 == 0 {
                    house.bolt.link.report(State::Lock(Bolt::Unlocked));
                }
                advance(TICK).await;
                house.hub.tick(NOON);
            }
            let order = house.order().unwrap();
            // No tick comes in between.
            advance(Duration::from_secs(more)).await;
            assert_eq!(order.take(&house.bolt.link).is_some(), counts);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_sleep_an_order_is_worth_nothing_even_before_the_next_tick() {
        let mut house = House::new();
        house.quiet_minutes(10).await;
        let order = house.order().unwrap();
        // The computer slept for an hour: only the wall clock went on.
        house.hub.core().last.1 -= Duration::from_secs(3600);
        assert_eq!(order.take(&house.bolt.link), None);
        let front = house.hub.front("captain").unwrap();
        let door = front.device("sea-door").unwrap();
        assert_eq!(door.state, State::Door(Door::Unknown));

        // The delay starts again, too.
        house.quiet_minutes(9).await;
        assert!(house.order().is_none());
        house.quiet_minutes(1).await;
        assert!(house.order().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_guest_cant_tell_that_something_hidden_changed() {
        let house = House::new();
        let mut guest = house.hub.front("guest").unwrap().changes();
        assert_eq!(guest.next().await.state, State::Door(Door::Unknown));
        house.door.report(State::Door(Door::Open));
        house.door.report(State::Door(Door::Closed));
        for _ in 0..WAITING_CHANGES {
            house.bolt.link.report(State::Lock(Bolt::Locked));
            house.bolt.link.report(State::Lock(Bolt::Unlocked));
        }
        // The guest hears every step of the door, as if the lock had said nothing.
        assert_eq!(guest.next().await.state, State::Door(Door::Open));
        assert_eq!(guest.next().await.state, State::Door(Door::Closed));
        assert!(timeout(TICK, guest.next()).await.is_err());

        // Too slow for the door itself: still no repeat.
        for _ in 0..WAITING_CHANGES {
            house.door.report(State::Door(Door::Open));
            house.door.report(State::Door(Door::Closed));
        }
        assert!(timeout(TICK, guest.next()).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn who_may_not_read_hears_of_no_change() {
        let house = House::new();
        let mut button = house.hub.front("button").unwrap().changes();
        house.door.report(State::Door(Door::Closed));
        house.bolt.link.report(State::Lock(Bolt::Locked));
        assert!(timeout(TICK, button.next()).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_person_gets_an_answer_and_the_door_can_stop_the_order() {
        let mut house = House::new();
        let front = house.hub.front("captain").unwrap();
        let lock = || {
            let front = front.clone();
            tokio::spawn(async move { front.send("sea-bolt", Command::Turn(Turn::Lock)).await })
        };

        // Nobody knows about the door: a person may still lock.
        let answer = lock();
        tokio::task::yield_now().await;
        let order = house.order().unwrap();
        advance(TICK).await;
        assert_eq!(order.take(&house.bolt.link), Some(Turn::Lock));
        advance(TICK).await;
        house.bolt.link.report(State::Lock(Bolt::Locked));
        assert_eq!(answer.await.unwrap(), Ok(()));

        // The door opens while the order is on its way.
        let answer = lock();
        tokio::task::yield_now().await;
        let order = house.order().unwrap();
        house.door.report(State::Door(Door::Open));
        assert_eq!(order.take(&house.bolt.link), None);
        assert_eq!(answer.await.unwrap(), Err(SendError::DoorOpen));

        // And while it is open, no order leaves at all.
        assert_eq!(lock().await.unwrap(), Err(SendError::DoorOpen));
        assert!(house.order().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_person_is_never_told_that_a_failed_order_worked() {
        let mut house = House::new();
        let front = house.hub.front("captain").unwrap();
        let unlock = || {
            let front = front.clone();
            tokio::spawn(async move { front.send("sea-bolt", Command::Turn(Turn::Unlock)).await })
        };

        let answer = unlock();
        tokio::task::yield_now().await;
        house.order().unwrap().take(&house.bolt.link);
        advance(TICK).await;
        house.bolt.link.report(State::Lock(Bolt::Jammed));
        assert_eq!(answer.await.unwrap(), Err(SendError::Jammed));

        // Somebody else gives a newer order, and the lock never says anything about that one.
        let replaced = unlock();
        tokio::task::yield_now().await;
        let answer = unlock();
        assert_eq!(replaced.await.unwrap(), Err(SendError::Replaced));
        while let Some(order) = house.order() {
            order.take(&house.bolt.link);
        }
        advance(Duration::from_secs(20)).await;
        house.hub.tick(NOON);
        assert_eq!(answer.await.unwrap(), Err(SendError::NotConfirmed));
    }

    #[tokio::test(start_paused = true)]
    async fn changes_leave_out_the_lock_for_a_guest_and_end_with_the_last_state() {
        let house = House::new();
        let mut guest = house.hub.front("guest").unwrap().changes();
        let mut captain = house.hub.front("captain").unwrap().changes();
        assert_eq!(guest.next().await.state, State::Door(Door::Unknown));
        house.bolt.link.report(State::Lock(Bolt::Locked));
        house.door.report(State::Door(Door::Closed));
        assert_eq!(guest.next().await.state, State::Door(Door::Closed));

        // More than the captain can keep up with.
        for _ in 0..WAITING_CHANGES {
            house.bolt.link.report(State::Lock(Bolt::Locked));
            house.bolt.link.report(State::Lock(Bolt::Unlocked));
        }
        let mut bolt = None;
        while let Ok(device) = timeout(TICK, captain.next()).await {
            if let State::Lock(state) = device.state {
                bolt = Some(state);
            }
        }
        assert_eq!(bolt, Some(Bolt::Unlocked));
    }

    #[tokio::test(start_paused = true)]
    async fn a_sleep_of_seconds_is_noticed_and_so_is_a_clock_that_was_set_back() {
        let (short, back) = (Duration::from_secs(5), Duration::from_secs(3600));
        for slept in [true, false] {
            let mut house = House::new();
            house.quiet_minutes(10).await;
            let order = house.order().unwrap();
            // On the wall clock 5 seconds more have passed than on the steady one, or it woke up with
            // a clock that is an hour behind.
            if slept {
                house.hub.core().last.1 -= short;
            } else {
                house.hub.core().last.1 += back;
            }
            assert_eq!(order.take(&house.bolt.link), None);
        }
    }

    /// Whichever way somebody asks first, before any tick or report.
    #[tokio::test(start_paused = true)]
    async fn who_asks_first_after_a_sleep_or_a_hang_hears_nothing_too_old() {
        const HOUSE: &str = r#"
            listen = "127.0.0.1:0"
            devices = [
                { name = "sea-door", kind = "door", silent_after_minutes = 5 },
                { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true },
                { name = "sea-garage", kind = "garage", silent_after_minutes = 5, pretend = true },
                { name = "sea-alarm", kind = "alarm", silent_after_minutes = 5, pretend = true },
            ]
            callers = [{ name = "captain", devices = "all", may = ["read", "see_lock", "see_garage", "see_alarm"] }]
        "#;
        let ways: [fn(&Front) -> Vec<Device>; 5] = [
            Front::devices,
            |front| vec![front.device("sea-bolt").unwrap()],
            |front| vec![front.device("sea-garage").unwrap()],
            |front| front.stream().unwrap().first,
            |front| front.changes().first.into(),
        ];
        for (way, ask) in ways.into_iter().enumerate() {
            for what in ["slept", "set back", "hung"] {
                let (hub, drivers) = Hub::new(Settings::parse(HOUSE).unwrap());
                let front = hub.front("captain").unwrap();
                hub.tick(NOON);
                for (driver, state) in drivers.iter().zip([
                    State::Door(Door::Closed),
                    State::Lock(Bolt::Locked),
                    State::Garage(rules::Garage::Closed),
                    State::Alarm(rules::Alarm::Off),
                ]) {
                    driver.link.report(state);
                }
                assert!(ask(&front).iter().all(|it| !it.state.is_unknown()));
                match what {
                    "slept" => hub.core().last.1 -= Duration::from_secs(3600),
                    "set back" => hub.core().last.1 += Duration::from_secs(3600),
                    // Only what is too old by now is unknown then.
                    _ => advance(Duration::from_secs(5 * 60 + 1)).await,
                }
                for device in ask(&front) {
                    assert!(device.state.is_unknown(), "{what} {way} {device:?}");
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlock_that_nobody_confirms_ends_an_older_locked() {
        let mut house = House::new();
        let front = house.hub.front("captain").unwrap();
        let is = |bolt| front.device("sea-bolt").unwrap().state == State::Lock(bolt);
        house.door.report(State::Door(Door::Closed));
        let earlier = Instant::now();
        advance(TICK).await;
        house.bolt.link.report(State::Lock(Bolt::Locked));
        let asks = house.hub.front("captain").unwrap();
        let unlock = Command::Turn(Turn::Unlock);
        let answer = tokio::spawn(async move { asks.send("sea-bolt", unlock).await });
        tokio::task::yield_now().await;
        let order = house.order().unwrap();
        assert!(is(Bolt::Locked), "the bolt never heard of it yet");
        let mut changes = front.changes();
        while timeout(TICK, changes.next()).await.is_ok() {}

        // From here on, the bolt may be in, and somebody who listens hears so at once.
        assert_eq!(order.take(&house.bolt.link), Some(Turn::Unlock));
        assert!(is(Bolt::Unknown));
        let heard = timeout(TICK, changes.next()).await.unwrap();
        assert_eq!(heard.state, State::Lock(Bolt::Unknown));
        let late = State::Lock(Bolt::Locked);
        house.bolt.link.report_at(late, Some(earlier + TICK));
        assert!(is(Bolt::Unknown), "it came late, from before the order");
        advance(CONFIRM_WITHIN).await;
        house.hub.tick(NOON);
        assert_eq!(answer.await.unwrap(), Err(SendError::NotConfirmed));
        assert!(is(Bolt::Unknown));
        house.bolt.link.report(State::Lock(Bolt::Locked));
        assert!(is(Bolt::Locked));
    }

    // Not with a paused clock: the time has to pass between the report and the look at it.
    #[tokio::test]
    async fn the_first_report_after_a_sleep_counts() {
        let house = House::new();
        house.hub.core().last.1 -= Duration::from_secs(3600);
        house.door.report(State::Door(Door::Open));
        let front = house.hub.front("captain").unwrap();
        let door = front.device("sea-door").unwrap();
        assert_eq!(door.state, State::Door(Door::Open));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlock_isnt_done_by_what_the_lock_said_while_auto_lock_was_locking() {
        for end in [Bolt::Locked, Bolt::Jammed] {
            let mut house = House::new();
            house.quiet_minutes(10).await;
            let auto_lock = house.order().unwrap();
            assert_eq!(auto_lock.take(&house.bolt.link), Some(Turn::Lock));
            // The bolt is moving. Now somebody unlocks.
            advance(Duration::from_millis(300)).await;
            let front = house.hub.front("captain").unwrap();
            let unlock = Command::Turn(Turn::Unlock);
            let answer = tokio::spawn(async move { front.send("sea-bolt", unlock).await });
            tokio::task::yield_now().await;
            // What the lock says until the driver takes that order is about the first one.
            for state in [Bolt::Unlocked, end] {
                advance(Duration::from_millis(600)).await;
                house.bolt.link.report(State::Lock(state));
            }
            tokio::task::yield_now().await;
            assert!(!answer.is_finished());
            let order = house.order().unwrap();
            assert_eq!(order.take(&house.bolt.link), Some(Turn::Unlock));
            advance(Duration::from_millis(1500)).await;
            house.bolt.link.report(State::Lock(Bolt::Unlocked));
            assert_eq!(answer.await.unwrap(), Ok(()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_driver_that_was_busy_gets_only_the_newest_order() {
        let mut house = House::new();
        let turns = [Turn::Unlock, Turn::Lock].into_iter().cycle();
        let mut waiting = Vec::new();
        // One more than the driver's queue holds.
        for turn in turns.take(WAITING_ORDERS + 1) {
            let front = house.hub.front("captain").unwrap();
            let asked = async move { front.send("sea-bolt", Command::Turn(turn)).await };
            waiting.push(tokio::spawn(asked));
            tokio::task::yield_now().await;
        }
        let mut taken = Vec::new();
        while let Some(order) = house.order() {
            taken.extend(order.take(&house.bolt.link));
        }
        assert_eq!(taken, [Turn::Unlock]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlock_that_its_driver_takes_too_late_is_over() {
        // Without a tick in between. Locking may be late.
        for (turn, waits, counts) in [
            (Turn::Unlock, 3, true),
            (Turn::Unlock, 4, false),
            (Turn::Lock, 4, true),
        ] {
            let mut house = House::new();
            let front = house.hub.front("captain").unwrap();
            let asked = async move { front.send("sea-bolt", Command::Turn(turn)).await };
            let answer = tokio::spawn(asked);
            tokio::task::yield_now().await;
            let order = house.order().unwrap();
            advance(Duration::from_secs(waits)).await;
            assert_eq!(order.take(&house.bolt.link), counts.then_some(turn));
            if counts {
                continue;
            }
            assert_eq!(answer.await.unwrap(), Err(SendError::Offline));
            // The next one counts, and only once.
            let front = house.hub.front("captain").unwrap();
            let asked = async move { front.send("sea-bolt", Command::Turn(turn)).await };
            tokio::spawn(asked);
            tokio::task::yield_now().await;
            let order = house.order().unwrap();
            assert_eq!(order.take(&house.bolt.link), Some(turn));
            assert!(house.order().is_none());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlock_right_after_a_sleep_or_a_hang_is_refused_and_a_lock_isnt() {
        // Whether the rules run again first, or the order comes first.
        for (slept, ticks) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut house = House::new();
            house.hub.tick(NOON);
            let front = house.hub.front("captain").unwrap();
            let send = |turn| {
                let front = front.clone();
                let asked = async move { front.send("sea-bolt", Command::Turn(turn)).await };
                tokio::spawn(asked)
            };
            if slept {
                house.hub.core().last.1 -= Duration::from_secs(3600);
            } else {
                advance(Duration::from_secs(4)).await;
            }
            if ticks {
                house.hub.tick(NOON);
            }
            let refused = send(Turn::Unlock).await.unwrap();
            assert_eq!(refused, Err(SendError::AskAgain), "{slept} {ticks}");
            assert!(house.order().is_none());
            send(Turn::Lock);
            tokio::task::yield_now().await;
            let order = house.order().unwrap();
            assert_eq!(order.take(&house.bolt.link), Some(Turn::Lock));

            for _ in 0..2 {
                house.hub.tick(NOON);
                advance(TICK).await;
            }
            send(Turn::Unlock);
            tokio::task::yield_now().await;
            let order = house.order().unwrap();
            assert_eq!(order.take(&house.bolt.link), Some(Turn::Unlock));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn when_a_driver_ends_or_panics_its_devices_are_unknown_at_once() {
        for panics in [true, false] {
            let house = House::new();
            house.door.report(State::Door(Door::Closed));
            house.bolt.link.report(State::Lock(Bolt::Locked));
            let front = house.hub.front("captain").unwrap();
            let links = vec![house.bolt.link.clone(), house.door.clone()];
            let driver = async move { assert!(!panics, "on purpose") };
            assert_eq!(tokio::spawn(drive(links, driver)).await.is_err(), panics);
            // What is left of it still talks.
            house.door.report(State::Door(Door::Closed));
            house.bolt.link.report(State::Lock(Bolt::Locked));
            for device in front.devices() {
                assert!(device.state.is_unknown(), "{device:?}");
            }
        }
        // When the whole service stops, nothing broke.
        let house = House::new();
        house.bolt.link.report(State::Lock(Bolt::Locked));
        let links = vec![house.bolt.link.clone()];
        let driver = tokio::spawn(drive(links, std::future::pending()));
        tokio::task::yield_now().await;
        driver.abort();
        assert!(driver.await.is_err());
        let front = house.hub.front("captain").unwrap();
        let bolt = front.device("sea-bolt").unwrap();
        assert_eq!(bolt.state, State::Lock(Bolt::Locked));
    }

    #[tokio::test(start_paused = true)]
    async fn a_bolt_that_was_out_in_an_open_door_only_looks_locked_after_an_unlock() {
        let mut house = House::new();
        let front = house.hub.front("captain").unwrap();
        house.bolt.link.report(State::Lock(Bolt::Locked));
        for (door, bolt, may_not_hold_door) in [
            (Door::Unknown, Bolt::Locked, false),
            (Door::Closed, Bolt::Locked, false),
            (Door::Open, Bolt::Unlocked, true),
            (Door::Unknown, Bolt::Unlocked, true),
            (Door::Closed, Bolt::Unlocked, true),
        ] {
            house.door.report(State::Door(door));
            let device = front.device("sea-bolt").unwrap();
            let is = (device.state, device.may_not_hold_door);
            assert_eq!(is, (State::Lock(bolt), may_not_hold_door), "{door:?}");
        }
        // An order to lock isn't done then, whatever the lock says. After an unlock, it is.
        for (bolt, ends) in [
            (Bolt::Locked, Err(SendError::UnlockFirst)),
            (Bolt::Unlocked, Ok(())),
        ] {
            house.bolt.link.report(State::Lock(bolt));
            let front = house.hub.front("captain").unwrap();
            let asked = async move { front.send("sea-bolt", Command::Turn(Turn::Lock)).await };
            let answer = tokio::spawn(asked);
            tokio::task::yield_now().await;
            house.order().unwrap().take(&house.bolt.link).unwrap();
            advance(TICK).await;
            house.bolt.link.report(State::Lock(Bolt::Locked));
            assert_eq!(answer.await.unwrap(), ends);
        }
        let bolt = front.device("sea-bolt").unwrap();
        assert_eq!(bolt.state, State::Lock(Bolt::Locked));
    }

    #[tokio::test(start_paused = true)]
    async fn an_ordinary_order_is_over_after_its_time_or_a_sleep() {
        const PLUG: &str = r#"
            listen = "127.0.0.1:0"
            devices = [{ name = "sea-plug", kind = "plug" }]
            callers = [{ name = "captain", devices = "all", may = ["read", "control"] }]
        "#;
        for (waits, sleeps, counts) in [(3, 0, true), (5, 0, false), (1, 3600, false)] {
            let (hub, drivers) = Hub::new(Settings::parse(PLUG).unwrap());
            let mut plug = drivers.into_iter().next().unwrap();
            let front = hub.front("captain").unwrap();
            let on = Command::Set(Setting::Plug { on: true });
            let waiting = tokio::spawn(async move { front.send("sea-plug", on).await });
            tokio::task::yield_now().await;
            advance(Duration::from_secs(waits)).await;
            hub.core().last.1 -= Duration::from_secs(sleeps);
            let Ok(Job::Set(job)) = plug.jobs.try_recv() else {
                panic!("no order")
            };
            assert_eq!(job.take(&plug.link).is_some(), counts, "{waits} {sleeps}");
            if !counts {
                assert_eq!(waiting.await.unwrap(), Err(SendError::Offline));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_ordinary_device_is_known_only_by_its_newest_word_and_not_for_ever() {
        const PLUG: &str = r#"
            listen = "127.0.0.1:0"
            devices = [{ name = "sea-plug", kind = "plug", silent_after_minutes = 2 }]
            callers = [{ name = "captain", devices = "all", may = ["read"] }]
        "#;
        let (hub, drivers) = Hub::new(Settings::parse(PLUG).unwrap());
        let plug = drivers.into_iter().next().unwrap().link;
        let front = hub.front("captain").unwrap();
        let is = |on| front.device("sea-plug").unwrap().state == State::Plug(on);
        let earlier = Instant::now();
        advance(TICK).await;
        plug.report(State::Plug(Some(false)));
        plug.report_at(State::Plug(Some(true)), Some(earlier));
        assert!(is(Some(false)), "an older one came late");

        advance(Duration::from_secs(120)).await;
        hub.tick(NOON);
        assert!(is(Some(false)));
        advance(TICK).await;
        hub.tick(NOON);
        assert!(is(None), "it said nothing for too long");

        plug.report(State::Plug(Some(true)));
        hub.core().last.1 -= Duration::from_secs(3600);
        hub.tick(NOON);
        assert!(is(None), "the computer slept");
    }

    #[tokio::test(start_paused = true)]
    async fn each_lock_follows_its_own_door_and_gets_three_tries() {
        const TWO: &str = r#"
            listen = "127.0.0.1:0"
            devices = [
                { name = "sea-door", kind = "door", silent_after_minutes = 5 },
                { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true },
                { name = "hill-door", kind = "door", silent_after_minutes = 5 },
                { name = "hill-bolt", kind = "lock", door = "hill-door", silent_after_minutes = 5, pretend = true },
            ]
            auto_lock = [
                { lock = "sea-bolt", delay_minutes = 10 },
                { lock = "hill-bolt", delay_minutes = 10 },
            ]
            callers = [{ name = "captain", devices = "all", may = ["read", "lock"] }]
        "#;
        let (hub, drivers) = Hub::new(Settings::parse(TWO).unwrap());
        let [sea_door, mut sea_bolt, hill_door, mut hill_bolt] = drivers.try_into().ok().unwrap();
        let mut orders = 0;
        for second in 0..60 * 60 {
            if second % 60 == 0 {
                sea_door.link.report(State::Door(Door::Closed));
                hill_door.link.report(State::Door(Door::Open));
                // The lock never does what it is told.
                sea_bolt.link.report(State::Lock(Bolt::Unlocked));
                hill_bolt.link.report(State::Lock(Bolt::Unlocked));
            }
            advance(TICK).await;
            hub.tick(NOON);
            if let Ok(Job::Bolt(order)) = sea_bolt.jobs.try_recv() {
                assert_eq!(order.take(&sea_bolt.link), Some(Turn::Lock));
                orders += 1;
            }
            assert!(hill_bolt.jobs.try_recv().is_err(), "its door is open");
        }
        assert_eq!(orders, 3);
        let front = hub.front("captain").unwrap();
        let alert = |name| front.device(name).unwrap().alert;
        assert_eq!(alert("sea-bolt"), Some(Alert::NotLocking));
        assert_eq!(alert("hill-bolt"), None);
    }

    /// A kettle that comes on at 6:30. The test plays its plug.
    struct Kettle {
        hub: Hub,
        plug: Driver,
        second: u32,
    }

    impl Kettle {
        /// Half a minute before the time, and the plug is off.
        async fn new() -> Self {
            const KETTLE: &str = r#"
                listen = "127.0.0.1:0"
                time_zone = "UTC"
                devices = [{ name = "sea-kettle", kind = "plug" }]
                timed = [
                    { name = "sea-early", at = "06:30", turn = "on", devices = ["sea-kettle"] },
                    { name = "sea-late", at = "07:30", turn = "off", devices = ["sea-kettle"] },
                ]
                callers = [
                    { name = "captain", devices = "all", may = ["read", "control"] },
                    { name = "guest", devices = "all", may = ["read"] },
                ]
            "#;
            let (hub, drivers) = Hub::new(Settings::parse(KETTLE).unwrap());
            let plug = drivers.into_iter().next().unwrap();
            let second = 6 * 3600 + 30 * 60 - 30;
            let mut kettle = Self { hub, plug, second };
            kettle.plug.link.report(State::Plug(Some(false)));
            assert_eq!(kettle.run(29).await, []);
            kettle
        }

        /// Lets the seconds pass, and returns the orders of the rules.
        async fn run(&mut self, seconds: u32) -> Vec<Setting> {
            for _ in 0..seconds {
                advance(TICK).await;
                self.second += 1;
                let (day, second) = (1, self.second);
                self.hub.tick(LocalTime { day, second });
            }
            self.orders()
        }

        fn orders(&mut self) -> Vec<Setting> {
            let jobs = std::iter::from_fn(|| self.plug.jobs.try_recv().ok());
            jobs.map(|job| match job {
                Job::Set(job) => job.order.setting,
                _ => panic!("there is no bolt"),
            })
            .collect()
        }
    }

    const ON: Setting = Setting::Plug { on: true };
    const OFF: Setting = Setting::Plug { on: false };

    #[tokio::test(start_paused = true)]
    async fn a_plug_goes_on_and_off_at_its_times() {
        let mut kettle = Kettle::new().await;
        assert_eq!(kettle.run(1).await, [ON]);
        kettle.plug.link.report(State::Plug(Some(true)));
        for _ in 0..59 {
            assert_eq!(kettle.run(60).await, []);
            kettle.plug.link.report(State::Plug(Some(true)));
        }
        assert_eq!(kettle.run(60).await, [OFF]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_on_isnt_repeated_after_a_person_or_the_plug_said_off() {
        let off = Command::Set(OFF);
        for (who, orders) in [
            ("nobody", vec![ON]),
            ("guest", vec![ON]),
            ("captain", vec![]),
        ] {
            let mut kettle = Kettle::new().await;
            assert_eq!(kettle.run(1).await, [ON]);
            if let Some(front) = kettle.hub.front(who) {
                tokio::spawn(async move { front.send("sea-kettle", off).await });
                tokio::task::yield_now().await;
                kettle.orders();
            }
            kettle.run(59).await;
            kettle.plug.link.report(State::Plug(Some(false)));
            assert_eq!(kettle.run(1).await, orders, "{who}");
        }
        // It came on, somebody pressed its button, and all that between two ticks. Or nobody knows.
        for between in [Some(true), None] {
            let mut kettle = Kettle::new().await;
            assert_eq!(kettle.run(1).await, [ON]);
            kettle.plug.link.report(State::Plug(between));
            kettle.run(59).await;
            kettle.plug.link.report(State::Plug(Some(false)));
            assert_eq!(kettle.run(600).await, []);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_on_is_skipped_when_the_clock_jumps_over_its_time_or_isnt_right() {
        // The time that belongs to the tick was read right before the clock jumped, or right after.
        // Or somebody asked for the devices in between, and so noticed the jump before the tick did.
        for (before, asks) in [(0, false), (1, false), (1, true)] {
            let mut kettle = Kettle::new().await;
            kettle.hub.core().last.1 -= Duration::from_secs(3600);
            if asks {
                assert_eq!(kettle.hub.front("captain").unwrap().devices().len(), 1);
            }
            // The old time, from just before the rule's.
            kettle.second -= 10;
            assert_eq!(kettle.run(before).await, []);
            kettle.plug.link.report(State::Plug(Some(false)));
            kettle.second = 6 * 3600 + 30 * 60 + 5;
            assert_eq!(kettle.run(900).await, [], "{before} {asks}");
        }
        let mut kettle = Kettle::new().await;
        kettle.hub.tick(None);
        assert_eq!(kettle.run(900).await, []);
        // "Off" runs after a late start, as long as its ten minutes aren't over.
        for (late, orders) in [(500, vec![OFF]), (601, vec![])] {
            let mut kettle = Kettle::new().await;
            kettle.hub.tick(None);
            kettle.second = 7 * 3600 + 30 * 60 + late;
            kettle.plug.link.report(State::Plug(Some(true)));
            assert_eq!(kettle.run(1).await, orders, "{late}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_plug_that_nobody_was_there_to_turn_off_is_told_once() {
        const HOUSE: &str = r#"
            listen = "127.0.0.1:0"
            time_zone = "UTC"
            devices = [
                { name = "sea-kettle", kind = "plug" },
                { name = "sea-pump", kind = "plug" },
                { name = "sea-fan", kind = "fan" },
            ]
            timed = [
                { name = "sea-early", at = "06:30", turn = "on", devices = ["sea-kettle", "sea-fan"] },
                { name = "sea-late", at = "07:30", turn = "off", devices = ["sea-kettle", "sea-pump", "sea-fan"] },
            ]
            callers = []
        "#;
        let (hub, drivers) = Hub::new(Settings::parse(HOUSE).unwrap());
        let [mut kettle, mut pump, mut fan] = drivers.try_into().ok().unwrap();
        let unread = hub.warn();
        let speed = rules::Level::new(40).unwrap();
        let mut second = 7 * 3600 + 25 * 60;
        // The clock isn't right before 7:40. The kettle says something later than the others.
        for minute in 0..120 {
            pump.link.report(State::Plug(Some(true)));
            let on = Some(rules::Fan { on: true, speed });
            fan.link.report(State::Fan(on));
            if minute >= 30 {
                kettle.link.report(State::Plug(Some(true)));
            }
            if minute == 60 {
                hub.core().last.1 -= Duration::from_secs(3600);
            }
            for _ in 0..60 {
                advance(TICK).await;
                second += 1;
                hub.tick((minute >= 15).then_some(LocalTime { day: 1, second }));
            }
            let told: Vec<_> = unread.take().into_iter().map(|it| it.device).collect();
            let expected: &[Arc<str>] = if minute == 30 {
                &["sea-kettle".into()]
            } else {
                &[]
            };
            assert_eq!(told, expected, "{minute}");
        }
        for driver in [&mut kettle, &mut pump, &mut fan] {
            assert!(driver.jobs.try_recv().is_err(), "no order");
        }
    }

    /// A plug with a meter that said "on" and few watts for ten minutes, and a rule that wants that.
    async fn warm_plug() -> (Hub, Driver) {
        const PLUG: &str = r#"
            listen = "127.0.0.1:0"
            time_zone = "UTC"
            devices = [{ name = "sea-kettle", kind = "plug", has_meter = true }]
            heats_again = [
                { name = "sea-warm", plug = "sea-kettle", watts = 800, seconds = 20, after_minutes = 10 },
            ]
            timed = [
                { name = "sea-early", at = "12:00", turn = "on", devices = ["sea-kettle"] },
                { name = "sea-late", at = "13:00", turn = "off", devices = ["sea-kettle"] },
            ]
            callers = [{ name = "captain", devices = "all", may = ["read", "control", "pretend"] }]
        "#;
        let (hub, drivers) = Hub::new(Settings::parse(PLUG).unwrap());
        let mut plug = drivers.into_iter().next().unwrap();
        plug.link.report(State::Plug(Some(true)));
        assert_eq!(uses(&hub, &mut plug, 600, 50).await, 0);
        (hub, plug)
    }

    /// The plug is on and says so with its watts, every second. Returns how many orders came.
    async fn uses(hub: &Hub, plug: &mut Driver, seconds: u32, watts: u32) -> usize {
        for _ in 0..seconds {
            advance(TICK).await;
            plug.link.report(State::Plug(Some(true)));
            plug.link.measured(Some(watts), Instant::now());
            hub.tick(LocalTime {
                day: 1,
                second: NOON.second - 60,
            });
        }
        std::iter::from_fn(|| plug.jobs.try_recv().ok())
            .map(|job| match job {
                Job::Set(job) => assert_eq!(job.order.setting, OFF),
                _ => panic!("there is no bolt"),
            })
            .count()
    }

    #[tokio::test(start_paused = true)]
    async fn a_plug_that_heats_again_goes_off_and_no_caller_hears_of_its_watts() {
        let (hub, mut plug) = warm_plug().await;
        let front = hub.front("captain").unwrap();
        let mut changes = front.changes();
        let on = State::Plug(Some(true));
        assert_eq!(changes.next().await.state, on);
        let before = front.devices();
        assert_eq!(uses(&hub, &mut plug, 25, 900).await, 1);
        assert_eq!(front.devices(), before);
        assert!(timeout(TICK, changes.next()).await.is_err());

        // A rule for a set time still turns it on when its time comes, and that isn't undone.
        plug.link.report(State::Plug(Some(false)));
        for second in [NOON.second - 1, NOON.second] {
            hub.tick(LocalTime { day: 1, second });
        }
        let Ok(Job::Set(job)) = plug.jobs.try_recv() else {
            panic!("no order")
        };
        assert_eq!(job.order.setting, ON);
        assert_eq!(uses(&hub, &mut plug, 500, 900).await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_person_and_a_sleep_start_the_time_of_a_plug_again() {
        for sleeps in [true, false] {
            let (hub, mut plug) = warm_plug().await;
            if sleeps {
                hub.core().last.1 -= Duration::from_secs(3600);
            } else {
                let front = hub.front("captain").unwrap();
                let on = Command::Set(ON);
                tokio::spawn(async move { front.send("sea-kettle", on).await });
                tokio::task::yield_now().await;
                assert!(plug.jobs.try_recv().is_ok());
            }
            assert_eq!(uses(&hub, &mut plug, 10, 50).await, 0);
            assert_eq!(uses(&hub, &mut plug, 500, 900).await, 0, "{sleeps}");
            assert_eq!(uses(&hub, &mut plug, 100, 50).await, 0);
            assert_eq!(uses(&hub, &mut plug, 25, 900).await, 1, "{sleeps}");
        }
    }
    #[tokio::test(start_paused = true)]
    async fn what_was_on_for_too_long_goes_off_unless_a_person_wants_it_on() {
        const PLUG: &str = r#"
            listen = "127.0.0.1:0"
            devices = [{ name = "sea-kettle", kind = "plug" }]
            on_too_long = [{ name = "sea-forgotten", device = "sea-kettle", after_minutes = 10 }]
            callers = [{ name = "captain", devices = "all", may = ["read", "control"] }]
        "#;
        for (wanted, sleeps, orders) in [
            (None, false, 1),
            (Some(ON), false, 0),
            (Some(OFF), false, 1),
            (None, true, 0),
        ] {
            let (hub, drivers) = Hub::new(Settings::parse(PLUG).unwrap());
            let mut plug = drivers.into_iter().next().unwrap();
            plug.link.report(State::Plug(Some(true)));
            assert_eq!(uses(&hub, &mut plug, 590, 0).await, 0);
            if let Some(setting) = wanted {
                let front = hub.front("captain").unwrap();
                let order = Command::Set(setting);
                tokio::spawn(async move { front.send("sea-kettle", order).await });
                tokio::task::yield_now().await;
                assert!(plug.jobs.try_recv().is_ok());
            }
            if sleeps {
                hub.core().last.1 -= Duration::from_secs(3600);
            }
            assert_eq!(uses(&hub, &mut plug, 20, 0).await, orders);
            // Then the time starts over.
            assert_eq!(uses(&hub, &mut plug, 560, 0).await > 0, orders > 0);
            assert_eq!(uses(&hub, &mut plug, 30, 0).await, 1 - orders);
        }
    }
}
