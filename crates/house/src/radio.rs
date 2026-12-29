//! Runs lights, plugs and sensors on Zigbee and Z-Wave, through Zigbee2MQTT, Z-Wave
//! JS UI and an MQTT broker.
//!
//! One task has the connection to the broker and hears everything. What a sensor says goes to the hub
//! from there. Each light and plug has a task of its own, see [`lamp`].

mod heard;
mod lamp;
mod mqtt;
#[cfg(test)]
mod tests;
mod zigbee;
mod zwave;

use std::collections::BTreeSet;
use std::time::Duration;

use jiff::Timestamp;
use rules::{Kind, Leak, State};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until};

use crate::hub::{Driver, Link, SendError, drive};
use crate::log;
use crate::settings::{self, Speech, Unit};
use heard::{Heard, Said, Session, Trouble, Watts};
use lamp::Lamp;
use mqtt::{Client, Event, Message, Problem};
pub(crate) use mqtt::{Password, read_password};
use zwave::Reach;

/// How often to ask, and how long to wait.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    /// A light or a plug that answers is asked this often, or more often when the settings want to know
    /// sooner that it is gone.
    look_every: Duration,
    /// After a connection or a change. While nothing comes back, each wait is three times the last.
    first_look: Duration,
    /// After an order, or right before one. Each wait is twice the last.
    ask_again: Duration,
    /// After this, nobody asks any more what came of an order.
    confirm_within: Duration,
    /// Without a broker.
    try_again: Duration,
    answer_within: Duration,
}

pub(crate) const PACE: Pace = Pace {
    look_every: Duration::from_secs(60),
    first_look: Duration::from_secs(1),
    ask_again: Duration::from_millis(300),
    confirm_within: Duration::from_secs(10),
    try_again: Duration::from_secs(5),
    answer_within: Duration::from_secs(4),
};

/// An order that left just in time still has this long to reach the broker.
const LAST_MOMENT: Duration = Duration::from_secs(1);
/// Questions and orders on their way to the broker. More are refused.
const WAITING: usize = 256;
/// Not everybody asks at once after a reconnect: each waits this much longer than the one before it.
const APART: Duration = Duration::from_millis(50);

/// The topics of one device.
struct Topics {
    /// Where the program says how it is.
    state: String,
    set: String,
    /// `None`: it can't be asked.
    ask: Option<String>,
    /// Where the program says whether it reaches the device, if it does.
    status: Option<String>,
}

impl Topics {
    /// `None`: the settings don't have such a program.
    fn new(settings: &settings::Mqtt, device: &settings::OnRadio) -> Option<Self> {
        Some(match device.speech {
            Speech::Zigbee => zigbee::topics(settings.zigbee2mqtt.as_ref()?, &device.topic),
            Speech::ZWave => zwave::topics(settings.zwave.as_ref()?, &device.topic),
        })
    }
}

/// A message from a light or a plug to the radio program.
struct Outgoing {
    /// It is only meant for this connection.
    session: Option<Session>,
    topic: String,
    payload: String,
    /// After this it doesn't go out any more.
    by: Instant,
    /// Only for an order.
    sent: Option<oneshot::Sender<Result<(), SendError>>>,
}

impl Outgoing {
    fn answer(self, result: Result<(), SendError>) {
        if let Some(sent) = self.sent {
            // An error only means that nobody waits any more.
            let _ = sent.send(result);
        }
    }
}

/// Runs everything behind one broker. It never returns.
pub(crate) async fn run(
    settings: settings::Mqtt,
    password: Password,
    drivers: Vec<Driver>,
    pace: Pace,
) {
    // One sender stays here, so it never closes.
    let (out, outgoing) = mpsc::channel(WAITING);
    let mut things = Vec::new();
    // They stop when this one does.
    let mut lamps = JoinSet::new();
    let mut turn = Duration::ZERO;
    for driver in drivers {
        let mut all = settings.devices.iter();
        let Some(device) = all.find(|device| *device.name == *driver.link.name()) else {
            continue;
        };
        let Some(topics) = Topics::new(&settings, device) else {
            continue;
        };
        let speech = device.speech;
        let (heard, hears) = watch::channel(Heard::default());
        // The pretend world doesn't reach a real device: that end is dropped here.
        let Driver {
            link,
            kind,
            dimmable,
            jobs,
            world: _,
        } = driver;
        things.push(Thing {
            link: link.clone(),
            kind,
            dimmable,
            measured: device.measured,
            unit: device.unit,
            speech,
            topic: topics.state.clone(),
            status_topic: topics.status.clone(),
            heard,
            told: None,
            told_old_water: false,
            told_water: None,
        });
        if things.last().is_some_and(Thing::is_lamp) {
            let ends = (hears, out.clone());
            let light = (kind, dimmable);
            let topics = (speech, topics);
            let driver_link = link.clone();
            let mut lamp = Lamp::new(link, light, jobs, topics, device.max_age, pace, ends);
            lamp.turn = turn;
            turn += APART;
            lamps.spawn(drive(vec![driver_link], lamp.run()));
        }
    }
    let mut radio = Radio {
        programs: Program::all(&settings),
        settings,
        password,
        pace,
        things,
        outgoing,
        sessions: 0,
        told: None,
    };
    loop {
        let problem = radio.connection().await;
        radio.over();
        radio.tell(Err(problem));
        tokio::select! {
            () = sleep(pace.try_again) => {}
            () = refuse(&mut radio.outgoing) => {}
        }
    }
}

