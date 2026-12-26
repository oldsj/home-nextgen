//! The hub holds what is known about the house. Every report, command and tick goes through it,
//! one at a time, and it does what the rules say.
//!
//! There is no queue in front of it: when a driver says that the door opened, the order to lock
//! it is withdrawn before the call returns.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use rules::fans::{LocalTime, MorningFans};
use rules::lock::{Act, Alert, Event, Keeper, Latest, Outcome, Report};
use rules::{Allowed, BoltOrder, Caller, Command, Denied, Door, Kind, Permission};
use rules::{Setting, State, Turn};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};

use crate::bond;
use crate::keys::KeyHash;
use crate::log;
use crate::pretend::{self, Pretend};
use crate::settings::{BadSettings, Known, Role, Settings};

/// How often time is looked at.
const TICK: Duration = Duration::from_secs(1);
/// When the wall clock gains this much on the steady clock, the computer probably slept.
const SLEPT: Duration = Duration::from_secs(10);
/// An ordinary device that doesn't answer in this time has failed.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// Orders waiting for one device. More are refused.
const WAITING_ORDERS: usize = 8;
/// Changes kept for a front end that is slow to read them.
const WAITING_CHANGES: usize = 64;

/// A device as a front end sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: Arc<str>,
    pub state: State,
    /// Only for the lock: something a person should look at.
    pub alert: Option<Alert>,
}

impl Device {
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.state.kind()
    }
}

/// Why a command didn't work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// There is no such device, or this caller may not know about it.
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
        })
    }
}

impl std::error::Error for SendError {}

pub(crate) type Answer = oneshot::Sender<Result<(), SendError>>;

/// What a driver gets to do.
pub(crate) enum Job {
    Set {
        setting: Setting,
        /// When nobody waits for the answer any more. An order that hasn't left by then is over.
        until: Instant,
        answer: Answer,
    },
    Bolt(BoltJob),
}

/// An order for the bolt on its way to the lock.
pub(crate) struct BoltJob {
    order: BoltOrder,
    withdrawn: Arc<AtomicBool>,
}

impl Job {
    fn set(setting: Setting, answer: Answer) -> Self {
        let until = Instant::now() + ANSWER_WITHIN;
        Self::Set {
            setting,
            until,
            answer,
        }
    }
}

impl BoltJob {
    /// Which way to turn, or `None` when the order is over, such as because the door opened.
    /// There is no other way to find out, so a driver can't forget to ask. Call it last, right
    /// before the bolt moves: a bolt that is moving can't be called back.
    pub fn take(self, link: &Link) -> Option<Turn> {
        // Time alone can end an order, when a report gets too old between two ticks.
        link.hub.check(&link.name);
        (!self.withdrawn.load(Ordering::SeqCst)).then(|| self.order.turn())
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
        self.report_at(state, Instant::now());
    }

    /// For a report that was already true at an earlier time. One from before the service started
    /// doesn't count: after a restart, nothing is known until a device says it again.
    pub fn report_at(&self, state: State, at: Instant) {
        self.hub.report(&self.name, Some(state), at);
    }

    /// The device can't be reached any more, so nothing is known about it.
    pub fn lost(&self) {
        self.hub.report(&self.name, None, Instant::now());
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
    changes: broadcast::Sender<Device>,
    /// The same without the locks, for callers who may not see them. In one channel, a busy lock
    /// would push out what they may see, and they could tell.
    changes_without_locks: broadcast::Sender<Device>,
    /// For the morning fans.
    zone: TimeZone,
    core: Mutex<Core>,
}

struct Core {
    devices: Vec<Slot>,
    callers: Vec<Known>,
    fans: Option<MorningFans>,
    /// The steady clock and the wall clock at the last event.
    last: (Instant, SystemTime),
}

struct Slot {
    name: Arc<str>,
    jobs: mpsc::Sender<Job>,
    world: mpsc::Sender<Pretend>,
    known: What,
    /// `false`: a light that can't dim.
    dimmable: bool,
    /// What the front ends were told last.
    told: Device,
}

/// What is known about one device.
enum What {
    Ordinary(State),
    Door(Latest<Door>),
    Lock(Box<Lock>),
}

struct Lock {
    keeper: Keeper,
    door: Arc<str>,
    sent: Option<Sent>,
}

/// The order on its way to the lock.
struct Sent {
    withdrawn: Arc<AtomicBool>,
    /// The person who waits for it. `None` for auto-lock.
    answer: Option<Answer>,
}

impl Hub {
    /// Starts the house. A device that no Bond runs is a pretend one. Call it inside a Tokio
    /// runtime, and then keep [`Hub::run`] going.
    ///
    /// # Errors
    /// When the file with a Bond's token is missing or wrong. Then nothing has started.
    pub fn start(settings: Settings) -> Result<Self, BadSettings> {
        Self::start_at(settings, bond::PACE)
    }

