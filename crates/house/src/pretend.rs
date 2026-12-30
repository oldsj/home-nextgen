//! Pretend devices. They behave like slow, sometimes failing real ones, and [`Pretend`] changes
//! the world around them: it opens the door, jams the bolt, or pulls the plug.

use std::time::Duration;

use rules::Turn;
use rules::{Alarm, Bolt, Door, Fan, Garage, Goal, Kind, Leak, Level, Light, Setting, State};
use serde::Deserialize;
use tokio::time::{MissedTickBehavior, interval, sleep};

use crate::hub::{BoltJob, Driver, GoalJob, Job, Link, SendError};

/// How often a device says how it is, even when nothing changed.
const HEARTBEAT: Duration = Duration::from_secs(30);
/// How long a bolt takes to move.
const BOLT_MOVES: Duration = Duration::from_millis(1500);
/// How long a garage door takes to open. A real one takes longer.
const GARAGE_MOVES: Duration = Duration::from_secs(3);
/// How long an alarm takes to go on or off, and a garage door to say that it is open already.
const ANSWERS: Duration = Duration::from_millis(300);

/// One thing about the world that a real house would do by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pretend {
    /// `false`: the driver loses the device, and says so.
    Connected(bool),
    /// The device says nothing any more, and nobody notices by itself.
    Silent(bool),
    /// How many of 100 commands go wrong.
    FailsPercent(u8),
    /// So many seconds more go by before a garage door or an alarm takes an order. After 4 it is too late.
    SlowSeconds(u8),
    /// The bolt or the garage door gets stuck when it moves. An alarm stays as it is.
    Jams(bool),
    /// Somebody opens or closes the door.
    Door(DoorMove),
    /// Somebody turns the bolt by hand.
    Bolt(BoltMove),
    /// Water comes, or goes.
    Leak(LeakMove),
    /// What a thermometer says, in whole degrees.
    Fahrenheit(i16),
    /// Somebody closes the garage door by hand.
    Garage(GarageMove),
    /// An alarm that is on notices something.
    Alarm(AlarmMove),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoorMove {
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoltMove {
    Locked,
    Unlocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeakMove {
    Wet,
    Dry,
}

/// Even here, a garage door is only ever opened with a PIN.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GarageMove {
    Closed,
}

/// Even here, an alarm is only ever turned off with a PIN.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmMove {
    Ringing,
}

impl Pretend {
    pub(crate) fn fits(self, kind: Kind) -> bool {
        match self {
            Self::Connected(_) | Self::Silent(_) => true,
            Self::FailsPercent(percent) => {
                percent <= 100 && !matches!(kind, Kind::Door | Kind::Leak | Kind::Temperature)
            }
            Self::SlowSeconds(seconds) => {
                seconds <= 60 && matches!(kind, Kind::Garage | Kind::Alarm)
            }
            Self::Jams(_) => matches!(kind, Kind::Lock | Kind::Garage | Kind::Alarm),
            Self::Bolt(_) => kind == Kind::Lock,
            Self::Door(_) => kind == Kind::Door,
            Self::Leak(_) => kind == Kind::Leak,
            Self::Fahrenheit(_) => kind == Kind::Temperature,
            Self::Garage(_) => kind == Kind::Garage,
            Self::Alarm(_) => kind == Kind::Alarm,
        }
    }
}

struct Thing {
    link: Link,
    state: State,
    connected: bool,
    silent: bool,
    fails_percent: u8,
    slow: Duration,
    jams: bool,
    luck: u64,
}

/// Plays one device until the hub is gone.
pub(crate) async fn run(driver: Driver) {
    let Driver {
        link,
        kind,
        dimmable,
        mut jobs,
        mut world,
    } = driver;
    let mut thing = Thing::new(link, kind, dimmable);
    // It takes a moment to connect.
    thing.dawdle().await;
    let mut heartbeat = interval(HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            Some(job) = jobs.recv() => thing.work(job).await,
            Some(change) = world.recv() => thing.change(change),
            _ = heartbeat.tick() => thing.report(),
            else => return,
        }
    }
}