/// Without a connection nothing goes out, and nothing waits for the next one. It never returns.
async fn refuse(outgoing: &mut mpsc::Receiver<Outgoing>) {
    while let Some(message) = outgoing.recv().await {
        message.answer(Err(SendError::Offline));
    }
}

/// Zigbee2MQTT or Z-Wave JS UI.
struct Program {
    speech: Speech,
    /// Where it says whether it is there, and what it said there last on this connection.
    statuses: Vec<(String, Option<bool>)>,
    session: Option<Session>,
    /// What the log says about it, once it says something.
    told: Option<bool>,
}

impl Program {
    fn new(speech: Speech, topics: impl IntoIterator<Item = String>) -> Self {
        Self {
            speech,
            statuses: topics.into_iter().map(|topic| (topic, None)).collect(),
            session: None,
            told: None,
        }
    }

    /// The ones from the settings.
    fn all(settings: &settings::Mqtt) -> Vec<Self> {
        let zigbee = settings.zigbee2mqtt.as_ref();
        let zigbee = zigbee.map(|base| Self::new(Speech::Zigbee, [zigbee::status_topic(base)]));
        let zwave = settings.zwave.as_ref();
        let zwave = zwave.map(|name| Self::new(Speech::ZWave, zwave::status_topics(name)));
        zigbee.into_iter().chain(zwave).collect()
    }

    /// `None`: this isn't one of its topics. What makes no sense is no sign that it is there.
    fn hear(&mut self, message: &Message) -> Option<bool> {
        let mut statuses = self.statuses.iter_mut();
        let (_, status) = statuses.find(|(topic, _)| *topic == message.topic)?;
        let payload = message.payload.as_deref();
        let said = payload.and_then(match self.speech {
            Speech::Zigbee => zigbee::read_status,
            Speech::ZWave => zwave::read_status,
        });
        *status = Some(said == Some(true));
        let there = (self.statuses.iter()).all(|(_, there)| *there != Some(false));
        if self.told != Some(there) {
            let name = match self.speech {
                Speech::Zigbee => "zigbee2mqtt",
                Speech::ZWave => "zwave-js-ui",
            };
            let what = if there { "it is there" } else { "it is gone" };
            log(format_args!("{name}: {what}"));
            self.told = Some(there);
        }
        Some(said == Some(true))
    }
}

struct Radio {
    settings: settings::Mqtt,
    password: Password,
    pace: Pace,
    programs: Vec<Program>,
    things: Vec<Thing>,
    outgoing: mpsc::Receiver<Outgoing>,
    /// How many there were.
    sessions: u64,
    /// What the log says about the broker, once it says something.
    told: Option<Result<(), Problem>>,
}

impl Radio {
    /// One connection to the broker, from its start to its end.
    async fn connection(&mut self) -> Problem {
        let settings = &self.settings;
        let connect = Client::connect(
            settings.address,
            &settings.user,
            &self.password,
            self.pace.answer_within,
        );
        let client = tokio::select! {
            client = connect => client,
            () = refuse(&mut self.outgoing) => return Problem::NoConnection,
        };
        let mut client = match client {
            Ok(client) => client,
            Err(problem) => return problem,
        };
        for program in 0..self.programs.len() {
            self.begin(program, None);
        }
        let devices = self.things.iter();
        let devices = devices.flat_map(|thing| [Some(&thing.topic), thing.status_topic.as_ref()]);
        let programs = self.programs.iter().flat_map(|program| &program.statuses);
        // A device can have two lights in it, and one status.
        let topics: BTreeSet<&str> = (devices.flatten().map(|topic| &**topic))
            .chain(programs.map(|(topic, _)| &**topic))
            .collect();
        if let Err(problem) = client.listen(topics.into_iter()).await {
            return problem;
        }
        loop {
            let (ping_at, give_up) = (client.ping_at, client.give_up());
            let result = tokio::select! {
                event = client.next() => event.map(|event| match event {
                    Event::Listening => self.tell(Ok(())),
                    Event::Pong => {}
                    Event::Message(message) => self.hear(&message),
                }),
                Some(message) = self.outgoing.recv() => self.send(&mut client, message).await,
                () = sleep_until(ping_at) => client.ping().await,
                () = sleep_until(give_up) => Err(Problem::NoAnswer),
            };
            if let Err(problem) = result {
                return problem;
            }
        }
    }