    pub(crate) fn start_at(mut settings: Settings, pace: bond::Pace) -> Result<Self, BadSettings> {
        let bonds: Vec<_> = std::mem::take(&mut settings.bonds)
            .into_iter()
            .map(|bond| Ok((bond::read_token(&bond)?, bond)))
            .collect::<Result<_, _>>()?;
        let (hub, mut drivers) = Self::new(settings);
        for (token, bond) in bonds {
            let mut take = |name: &Option<Arc<str>>| {
                let name = name.as_deref()?;
                let at = drivers
                    .iter()
                    .position(|driver| driver.link.name() == name)?;
                Some(drivers.swap_remove(at))
            };
            let (fan, light) = (take(&bond.fan), take(&bond.light));
            tokio::spawn(bond::run(bond, token, fan, light, pace));
        }
        for driver in drivers {
            tokio::spawn(pretend::run(driver));
        }
        Ok(hub)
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
                    state: State::unknown(kind),
                    alert: None,
                },
                name: device.name,
                jobs,
                world,
                dimmable: device.dimmable,
                known: match device.role {
                    Role::Ordinary(kind) => What::Ordinary(State::unknown(kind)),
                    Role::Door { max_age } => What::Door(Latest::new(max_age, Duration::ZERO)),
                    Role::Lock { door, limits } => What::Lock(Box::new(Lock {
                        keeper: Keeper::new(limits, Duration::ZERO),
                        door,
                        sent: None,
                    })),
                },
            });
        }
        let (fans, zone) = settings.fans.unzip();
        let hub = Self {
            inner: Arc::new(Inner {
                start: Instant::now(),
                changes: broadcast::Sender::new(WAITING_CHANGES),
                changes_without_locks: broadcast::Sender::new(WAITING_CHANGES),
                zone: zone.unwrap_or(TimeZone::UTC),
                core: Mutex::new(Core {
                    devices: slots,
                    callers: settings.callers,
                    fans,
                    last: (Instant::now(), SystemTime::now()),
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
    /// the morning fans and the age of reports stand still.
    pub async fn run(&self) {
        let mut every = interval(TICK);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let zone = &self.inner.zone;
        if self.core().fans.is_some() {
            let now = ZonedDateTime::new(Timestamp::now(), zone.clone());
            let (time, zone) = (now.strftime("%H:%M"), zone.iana_name().unwrap_or("UTC"));
            log(format_args!("morning-fans: it is {time} in {zone}"));
        }
        loop {
            every.tick().await;
            self.tick(local_time(zone));
        }
    }

    /// The house as the caller with this name from the settings sees it. `None`: no such caller.
    #[must_use]
    pub fn front(&self, caller: &str) -> Option<Front> {
        let core = self.core();
        let known = core.callers.iter();
        let mut found = known.filter(|known| **known.caller.name() == *caller);
        found.next().map(|known| self.front_for(known))
    }

    /// The house as the caller with this key sees it. `None`: nobody has this key.
    #[must_use]
    pub fn front_with_key(&self, key: &str) -> Option<Front> {
        let hash = KeyHash::of(key);
        // Looks at every caller, so the time says nothing about who matched.
        let core = self.core();
        let mut found = None;
        for known in &core.callers {
            if known
                .key
                .as_ref()
                .is_some_and(|key| key.matches(&hash).into())
            {
                found = Some(known);
            }
        }
        found.map(|known| self.front_for(known))
    }

    fn front_for(&self, known: &Known) -> Front {
        Front {
            hub: self.clone(),
            caller: Arc::clone(&known.caller),
        }
    }

    pub(crate) fn tick(&self, local: LocalTime) {
        self.with(|core, now| {
            for slot in &mut core.devices {
                slot.lock_event(now, Event::Tick, None);
            }
            core.morning_fans(local);
        });
    }

    /// Looks at the time for one lock, between two ticks.
    fn check(&self, name: &str) {
        self.with(|core, now| {
            if let Some(slot) = core.slot(name) {
                slot.lock_event(now, Event::Tick, None);
            }
        });
    }

    /// Takes a driver's report in. `None`, and a state that such a device can't have, is unknown.
    fn report(&self, name: &str, state: Option<State>, at: Instant) {
        // Not `duration_since`: that makes an old report look as if it came at the start.
        let Some(at) = at.checked_duration_since(self.inner.start) else {
            return;
        };
        self.with(|core, now| {
            let Some(slot) = core.slot(name) else { return };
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
                _ => slot.known = What::Ordinary(state),
            }
        });
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        // Only a panic poisons it, and then the state is still what the last report said.
        let core = self.inner.core.lock();
        core.unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes something and tells the front ends what is different. The time is read with the
    /// house already locked, so it never goes backwards between two events.
    fn with<T>(&self, change: impl FnOnce(&mut Core, Duration) -> T) -> T {
        let mut core = self.core();
        let now = self.inner.start.elapsed();
        // Before every event, not only on a tick: the first thing after a sleep can be a driver
        // that asks whether its order still counts.
        core.forget_after_sleep(now);
        let result = change(&mut core, now);
        for slot in &mut core.devices {
            let device = slot.device(now);
            if device != slot.told {
                slot.log_change(&device);
                // An error only means that nobody listens.
                let _ = self.inner.changes.send(device.clone());
                if device.kind() != Kind::Lock {
                    let _ = self.inner.changes_without_locks.send(device.clone());
                }
                slot.told = device;
            }
        }
        result
    }
}

impl Core {
    /// The steady clock stops while the computer sleeps, so old reports look new. The wall clock
    /// doesn't stop. Setting it forward looks the same, and costs little.
    fn forget_after_sleep(&mut self, now: Duration) {
        let steady = self.last.0.elapsed();
        let wall = self.last.1.elapsed().unwrap_or_default();
        self.last = (Instant::now(), SystemTime::now());
        if wall.saturating_sub(steady) <= SLEPT {
            return;
        }
        log(format_args!("the clock jumped: forgetting doors and locks"));
        for slot in &mut self.devices {
            if let What::Door(latest) = &mut slot.known {
                latest.forget(now);
            }
            slot.lock_event(now, Event::Forget, None);
        }
    }

    fn slot(&mut self, name: &str) -> Option<&mut Slot> {
        self.devices.iter_mut().find(|slot| *slot.name == *name)
    }

    fn morning_fans(&mut self, local: LocalTime) {
        let Some(rule) = &mut self.fans else { return };
        let off = rule.tick(local, |name| {
            let slot = self.devices.iter().find(|slot| *slot.name == *name)?;
            match slot.known {
                What::Ordinary(State::Fan(fan)) => fan.map(|fan| fan.on),
                _ => None,
            }
        });
        for name in off {
            log(format_args!(
                "morning-fans: turning off {name}: it is on, and it is time"
            ));
            let Some(slot) = self.slot(&name) else {
                continue;
            };
            let (answer, answered) = oneshot::channel();
            let setting = Setting::Fan {
                on: Some(false),
                speed: None,
            };
            let _ = slot.jobs.try_send(Job::set(setting, answer));
            tokio::spawn(async move {
                if let Err(why) = wait(answered).await {
                    log(format_args!("morning-fans: {name} may still be on: {why}"));
                }
            });
        }
    }
}

impl Slot {
    fn device(&self, now: Duration) -> Device {
        let (state, alert) = match &self.known {
            What::Ordinary(state) => (*state, None),
            What::Door(latest) => (State::Door(latest.get(now)), None),
            What::Lock(lock) => (State::Lock(lock.keeper.bolt()), lock.keeper.alert()),
        };
        Device {
            name: Arc::clone(&self.name),
            state,
            alert,
        }
    }

    /// Only what somebody may have to look at. When a door opens is nobody's business.
    fn log_change(&self, new: &Device) {
        let name = &self.name;
        if new.state.is_unknown() {
            log(format_args!("{name}: the state isn't known any more"));
        } else if self.told.state.is_unknown() {
            log(format_args!("{name}: the state is known"));
        }
        if new.alert != self.told.alert {
            match new.alert {
                Some(Alert::Jammed) => log(format_args!("ALERT {name}: the bolt is jammed")),
                Some(Alert::NotLocking) => log(format_args!(
                    "ALERT {name}: auto-lock gave up, and it is still unlocked"
                )),
                None => log(format_args!("{name}: the alert is over")),
            }
        }
    }

    /// Passes an event to the keeper of the lock and does what it says. Nothing happens for
    /// other devices. `answer` goes with a person's order.
    fn lock_event(&mut self, now: Duration, event: Event, mut answer: Option<Answer>) {
        let What::Lock(lock) = &mut self.known else {
            return;
        };
        let name = &self.name;
        for act in lock.keeper.step(now, event) {
            match act {
                Act::Move(order) => {
                    // A person's order comes with somebody who waits for the answer.
                    let answer = answer.take();
                    if answer.is_none() {
                        log(format_args!(
                            "auto-lock: locking {name}, try {}: {} was closed and the bolt \
                             unlocked for the whole delay",
                            lock.keeper.tries(),
                            lock.door,
                        ));
                    }
                    let withdrawn = Arc::new(AtomicBool::new(false));
                    lock.sent = Some(Sent {
                        withdrawn: Arc::clone(&withdrawn),
                        answer,
                    });
                    // If the driver can't take it, the order isn't confirmed. The keeper sees that.
                    let _ = self.jobs.try_send(Job::Bolt(BoltJob { order, withdrawn }));
                }
                Act::End(outcome) => {
                    let Some(sent) = lock.sent.take() else {
                        continue;
                    };
                    sent.withdrawn.store(true, Ordering::SeqCst);
                    let who = match sent.answer {
                        Some(answer) => {
                            // An error only means that nobody waits any more.
                            let _ = answer.send(result(outcome));
                            "order"
                        }
                        None => "auto-lock",
                    };
                    log(format_args!("{who}: {name}: {}", describe(outcome)));
                }
                Act::Refuse => {
                    log(format_args!(
                        "order: {name}: refused, because the door is open"
                    ));
                    if let Some(answer) = answer.take() {
                        let _ = answer.send(Err(SendError::DoorOpen));
                    }
                }
            }
        }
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

fn local_time(zone: &TimeZone) -> LocalTime {
    let now = ZonedDateTime::new(Timestamp::now(), zone.clone());
    let day = i64::from(now.year()) * 10_000 + i64::from(now.month()) * 100 + i64::from(now.day());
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
}

impl Front {
    /// Every device this caller may see, in the order of the settings.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        let core = self.hub.core();
        let told = core.devices.iter().map(|slot| &slot.told);
        told.filter(|device| self.caller.sees(device.kind()))
            .cloned()
            .collect()
    }

    /// One device. `None` also when this caller may not see it.
    #[must_use]
    pub fn device(&self, name: &str) -> Option<Device> {
        let core = self.hub.core();
        let slot = core.devices.iter().find(|slot| *slot.name == *name)?;
        self.caller
            .sees(slot.told.kind())
            .then(|| slot.told.clone())
    }

    /// What kind of device this is, for a caller who may see it or control it.
    #[must_use]
    pub fn kind(&self, name: &str) -> Option<Kind> {
        let core = self.hub.core();
        let slot = core.devices.iter().find(|slot| *slot.name == *name)?;
        let kind = slot.told.kind();
        self.caller.reaches(kind).then_some(kind)
    }

    /// Sends a command and waits until the device says it is done: a few seconds for a lock, and
    /// up to 20 when it doesn't answer. By then the new state is known.
    ///
    /// The command goes out at the first poll. Dropping the future after that only stops the
    /// waiting, not the command.
    ///
    /// # Errors
    /// When the caller may not, or the device doesn't.
    pub async fn send(&self, name: &str, command: Command) -> Result<(), SendError> {
        let (answer, answered) = oneshot::channel();
        let ordinary = self.hub.with(|core, now| {
            let slot = core.slot(name).ok_or(SendError::NoSuchDevice)?;
            match self.caller.allow(slot.told.kind(), command) {
                Ok(Allowed::Set(Setting::Light {
                    brightness: Some(_),
                    ..
                })) if !slot.dimmable => Err(SendError::WrongKind),
                Ok(Allowed::Set(setting)) => {
                    let sent = slot.jobs.try_send(Job::set(setting, answer));
                    sent.map_err(|_| SendError::Failed)?;
                    Ok(true)
                }
                Ok(Allowed::Bolt(order)) => {
                    let what = match order.turn() {
                        Turn::Lock => "lock",
                        Turn::Unlock => "unlock",
                    };
                    log(format_args!("{}: {what} {name}", self.caller.name()));
                    slot.lock_event(now, Event::Person(order), Some(answer));
                    Ok(false)
                }
                Err(Denied::Unseen) => Err(SendError::NoSuchDevice),
                Err(Denied::Forbidden) => Err(SendError::Forbidden),
                Err(Denied::WrongKind) => Err(SendError::WrongKind),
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
        let slot = core.slot(name).ok_or(SendError::NoSuchDevice)?;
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

    /// First every device as it is now, then each change.
    #[must_use]
    pub fn changes(&self) -> Changes {
        let changes = if self.caller.sees(Kind::Lock) {
            &self.hub.inner.changes
        } else {
            &self.hub.inner.changes_without_locks
        };
        // Listen first, then look: nothing falls in between.
        let listen = changes.subscribe();
        Changes {
            first: self.devices().into(),
            listen,
            front: self.clone(),
            told: Vec::new(),
        }
    }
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
                    Ok(device) if self.front.caller.sees(device.kind()) => device,
                    Ok(_) => continue,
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

    // The bolt may be silent for longer than the door, so that a mix-up of the two is noticed.
    const HOUSE: &str = r#"
        listen = "127.0.0.1:0"
        devices = [
            { name = "sea-door", kind = "door", silent_after_minutes = 5 },
            { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 8 },
        ]
        auto_lock = [{ lock = "sea-bolt", delay_minutes = 10 }]
        callers = [
            { name = "captain", may = ["read", "lock", "unlock"] },
            { name = "guest", may = ["read", "control"] },
            { name = "button", may = ["control", "lock"] },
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
        house.door.report_at(State::Door(Door::Closed), old);
        let front = house.hub.front("captain").unwrap();
        let door = front.device("sea-door").unwrap();
        assert_eq!(door.state, State::Door(Door::Unknown));
        assert!(house.order().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_order_is_worth_nothing_once_the_door_report_is_too_old() {
        let mut house = House::new();
        house.quiet_minutes(10).await;
        let order = house.order().unwrap();
        // The last report was a minute ago. It gets too old, and no tick comes in between.
        advance(Duration::from_secs(4 * 60 + 1)).await;
        assert_eq!(order.take(&house.bolt.link), None);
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
        let house = House::new();
        let front = house.hub.front("captain").unwrap();
        let unlock = || {
            let front = front.clone();
            tokio::spawn(async move { front.send("sea-bolt", Command::Turn(Turn::Unlock)).await })
        };

        let answer = unlock();
        tokio::task::yield_now().await;
        advance(TICK).await;
        house.bolt.link.report(State::Lock(Bolt::Jammed));
        assert_eq!(answer.await.unwrap(), Err(SendError::Jammed));

        // Somebody else gives a newer order, and the lock never says anything about that one.
        let replaced = unlock();
        tokio::task::yield_now().await;
        let answer = unlock();
        assert_eq!(replaced.await.unwrap(), Err(SendError::Replaced));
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
}
