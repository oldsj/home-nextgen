//! Runs a fan and its light through a Bond's Local API (<https://docs-local.appbond.com>).
//!
//! Everything about one Bond happens in one task, one request at a time. That is what keeps things in
//! order: an order drops a question that is still open, so an answer from before the order can't
//! come in after it.

mod client;
mod push;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use rules::{Fan, Level, Light, Setting, State};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};

use crate::hub::{Driver, Job, Link, Order, SendError, Times};
use crate::log;
use crate::settings;
pub(crate) use client::read_token;
use client::{Client, Problem, Token};

/// How often to ask, and how long to wait.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    /// Some pushes get lost and some never come, so this is how late a tile can be after somebody
    /// used the wall or Bond's own app.
    look_every: Duration,
    /// The same while something is wrong.
    try_again: Duration,
    answer_within: Duration,
}

pub(crate) const PACE: Pace = Pace {
    look_every: Duration::from_secs(10),
    try_again: Duration::from_secs(5),
    answer_within: Duration::from_secs(4),
};

/// However many pushes come in, it asks at most this often because of them.
const BETWEEN_LOOKS: Duration = Duration::from_millis(200);
/// After an order the state may take a moment. This is how often to look, and how long between.
const LOOKS_AFTER_ORDER: usize = 4;
const BETWEEN_LOOKS_AFTER_ORDER: Duration = Duration::from_millis(250);

/// Runs what one Bond runs. It never returns.
pub(crate) async fn run(
    settings: settings::Bond,
    token: Token,
    fan: Option<Driver>,
    light: Option<Driver>,
    pace: Pace,
) {
    let (news, pushed) = mpsc::channel(1);
    let dimmable = light.as_ref().is_some_and(|light| light.dimmable);
    let (fan, mut fan_jobs) = halves(fan);
    let (light, mut light_jobs) = halves(light);
    let mut bond = Bond {
        client: Client::new(&settings, token),
        name: settings.name,
        pace,
        pushed,
        fan,
        light,
        dimmable,
        described: false,
        max_speed: None,
        one_button: false,
        missing: Vec::new(),
        speed: Asked::default(),
        brightness: Asked::default(),
        asked_at: Instant::now(),
        due: Instant::now(),
        told: None,
    };
    let work = async {
        loop {
            tokio::select! {
                biased;
                Some(job) = fan_jobs.recv() => bond.work(job).await,
                Some(job) = light_jobs.recv() => bond.work(job).await,
                () = bond.watch() => {}
            }
        }
    };
    tokio::join!(work, push::listen(settings.push, &settings.device, news));
}

/// A device that this Bond doesn't have gets no orders. Nor does the pretend world reach a real
/// one: that end is dropped here.
fn halves(driver: Option<Driver>) -> (Option<Link>, mpsc::Receiver<Job>) {
    match driver {
        Some(driver) => (Some(driver.link), driver.jobs),
        None => (None, mpsc::channel(1).1),
    }
}

struct Bond {
    name: Arc<str>,
    client: Client,
    pace: Pace,
    pushed: mpsc::Receiver<()>,
    fan: Option<Link>,
    light: Option<Link>,
    dimmable: bool,
    /// `false` before the first answer, and whenever the Bond was gone.
    described: bool,
    /// How many speeds the fan has.
    max_speed: Option<u8>,
    /// The Bond says that it can't know whether the device is on.
    one_button: bool,
    /// What the settings need and the Bond doesn't have.
    missing: Vec<&'static str>,
    speed: Asked,
    brightness: Asked,
    /// When it last asked for the state, and when to ask again.
    asked_at: Instant,
    due: Instant,
    /// What the log says about the connection, once it says something.
    told: Option<Result<(), Problem>>,
}

/// The level somebody asked for, in their own number.
///
/// A fan with 6 speeds turns "40" into its third speed, which is 50. Apple Home would see its slider
/// jump. So as long as the fan is where that order put it, it is shown as 40.
///
/// And a Bond can't take a speed for a fan that is off without turning it on. Then it waits here
/// until somebody turns the fan on.
#[derive(Default)]
struct Asked {
    level: Option<Level>,
    waits: bool,
}