    fn tell(&mut self, now: Result<(), Problem>) {
        if self.told != Some(now) {
            match now {
                Ok(()) => log(format_args!("mqtt: connected")),
                Err(problem) => log(format_args!("mqtt: {problem}")),
            }
            self.told = Some(now);
        }
    }

    async fn send(&self, client: &mut Client, message: Outgoing) -> Result<(), Problem> {
        let now = Instant::now();
        let mut programs = self.programs.iter();
        let current = programs.any(|it| it.session.is_some() && it.session == message.session);
        if !current || now >= message.by {
            message.answer(Err(SendError::Offline));
            return Ok(());
        }
        let give_up = if message.sent.is_some() {
            message.by.max(now + LAST_MOMENT)
        } else {
            now + self.pace.answer_within
        };
        let sent = client.publish(&message.topic, &message.payload, give_up);
        let sent = sent.await;
        // Part of it may be out.
        message.answer(sent.map_err(|_| SendError::NotConfirmed));
        sent
    }

    /// From now on, only what this program newly says counts. `gone`: when it was said that it is gone,
    /// if this isn't a new connection.
    fn begin(&mut self, program: usize, gone: Option<Instant>) {
        self.sessions += 1;
        let session = Some(Session(self.sessions));
        if let Some(program) = self.programs.get_mut(program) {
            program.session = session;
            if gone.is_none() {
                for (_, there) in &mut program.statuses {
                    *there = None;
                }
            }
            forget(&mut self.things, program.speech, session, gone);
        }
    }

    fn over(&mut self) {
        for program in &mut self.programs {
            program.session = None;
            forget(&mut self.things, program.speech, None, None);
        }
    }

    fn hear(&mut self, message: &Message) {
        let mut programs = self.programs.iter_mut().enumerate();
        let status = programs.find_map(|(at, it)| Some((at, it.speech, it.hear(message)?)));
        match status {
            Some((_, speech, true)) => {
                for thing in self.things.iter().filter(|thing| thing.speech == speech) {
                    thing.heard.send_modify(|heard| heard.starts += 1);
                }
            }
            // Not the end of it. The broker can say this late, when the program is long back. So we go on
            // asking, and what a device says after this counts again.
            Some((at, _, false)) => self.begin(at, Some(Instant::now())),
            None => {
                for thing in &mut self.things {
                    if thing.topic == message.topic {
                        thing.hear(message);
                    } else if thing.status_topic.as_ref() == Some(&message.topic) {
                        thing.hear_reach(message);
                    }
                }
            }
        }
    }
}

/// Nothing is known any more about the devices of this program.
fn forget(things: &mut [Thing], speech: Speech, session: Option<Session>, gone: Option<Instant>) {
    for thing in things.iter_mut().filter(|thing| thing.speech == speech) {
        thing.heard.send_modify(|heard| heard.begin(session, gone));
        if !thing.is_lamp() {
            thing.link.lost();
        }
    }
}

/// One device, as the connection sees it.
struct Thing {
    link: Link,
    kind: Kind,
    dimmable: bool,
    /// Its watts matter to a rule.
    measured: bool,
    unit: Option<Unit>,
    speech: Speech,
    topic: String,
    status_topic: Option<String>,
    /// For a light or a plug, its own task listens to this.
    heard: watch::Sender<Heard>,
    /// What the log said last about its messages. `None`: nothing is wrong with them.
    told: Option<Trouble>,
    /// Somebody was told that this sensor was wet some time ago, and it hasn't said "dry" since.
    told_old_water: bool,
    /// The time of the last "wet" that the hub heard of. A program that remembers it sends it again.
    told_water: Option<Timestamp>,
}

struct Thermometer {
    unit: Unit,
    previous: Option<i16>,
}

impl Thermometer {
    fn read(&self, message: &Map<String, Value>, value: &Value) -> Option<State> {
        // A unit on the value has to agree. Zigbee's temperature_unit can be for the display alone.
        if let Some(unit) = message.get("unit") {
            match (self.unit, unit.as_str()?) {
                (Unit::Celsius, "°C" | "C" | "celsius")
                | (Unit::Fahrenheit, "°F" | "F" | "fahrenheit") => {}
                _ => return None,
            }
        }
        let degrees = value.as_f64()?;
        let f = match self.unit {
            Unit::Celsius => degrees * 9.0 / 5.0 + 32.0,
            Unit::Fahrenheit => degrees,
        };
        if !(-60.0..=160.0).contains(&f) {
            return None;
        }
        // A little either side of the halfway mark, keep the last whole degree.
        let keep = self
            .previous
            .filter(|old| (f - f64::from(*old)).abs() < 0.75);
        Some(State::Temperature(Some(keep.unwrap_or(f.round() as i16))))
    }
}