impl Thing {
    fn new(link: Link, kind: Kind, dimmable: bool) -> Self {
        let level = |percent| Level::new(percent);
        Self {
            // Different for each device, and the same every time.
            luck: link
                .name()
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
                }),
            link,
            state: match kind {
                Kind::Fan => State::Fan(level(40).map(|speed| Fan { on: true, speed })),
                Kind::Light => State::Light(Some(Light {
                    on: false,
                    brightness: level(70).filter(|_| dimmable),
                })),
                Kind::Plug => State::Plug(Some(false)),
                Kind::Door => State::Door(Door::Closed),
                Kind::Leak => State::Leak(Leak::Dry),
                Kind::Temperature => State::Temperature(Some(69)),
                Kind::Lock => State::Lock(Bolt::Locked),
                Kind::Garage => State::Garage(Garage::Closed),
                Kind::Alarm => State::Alarm(Alarm::Off),
            },
            connected: true,
            silent: false,
            fails_percent: 5,
            slow: Duration::ZERO,
            jams: false,
        }
    }

    fn random(&mut self, below: u64) -> u64 {
        self.luck ^= self.luck << 13;
        self.luck ^= self.luck >> 7;
        self.luck ^= self.luck << 17;
        self.luck % below
    }

    async fn dawdle(&mut self) {
        let time = 100 + self.random(500);
        sleep(Duration::from_millis(time)).await;
    }

    fn report(&self) {
        if self.connected && !self.silent {
            self.link.report(self.state);
        }
    }

    fn change(&mut self, change: Pretend) {
        match change {
            Pretend::Connected(connected) => {
                self.connected = connected;
                if !connected {
                    self.link.lost();
                }
            }
            Pretend::Silent(silent) => self.silent = silent,
            Pretend::FailsPercent(percent) => self.fails_percent = percent,
            Pretend::SlowSeconds(seconds) => self.slow = Duration::from_secs(seconds.into()),
            Pretend::Jams(jams) => self.jams = jams,
            Pretend::Door(DoorMove::Open) => self.state = State::Door(Door::Open),
            Pretend::Door(DoorMove::Closed) => self.state = State::Door(Door::Closed),
            Pretend::Leak(LeakMove::Wet) => self.state = State::Leak(Leak::Wet),
            Pretend::Leak(LeakMove::Dry) => self.state = State::Leak(Leak::Dry),
            Pretend::Fahrenheit(f) => {
                self.state = State::Temperature((-60..=160).contains(&f).then_some(f));
            }
            Pretend::Bolt(BoltMove::Locked) => self.state = State::Lock(Bolt::Locked),
            Pretend::Bolt(BoltMove::Unlocked) => self.state = State::Lock(Bolt::Unlocked),
            Pretend::Garage(GarageMove::Closed) => self.state = State::Garage(Garage::Closed),
            Pretend::Alarm(AlarmMove::Ringing) => {
                if self.state == State::Alarm(Alarm::On) {
                    self.state = State::Alarm(Alarm::Ringing);
                }
            }
        }
        self.report();
    }

    async fn work(&mut self, job: Job) {
        self.dawdle().await;
        let fails = self.random(100) < u64::from(self.fails_percent);
        match job {
            Job::Set(job) => {
                let Some(order) = job.take(&self.link) else {
                    return;
                };
                let result = if !self.connected {
                    Err(SendError::Offline)
                } else if fails {
                    Err(SendError::Failed)
                } else if self.silent {
                    self.set(order.setting);
                    Err(SendError::NotConfirmed)
                } else {
                    self.set(order.setting);
                    self.report();
                    Ok(())
                };
                // An error only means that nobody waits any more.
                let _ = order.answer.send(result);
            }
            Job::Bolt(job) if self.connected && !fails => self.turn(job).await,
            Job::Goal(job) if self.connected && !fails => self.go(job).await,
            // The device never heard it. The hub notices that nothing happens.
            Job::Bolt(_) | Job::Goal(_) => {}
        }
    }

    fn set(&mut self, setting: Setting) {
        match (&mut self.state, setting) {
            (State::Fan(Some(fan)), Setting::Fan { on, speed }) => {
                fan.on = on.unwrap_or(fan.on);
                fan.speed = speed.unwrap_or(fan.speed);
            }
            (State::Light(Some(light)), Setting::Light { on, brightness }) => {
                light.on = on.unwrap_or(light.on);
                light.brightness = brightness.or(light.brightness);
            }
            (State::Plug(on), Setting::Plug { on: wanted }) => *on = Some(wanted),
            _ => {}
        }
    }

    async fn turn(&mut self, job: BoltJob) {
        let Some(turn) = job.take(&self.link) else {
            return;
        };
        sleep(BOLT_MOVES).await;
        self.state = State::Lock(match turn {
            _ if self.jams => Bolt::Jammed,
            Turn::Lock => Bolt::Locked,
            Turn::Unlock => Bolt::Unlocked,
        });
        self.report();
    }

    /// Opens a garage door, or turns an alarm on or off.
    async fn go(&mut self, job: GoalJob) {
        sleep(self.slow).await;
        match job.take(&self.link) {
            Some(Goal::GarageOpen) => {
                if self.state == State::Garage(Garage::Open) {
                    sleep(ANSWERS).await;
                } else {
                    self.state = State::Garage(Garage::Moving);
                    self.report();
                    sleep(GARAGE_MOVES).await;
                    if !self.jams {
                        self.state = State::Garage(Garage::Open);
                    }
                }
            }
            Some(goal @ (Goal::AlarmOn | Goal::AlarmOff)) => {
                sleep(ANSWERS).await;
                match (goal, self.state) {
                    _ if self.jams => {}
                    // It isn't silent just because somebody wants it on.
                    (Goal::AlarmOn, State::Alarm(Alarm::Ringing)) => {}
                    (Goal::AlarmOn, _) => self.state = State::Alarm(Alarm::On),
                    _ => self.state = State::Alarm(Alarm::Off),
                }
            }
            None => return,
        }
        self.report();
    }
}