impl Asked {
    /// Keeps this level for when the device is on. `None` changes nothing.
    fn wait(&mut self, level: Option<Level>) {
        if level.is_some() {
            *self = Self { level, waits: true };
        }
    }

    /// The device has got it.
    fn done(&mut self, level: Level) {
        *self = Self {
            level: Some(level),
            waits: false,
        };
    }

    fn waiting(&self) -> Option<Level> {
        self.level.filter(|_| self.waits)
    }

    /// What to show for a device that is really at `real`. `same`: whether an order for this level
    /// would have put it there.
    fn shown(&mut self, on: bool, real: Level, same: impl Fn(Level) -> bool) -> Level {
        if let Some(level) = self.waiting().filter(|_| !on) {
            return level;
        }
        self.waits = false;
        self.level = self.level.filter(|level| same(*level));
        self.level.unwrap_or(real)
    }
}

/// The fan's own speed for a percentage: at least 1, and the highest only from 100 down to where
/// the one below it starts.
fn to_speed(level: Level, max: u8) -> u8 {
    let speed = (u16::from(level.percent()) * u16::from(max)).div_ceil(100);
    u8::try_from(speed).unwrap_or(max)
}

/// The percentage for the fan's own speed. [`to_speed`] turns it back into the same speed. `None`
/// for a speed that the fan doesn't have.
fn to_level(speed: u8, max: u8) -> Option<Level> {
    let percent = (u16::from(speed) * 100).checked_div(u16::from(max))?;
    u8::try_from(percent).ok().and_then(Level::new)
}

fn number(state: &Value, field: &str) -> Option<u8> {
    u8::try_from(state.get(field)?.as_u64()?).ok()
}