impl Thing {
    /// It can be asked, and takes orders.
    const fn is_lamp(&self) -> bool {
        matches!(self.kind, Kind::Light | Kind::Plug)
    }

    /// The program says whether it reaches the device.
    fn hear_reach(&self, message: &Message) {
        // A message that was too long makes no sense either.
        let payload = message.payload.as_deref().unwrap_or_default();
        if let Reach::Dead(when) = zwave::read_reach(payload) {
            self.heard
                .send_modify(|heard| heard.died(when, Timestamp::now()));
            if !self.is_lamp() && self.heard.borrow().sensor.is_none() {
                self.link.lost();
            }
        }
    }

    fn hear(&mut self, message: &Message) {
        let read = match self.speech {
            Speech::Zigbee => zigbee::read,
            Speech::ZWave => zwave::read,
        };
        let payload = message.payload.as_deref();
        let thermometer = self.unit.map(|unit| Thermometer {
            unit,
            previous: self.link.temperature(),
        });
        let said = payload.and_then(|it| read(self.kind, self.dimmable, it, thermometer));
        let sensor = said.as_ref().and_then(|said| said.sensor);
        let wet = sensor == Some(State::Leak(Leak::Wet));
        let heard = said.as_ref().and_then(|said| said.heard);
        if sensor == Some(State::Leak(Leak::Dry)) {
            // Whether it is believed or not: water after that is new.
            self.told_old_water = false;
        }
        // Some programs count only whole seconds, so it can be wet again at the same time.
        let was_dry = self.heard.borrow().sensor == Some(State::Leak(Leak::Dry));
        if message.retained && self.speech == Speech::Zigbee {
            // The broker kept it. For Z-Wave, the value's own time says how old it is.
            if wet {
                self.was_wet(heard, true);
            }
            return;
        }
        let (now, clock) = (Instant::now(), Timestamp::now());
        let mut result = Err(Trouble::Odd);
        self.heard.send_modify(|heard| match &said {
            Some(said) => result = heard.take(said, self.speech, now, clock),
            None => heard.forget(),
        });
        if self.told != result.err() {
            self.told = result.err();
            if let Err(trouble) = result {
                let trouble = trouble.with(self.speech);
                log(format_args!("{}: {trouble}", self.link.name()));
            }
        }
        if self.is_lamp() {
            if self.measured
                && let Some(said) = said
            {
                self.pass_on_watts(&said);
            }
            return;
        }
        let known = {
            let heard = self.heard.borrow();
            heard.sensor.zip(heard.at()).zip(heard.stamp())
        };
        match known {
            Some((_, stamp)) if wet && self.told_water == Some(stamp) && !was_dry => {}
            // The hub knows what to do with an old one.
            Some(((state, at), stamp)) => {
                self.told_old_water = false;
                if state == State::Leak(Leak::Wet) {
                    self.told_water = Some(stamp);
                }
                self.link.report_at(state, Some(at));
            }
            None => {
                self.link.lost();
                if wet {
                    self.was_wet(heard, message.retained);
                }
            }
        }
    }

    /// From here, not from the task of the plug: that one looks only at the newest message, and is busy
    /// during an order. A rule has to see each time that the watts were low.
    fn pass_on_watts(&self, said: &Said) {
        let heard = self.heard.borrow();
        // Otherwise it was an old message, or one that isn't believed.
        let at = heard.at().filter(|_| heard.stamp() == said.heard);
        match (said.watts, at) {
            (Some(Watts::Known(watts)), Some(at)) => self.link.measured(Some(watts), at),
            (Some(Watts::Odd), Some(at)) => self.link.measured(None, at),
            _ => {}
        }
    }

    /// It was wet, and nobody knows when. That isn't how it is now, but somebody should look. Once is
    /// enough, until it was dry. `heard`: when, if the program says so.
    ///
    /// `kept`: the broker gives it to us at the start of a connection. With another time than the last
    /// one it is new water: nobody told us whether it was dry in between, because we weren't there.
    fn was_wet(&mut self, heard: Option<Timestamp>, kept: bool) {
        let told = std::mem::replace(&mut self.told_old_water, true);
        let is_new = match heard {
            Some(_) => heard != self.told_water && (kept || !told),
            None => !told,
        };
        self.told_water = heard.or(self.told_water);
        if is_new {
            self.link.was_wet();
        }
    }
}
