//! Runs lights, plugs, door sensors and leak sensors on Zigbee, through Zigbee2MQTT and an MQTT broker.
//!
//! One task has the connection to the broker and hears everything. What a sensor says goes to the hub
//! from there. Each light and plug has a task of its own, see [`lamp`].

mod heard;
mod lamp;
mod mqtt;
#[cfg(test)]
mod tests;
mod zigbee;

use std::time::Duration;

use jiff::Timestamp;
use rules::{Kind, Leak, State};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, sleep_until};

use crate::hub::{Driver, Link, SendError};
use crate::log;
use crate::settings;
use heard::{Heard, Session, Trouble};
use lamp::Lamp;
use mqtt::{Client, Event, Message, Problem};
pub(crate) use mqtt::{Password, read_password};
use zigbee::Topics;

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
    let base = &settings.zigbee2mqtt;
    let mut things = Vec::new();
    let mut turn = Duration::ZERO;
    for driver in drivers {
        let mut all = settings.devices.iter();
        let Some(device) = all.find(|device| *device.name == *driver.link.name()) else {
            continue;
        };
        let topics = Topics::new(base, &device.topic);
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
            topic: topics.state.clone(),
            heard,
            told: None,
            told_old_water: false,
        });
        if things.last().is_some_and(Thing::is_lamp) {
            let ends = (hears, out.clone());
            let light = (kind, dimmable);
            let mut lamp = Lamp::new(link, light, jobs, topics, device.max_age, pace, ends);
            lamp.turn = turn;
            turn += APART;
            tokio::spawn(lamp.run());
        }
    }
    let mut radio = Radio {
        status_topic: zigbee::status_topic(base),
        settings,
        password,
        pace,
        things,
        outgoing,
        sessions: 0,
        session: None,
        told: None,
        there: None,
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

struct Radio {
    settings: settings::Mqtt,
    password: Password,
    pace: Pace,
    status_topic: String,
    things: Vec<Thing>,
    outgoing: mpsc::Receiver<Outgoing>,
    /// How many there were.
    sessions: u64,
    session: Option<Session>,
    /// What the log says about the broker, and about Zigbee2MQTT, once it says something.
    told: Option<Result<(), Problem>>,
    there: Option<bool>,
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
        self.begin();
        let devices = self.things.iter().map(|thing| &*thing.topic);
        let topics = devices.chain([&*self.status_topic]);
        if let Err(problem) = client.listen(topics).await {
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
        if message.session != self.session || now >= message.by {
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

    /// From now on, only what is new counts.
    fn begin(&mut self) {
        self.sessions += 1;
        self.session = Some(Session(self.sessions));
        self.forget();
    }

    fn over(&mut self) {
        self.session = None;
        self.forget();
    }

    /// Nothing is known any more.
    fn forget(&mut self) {
        for thing in &mut self.things {
            thing.heard.send_modify(|heard| {
                heard.session = self.session;
                heard.forget();
            });
            if !thing.is_lamp() {
                thing.link.lost();
            }
        }
    }

    fn hear(&mut self, message: &Message) {
        if message.topic == self.status_topic {
            let payload = message.payload.as_deref();
            // What makes no sense is no sign that it is there.
            let there = payload.and_then(zigbee::read_status) == Some(true);
            if self.there != Some(there) {
                let what = if there { "it is there" } else { "it is gone" };
                log(format_args!("zigbee2mqtt: {what}"));
                self.there = Some(there);
            }
            if there {
                for thing in &self.things {
                    thing.heard.send_modify(|heard| heard.starts += 1);
                }
            } else {
                // Not the end of it. The broker can say this late, when it is long back. So we go on
                // asking, and what a device says after this counts again.
                self.begin();
            }
            return;
        }
        let mut things = self.things.iter_mut();
        if let Some(thing) = things.find(|thing| thing.topic == message.topic) {
            thing.hear(message);
        }
    }
}

/// One device, as the connection sees it.
struct Thing {
    link: Link,
    kind: Kind,
    dimmable: bool,
    topic: String,
    /// For a light or a plug, its own task listens to this.
    heard: watch::Sender<Heard>,
    /// What the log said last about its messages. `None`: nothing is wrong with them.
    told: Option<Trouble>,
    /// Somebody was told that this sensor was wet some time ago.
    told_old_water: bool,
}

impl Thing {
    /// It can be asked, and takes orders.
    const fn is_lamp(&self) -> bool {
        matches!(self.kind, Kind::Light | Kind::Plug)
    }

    fn hear(&mut self, message: &Message) {
        let payload = message.payload.as_deref();
        let said = payload.and_then(|it| zigbee::read(self.kind, self.dimmable, it));
        let wet = said.as_ref().and_then(|said| said.sensor) == Some(State::Leak(Leak::Wet));
        if message.retained {
            // The broker kept it, for nobody knows how long.
            if wet {
                self.was_wet();
            }
            return;
        }
        let (now, clock) = (Instant::now(), Timestamp::now());
        let mut result = Err(Trouble::Odd);
        self.heard.send_modify(|heard| match &said {
            Some(said) => result = heard.take(said, now, clock),
            None => heard.forget(),
        });
        if self.told != result.err() {
            self.told = result.err();
            if let Err(trouble) = result {
                log(format_args!("{}: {trouble}", self.link.name()));
            }
        }
        if self.is_lamp() {
            return;
        }
        let known = {
            let heard = self.heard.borrow();
            heard.sensor.zip(heard.at())
        };
        match known {
            // The hub knows what to do with an old one.
            Some((state, at)) => {
                self.told_old_water = false;
                self.link.report_at(state, Some(at));
            }
            None => {
                self.link.lost();
                if wet {
                    self.was_wet();
                }
            }
        }
    }

    /// It was wet, and nobody knows when. That isn't how it is now, but somebody should look. Once is
    /// enough.
    fn was_wet(&mut self) {
        if !std::mem::replace(&mut self.told_old_water, true) {
            self.link.was_wet();
        }
    }
}
