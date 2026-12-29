//! Pretend devices. They behave like slow, sometimes failing real ones, and [`Pretend`] changes
//! the world around them: it opens the door, jams the bolt, or pulls the plug.

use std::time::Duration;

use rules::{Bolt, Door, Fan, Kind, Leak, Level, Light, Setting, State, Turn};
use serde::Deserialize;
use tokio::time::{MissedTickBehavior, interval, sleep};

use crate::hub::{BoltJob, Driver, Job, Link, SendError};

/// How often a device says how it is, even when nothing changed.
const HEARTBEAT: Duration = Duration::from_secs(30);
/// How long a bolt takes to move.
const BOLT_MOVES: Duration = Duration::from_millis(1500);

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
    /// The bolt gets stuck when it moves.
    Jams(bool),
    /// Somebody opens or closes the door.
    Door(DoorMove),
    /// Somebody turns the bolt by hand.
    Bolt(BoltMove),
    /// Water comes, or goes.
    Leak(LeakMove),
    /// What a thermometer says, in whole degrees.
    Fahrenheit(i16),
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

impl Pretend {
    pub(crate) fn fits(self, kind: Kind) -> bool {
        match self {
            Self::Connected(_) | Self::Silent(_) => true,
            Self::FailsPercent(percent) => {
                percent <= 100 && !matches!(kind, Kind::Door | Kind::Leak | Kind::Temperature)
            }
            Self::Jams(_) | Self::Bolt(_) => kind == Kind::Lock,
            Self::Door(_) => kind == Kind::Door,
            Self::Leak(_) => kind == Kind::Leak,
            Self::Fahrenheit(_) => kind == Kind::Temperature,
        }
    }
}

struct Thing {
    link: Link,
    state: State,
    connected: bool,
    silent: bool,
    fails_percent: u8,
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
            },
            connected: true,
            silent: false,
            fails_percent: 5,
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
            // The lock never heard it. The hub notices that nothing happens.
            Job::Bolt(_) => {}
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
}