/// 1 is on and 0 is off. Anything else is unknown.
fn switch(state: &Value, field: &str) -> Option<bool> {
    match number(state, field)? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// For a question that came before an order: whatever went wrong, the order never left.
const fn nothing_sent(problem: Problem) -> SendError {
    match problem {
        Problem::NoConnection | Problem::NoAnswer => SendError::Offline,
        _ => SendError::Failed,
    }
}

impl Bond {
    /// Waits until it is time to ask, and asks. An order may drop it at any `await`: what is due
    /// stays due until there is an answer.
    async fn watch(&mut self) {
        loop {
            tokio::select! {
                Some(()) = self.pushed.recv() => {
                    let soon = Instant::now().max(self.asked_at + BETWEEN_LOOKS);
                    self.due = self.due.min(soon);
                }
                () = sleep_until(self.due) => break,
            }
        }
        match self.look().await {
            Ok(state) => self.take(&state),
            Err(problem) => self.lost(problem),
        }
    }

    async fn look(&mut self) -> Result<Value, Problem> {
        if !self.described {
            self.describe(self.answer_by()).await?;
        }
        self.state(self.answer_by()).await
    }

    fn answer_by(&self) -> Instant {
        Instant::now() + self.pace.answer_within
    }

    /// Asks for what doesn't change while the Bond is there.
    async fn describe(&mut self, until: Instant) -> Result<(), Problem> {
        let until = until.min(self.answer_by());
        let about = self.client.get("", until).await?;
        let mut missing = Vec::new();
        if let Some(can) = about.get("actions").and_then(Value::as_array) {
            let (fan, light) = (self.fan.is_some(), self.light.is_some());
            missing = [
                ("TurnOn", fan),
                ("TurnOff", fan),
                ("SetSpeed", fan),
                ("TurnLightOn", light),
                ("TurnLightOff", light),
                ("SetBrightness", self.dimmable),
            ]
            .into_iter()
            .filter(|(action, needed)| *needed && !can.iter().any(|can| can == action))
            .map(|(action, _)| action)
            .collect();
        }
        let properties = match self.client.get("/properties", until).await {
            // A light works without them.
            Err(_) if self.fan.is_none() => Value::Null,
            properties => properties?,
        };
        let one_button = properties.get("trust_state") == Some(&Value::Bool(false));
        if one_button && !self.one_button {
            let name = &self.name;
            log(format_args!(
                "{name}: trust_state is false, so one button may be both on and off. Asking twice for the same can undo it"
            ));
        }
        self.one_button = one_button;
        if self.fan.is_some() {
            self.max_speed = number(&properties, "max_speed").filter(|max| (1..=100).contains(max));
            if self.max_speed.is_none() {
                missing.push("max_speed");
            }
        }
        if !missing.is_empty() && missing != self.missing {
            let (name, missing) = (&self.name, missing.join(", "));
            log(format_args!(
                "{name}: the settings don't fit this Bond. It doesn't have: {missing}"
            ));
        }
        self.missing = missing;
        // Without its speeds a fan stays unknown, so ask again the next time.
        self.described = self.fan.is_none() || self.max_speed.is_some();
        Ok(())
    }

    async fn state(&mut self, until: Instant) -> Result<Value, Problem> {
        let until = until.min(self.answer_by());
        self.asked_at = Instant::now();
        // This question answers every push that came before it, and none that comes later.
        let _ = self.pushed.try_recv();
        self.client.get("/state", until).await
    }

    /// Passes on what the Bond said. What makes no sense is unknown, for the fan and the light each.
    fn take(&mut self, state: &Value) {
        if let Some(fan) = &self.fan {
            let known = self.max_speed.and_then(|max| {
                let (on, speed) = (switch(state, "power")?, number(state, "speed")?);
                let real = to_level(speed, max)?;
                let same = |level| to_speed(level, max) == speed;
                let speed = self.speed.shown(on, real, same);
                Some(Fan { on, speed })
            });
            fan.report(State::Fan(known));
        }
        if let Some(light) = &self.light {
            let known = switch(state, "light").and_then(|on| {
                let brightness = if self.dimmable {
                    let real = Level::new(number(state, "brightness")?)?;
                    Some(self.brightness.shown(on, real, |level| level == real))
                } else {
                    None
                };
                Some(Light { on, brightness })
            });
            light.report(State::Light(known));
        }
        self.tell(Ok(()));
        self.due = Instant::now() + self.pace.look_every;
    }

    fn lost(&mut self, problem: Problem) {
        for link in self.fan.iter().chain(&self.light) {
            link.lost();
        }
        self.tell(Err(problem));
        self.described = false;
        self.due = Instant::now() + self.pace.try_again;
    }

    fn tell(&mut self, now: Result<(), Problem>) {
        if self.told != Some(now) {
            match now {
                Ok(()) => log(format_args!("{}: connected", self.name)),
                Err(problem) => log(format_args!("{}: {problem}", self.name)),
            }
            self.told = Some(now);
        }
    }

    async fn work(&mut self, job: Job) {
        let link = self.fan.as_ref().or(self.light.as_ref());
        let (Job::Set(job), Some(link)) = (job, link) else {
            return;
        };
        let Some(Order {
            setting,
            times,
            answer,
        }) = job.take(link)
        else {
            return;
        };
        let result = match setting {
            Setting::Fan { on, speed } => self.set_fan(on, speed, times).await,
            Setting::Light { on, brightness } => self.set_light(on, brightness, times).await,
            Setting::Plug { .. } => Err(SendError::WrongKind),
        };
        if result.is_err() {
            // How things are now is worth knowing at once.
            self.due = Instant::now();
        }
        // An error only means that nobody waits any more.
        let _ = answer.send(result);
    }

    async fn set_fan(
        &mut self,
        on: Option<bool>,
        speed: Option<Level>,
        times: Times,
    ) -> Result<(), SendError> {
        if !self.described {
            self.describe(times.until).await.map_err(nothing_sent)?;
        }
        // Only a fan has speeds. A wrong ID in the settings could be a fireplace.
        let max_speed = self.max_speed.ok_or(SendError::Failed)?;
        let on = match (on, speed) {
            (Some(on), _) => on,
            (None, Some(_)) => {
                // Asked last: a speed would turn on a fan that somebody just turned off.
                let state = self.state(times.until).await.map_err(nothing_sent)?;
                let on = switch(&state, "power").ok_or(SendError::Failed)?;
                if !on {
                    self.speed.wait(speed);
                    self.take(&state);
                    return Ok(());
                }
                on
            }
            (None, None) => return Ok(()),
        };
        if !on {
            self.act("TurnOff", None, times).await?;
            self.speed.wait(speed);
            return self
                .confirm(times.until, |state| switch(state, "power") == Some(false))
                .await;
        }
        let Some(level) = speed.or(self.speed.waiting()) else {
            self.act("TurnOn", None, times).await?;
            return self
                .confirm(times.until, |state| switch(state, "power") == Some(true))
                .await;
        };
        let speed = to_speed(level, max_speed);
        // This turns the fan on, too.
        self.act("SetSpeed", Some(speed), times).await?;
        self.speed.done(level);
        self.confirm(times.until, |state| {
            switch(state, "power") == Some(true) && number(state, "speed") == Some(speed)
        })
        .await
    }

    async fn set_light(
        &mut self,
        on: Option<bool>,
        brightness: Option<Level>,
        times: Times,
    ) -> Result<(), SendError> {
        let on = match (on, brightness) {
            (Some(on), _) => on,
            (None, Some(_)) => {
                let state = self.state(times.until).await.map_err(nothing_sent)?;
                let on = switch(&state, "light").ok_or(SendError::Failed)?;
                if !on {
                    self.brightness.wait(brightness);
                    self.take(&state);
                    return Ok(());
                }
                on
            }
            (None, None) => return Ok(()),
        };
        if !on {
            self.act("TurnLightOff", None, times).await?;
            self.brightness.wait(brightness);
            return self
                .confirm(times.until, |state| switch(state, "light") == Some(false))
                .await;
        }
        let level = brightness.or(self.brightness.waiting());
        let mut lit = false;
        if let Some(level) = level {
            self.act("SetBrightness", Some(level.percent()), times)
                .await?;
            self.brightness.done(level);
            // The docs don't say whether this turns the light on. Turning it on twice isn't safe:
            // for some lights that is the same button as off.
            let state = self.state(times.until).await;
            let state = state.map_err(|_| SendError::NotConfirmed)?;
            lit = switch(&state, "light").ok_or(SendError::NotConfirmed)?;
        }
        if !lit {
            let sent = self.act("TurnLightOn", None, times).await;
            sent.map_err(|why| match why {
                // The brightness did go out.
                SendError::Offline if level.is_some() => SendError::NotConfirmed,
                _ => why,
            })?;
        }
        self.confirm(times.until, |state| {
            // A Bond may round it.
            let near = |level: Level| {
                number(state, "brightness").is_some_and(|now| now.abs_diff(level.percent()) <= 5)
            };
            switch(state, "light") == Some(true) && level.is_none_or(near)
        })
        .await
    }

    /// Sends one order, once. After an error nobody repeats it: it may have arrived.
    async fn act(
        &mut self,
        action: &str,
        argument: Option<u8>,
        times: Times,
    ) -> Result<(), SendError> {
        if Instant::now() >= times.leave_by {
            return Err(SendError::Offline);
        }
        let sent = self.client.act(action, argument, times).await;
        sent.map_err(|problem| {
            log(format_args!("{}: {action}: {problem}", self.name));
            if matches!(
                problem,
                Problem::NoConnection | Problem::NoAnswer | Problem::Token
            ) {
                self.lost(problem);
            }
            match problem {
                Problem::NoConnection => SendError::Offline,
                Problem::NoAnswer | Problem::Odd => SendError::NotConfirmed,
                _ => SendError::Failed,
            }
        })
    }

    /// Looks at what came of an order, so that the new state is known before anyone hears that it
    /// worked.
    async fn confirm(
        &mut self,
        until: Instant,
        done: impl Fn(&Value) -> bool,
    ) -> Result<(), SendError> {
        for look in 1..=LOOKS_AFTER_ORDER {
            // Its own time, not what is left of the order's: that would look like a silent Bond.
            let state = match self.state(self.answer_by()).await {
                Ok(state) => state,
                Err(problem) => {
                    self.lost(problem);
                    break;
                }
            };
            let done = done(&state);
            if done || look == LOOKS_AFTER_ORDER {
                self.take(&state);
            }
            if done {
                return Ok(());
            }
            if Instant::now() >= until {
                self.take(&state);
                break;
            }
            sleep(BETWEEN_LOOKS_AFTER_ORDER).await;
        }
        Err(SendError::NotConfirmed)
    }
}
