//! A pretend MQTT broker with a pretend Zigbee2MQTT and a pretend Z-Wave JS UI behind it, on this
//! computer only. They say things the way versions 2.14.4 and 11.28.1 do. The driver's tests use it too.
//!
//! ```sh
//! cargo run -p house --example pretend-radio -- 7150 house made-up-password
//! ```
//!
//! It has the devices `lantern-fish`, `whale-kettle`, `kelp-sink` and `shell-window`, on both. On Z-Wave
//! they are `lantern-fish/level`, `whale-kettle/on`, `kelp-sink/water` and `shell-window/open`, and each
//! is asked every ten seconds. Then type:
//!
//! - `kelp-sink {"water_leak": true}`: the device itself says it.
//! - `lantern-fish deaf`, or `stubborn`, `fades`, `fine`: how it takes what it is told.
//! - `kelp-sink/water 2`, or `lantern-fish/level deaf`: the same on Z-Wave.
//! - `offline`, `online` or `remember`: Zigbee2MQTT ends, starts, and sends what it remembers.
//! - `gone`, `stuck` or `fine`: the broker.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    dead_code
)]

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::sleep;

const BASE: &str = "zigbee2mqtt/";
const WAVES: &str = "zwave/";
/// How long a device takes to answer.
const RADIO: Duration = Duration::from_millis(20);
const FADE: Duration = Duration::from_millis(700);

/// How the broker is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Fine,
    /// It reads nothing and says nothing, and the connections stay.
    Stuck,
    Gone,
}

/// How a device takes what it is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Fine,
    /// Out of reach. On Z-Wave the program notices and says so.
    Deaf,
    /// The program has lost its radio and doesn't know it. Only for Z-Wave.
    Lost,
    /// It says that it got an order, and does nothing. Zigbee2MQTT assumes that it did.
    Stubborn,
    /// It takes a while to get to a brightness.
    Fades,
}

struct Thing {
    /// How it really is.
    real: Map<String, Value>,
    /// What Zigbee2MQTT remembers.
    remembered: Map<String, Value>,
    /// When Zigbee2MQTT last heard it, in milliseconds.
    seen: u64,
    way: Way,
}

/// One value of a device on Z-Wave.
struct Wave {
    real: Value,
    /// What Z-Wave JS UI remembers, and when it heard it.
    remembered: (Value, u64),
    way: Way,
}

struct World {
    things: BTreeMap<String, Thing>,
    /// By the name of the device and of the value, such as `lantern-fish/level`.
    waves: BTreeMap<String, Wave>,
    /// What the broker keeps for whoever comes.
    kept: BTreeMap<String, String>,
    connections: Vec<mpsc::UnboundedSender<Vec<u8>>>,
    /// Every topic that somebody listened to or wrote to.
    topics: Vec<String>,
    /// The orders that arrived, such as `whale-kettle {"state":"ON"}`.
    orders: Vec<String>,
    /// The same for questions.
    questions: Vec<String>,
}

#[derive(Clone)]
pub struct PretendRadio {
    pub address: SocketAddr,
    user: Arc<str>,
    password: Arc<str>,
    mood: watch::Sender<Mood>,
    world: Arc<Mutex<World>>,
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.unwrap().as_millis().try_into().unwrap()
}

fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("not an object"),
    }
}

impl PretendRadio {
    /// Port 0 takes any that is free.
    pub async fn start(port: u16, user: &str, password: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let kept = [(format!("{BASE}bridge/state"), online(true))];
        let radio = Self {
            address: listener.local_addr().unwrap(),
            user: user.into(),
            password: password.into(),
            mood: watch::Sender::new(Mood::Fine),
            world: Arc::new(Mutex::new(World {
                things: BTreeMap::new(),
                waves: BTreeMap::new(),
                kept: kept.into(),
                connections: Vec::new(),
                topics: Vec::new(),
                orders: Vec::new(),
                questions: Vec::new(),
            })),
        };
        tokio::spawn(radio.clone().serve(listener));
        radio
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    /// A device that Zigbee2MQTT heard an hour ago.
    pub fn add(&self, name: &str, state: Value) {
        let state = map(state);
        let thing = Thing {
            real: state.clone(),
            remembered: state,
            seen: now() - 3_600_000,
            way: Way::Fine,
        };
        self.world().things.insert(name.into(), thing);
    }

    pub fn mood(&self, mood: Mood) {
        if mood == Mood::Gone {
            self.world().connections.clear();
        }
        self.mood.send_replace(mood);
    }

    pub fn way(&self, name: &str, way: Way) {
        let mut world = self.world();
        if let Some(wave) = world.waves.get_mut(name) {
            wave.way = way;
        } else {
            world.things.get_mut(name).unwrap().way = way;
        }
    }

    /// A value on Z-Wave that was heard an hour ago.
    pub fn add_wave(&self, name: &str, value: Value) {
        let wave = Wave {
            real: value.clone(),
            remembered: (value, now() - 3_600_000),
            way: Way::Fine,
        };
        self.world().waves.insert(name.into(), wave);
    }

    /// The device on Z-Wave changes, and says so.
    pub fn wave(&self, name: &str, value: Value) {
        self.world().waves.get_mut(name).unwrap().real = value;
        self.poll(name);
    }

    /// Z-Wave JS UI asks the device how it is.
    pub fn poll(&self, name: &str) {
        let is_deaf = {
            let mut world = self.world();
            let wave = world.waves.get_mut(name).unwrap();
            if wave.way == Way::Lost {
                return;
            }
            let time = now().max(wave.remembered.1 + 1);
            if wave.way != Way::Deaf {
                wave.remembered = (wave.real.clone(), time);
            }
            wave.way == Way::Deaf
        };
        if is_deaf {
            let (device, _) = name.split_once('/').unwrap();
            let dead = json!({ "time": now(), "value": false, "status": "Dead", "nodeId": 3 });
            self.send(&format!("{WAVES}{device}/status"), &dead.to_string());
        } else {
            self.send(&format!("{WAVES}{name}"), &self.wave_message(name));
        }
    }

    pub fn wave_message(&self, name: &str) -> String {
        let (value, time) = self.world().waves[name].remembered.clone();
        json!({ "time": time, "value": value }).to_string()
    }

    async fn wave_order(self, name: String, order: String) {
        let Some(way) = self.world().waves.get(&name).map(|wave| wave.way) else {
            return;
        };
        sleep(RADIO).await;
        let order = map(serde_json::from_str(&order).unwrap());
        let value = order["value"].clone();
        match way {
            Way::Deaf | Way::Stubborn | Way::Lost => return self.poll(&name),
            Way::Fine => {}
            Way::Fades => {
                self.wave(&name, json!(value.as_u64().unwrap() / 2));
                sleep(FADE).await;
            }
        }
        self.wave(&name, value);
    }

    pub fn orders(&self) -> Vec<String> {
        self.world().orders.clone()
    }

    pub fn questions(&self) -> Vec<String> {
        self.world().questions.clone()
    }

    pub fn topics(&self) -> Vec<String> {
        self.world().topics.clone()
    }

    /// The device changes, and nobody hears it.
    pub fn change_quietly(&self, name: &str, state: Value) {
        let mut world = self.world();
        world.things.get_mut(name).unwrap().real.extend(map(state));
    }

    /// The device changes and says so, and Zigbee2MQTT passes it on with all that it remembers.
    pub fn say(&self, name: &str, state: Value) {
        self.change_quietly(name, state.clone());
        self.hear(name, map(state));
    }

    /// Something comes from the device.
    fn hear(&self, name: &str, what: Map<String, Value>) {
        {
            let mut world = self.world();
            let thing = world.things.get_mut(name).unwrap();
            thing.seen = thing.seen.max(now() - 1) + 1;
            thing.remembered.extend(what);
        }
        self.publish(name);
    }

    /// Zigbee2MQTT sends what it remembers, as it is, with the time when it last heard the device.
    pub fn publish(&self, name: &str) {
        let message = self.message(name);
        self.send(&format!("{BASE}{name}"), &message);
    }

    pub fn message(&self, name: &str) -> String {
        let world = self.world();
        let thing = &world.things[name];
        let mut message = thing.remembered.clone();
        message.insert("last_seen".into(), thing.seen.into());
        message.insert("linkquality".into(), 120.into());
        Value::Object(message).to_string()
    }

    /// Everything that Zigbee2MQTT remembers, as after its start.
    pub fn remember(&self) {
        let names: Vec<_> = self.world().things.keys().cloned().collect();
        for name in names {
            self.publish(&name);
        }
    }

    /// Zigbee2MQTT comes or goes. Both ways the broker keeps the message.
    pub fn there(&self, there: bool) {
        self.keep(&format!("{BASE}bridge/state"), &online(there));
        self.send(&format!("{BASE}bridge/state"), &online(there));
    }

    /// The broker gives this to whoever comes from now on.
    pub fn keep(&self, topic: &str, payload: &str) {
        self.world().kept.insert(topic.into(), payload.into());
    }

    /// The broker sends anything at all, now.
    pub fn send(&self, topic: &str, payload: &str) {
        self.send_bytes(&message(topic, payload.as_bytes(), false));
    }

    pub fn send_bytes(&self, bytes: &[u8]) {
        if *self.mood.borrow() == Mood::Fine {
            let sent = |to: &mpsc::UnboundedSender<_>| to.send(bytes.to_vec()).is_ok();
            self.world().connections.retain(sent);
        }
    }

    async fn serve(self, listener: TcpListener) {
        let mut mood = self.mood.subscribe();
        let mut listener = Some(listener);
        loop {
            mood.wait_for(|mood| *mood != Mood::Gone).await.unwrap();
            let here = match listener.take() {
                Some(listener) => listener,
                None => TcpListener::bind(self.address).await.unwrap(),
            };
            loop {
                tokio::select! {
                    Ok((stream, _)) = here.accept() => {
                        let radio = self.clone();
                        tokio::spawn(async move { radio.connection(stream).await });
                    }
                    _ = mood.wait_for(|mood| *mood == Mood::Gone) => break,
                }
            }
        }
    }

    async fn connection(self, stream: TcpStream) -> io::Result<()> {
        let (mut from, mut to) = stream.into_split();
        let (out, mut outgoing) = mpsc::unbounded_channel::<Vec<u8>>();
        self.world().connections.push(out.clone());
        // It ends when nobody has the sender any more.
        let talk = async {
            while let Some(bytes) = outgoing.recv().await {
                to.write_all(&bytes).await?;
            }
            Ok(())
        };
        let answers = out.downgrade();
        drop(out);
        let listen = async {
            let mut mood = self.mood.subscribe();
            loop {
                let _ = mood.wait_for(|mood| *mood != Mood::Stuck).await;
                let (kind, body) = tokio::select! {
                    biased;
                    _ = mood.wait_for(|mood| *mood == Mood::Stuck) => continue,
                    packet = packet(&mut from) => packet?,
                };
                let Some(out) = answers.upgrade() else {
                    return Ok(());
                };
                for answer in self.answer(kind, &body) {
                    let _ = out.send(answer);
                }
            }
        };
        tokio::select! {
            end = talk => end,
            end = listen => end,
        }
    }

    fn answer(&self, kind: u8, body: &[u8]) -> Vec<Vec<u8>> {
        match kind >> 4 {
            1 => {
                let mut rest = &body[10..];
                let _name = text(&mut rest);
                let right = text(&mut rest) == *self.user && text(&mut rest) == *self.password;
                vec![vec![0x20, 2, 0, if right { 0 } else { 5 }]]
            }
            8 => {
                let mut rest = &body[2..];
                let mut answers = vec![vec![0x90, 2, body[0], body[1]]];
                while !rest.is_empty() {
                    let topic = text(&mut rest);
                    rest = &rest[1..];
                    answers[0][1] += 1;
                    answers[0].push(0);
                    let mut world = self.world();
                    if let Some(kept) = world.kept.get(&topic) {
                        answers.push(message(&topic, kept.as_bytes(), true));
                    }
                    world.topics.push(topic);
                }
                answers
            }
            12 => vec![vec![0xd0, 0]],
            3 => {
                let mut rest = body;
                let topic = text(&mut rest);
                self.world().topics.push(topic.clone());
                let payload = String::from_utf8(rest.to_vec()).unwrap();
                if let Some(name) = topic.strip_prefix(WAVES) {
                    let name = name.strip_suffix("/set").unwrap_or(name);
                    self.world().orders.push(format!("{name} {payload}"));
                    tokio::spawn(self.clone().wave_order(name.into(), payload));
                    return Vec::new();
                }
                let name = topic.strip_prefix(BASE).unwrap_or_default();
                if let Some(name) = name.strip_suffix("/set") {
                    self.world().orders.push(format!("{name} {payload}"));
                    tokio::spawn(self.clone().set(name.into(), payload));
                } else if let Some(name) = name.strip_suffix("/get") {
                    self.world().questions.push(format!("{name} {payload}"));
                    tokio::spawn(self.clone().get(name.into(), payload));
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn way_of(&self, name: &str) -> Way {
        let world = self.world();
        let there = world.kept[&format!("{BASE}bridge/state")] == online(true);
        let thing = world.things.get(name).filter(|_| there);
        thing.map_or(Way::Deaf, |thing| thing.way)
    }

    async fn set(self, name: String, order: String) {
        let way = self.way_of(&name);
        if way == Way::Deaf {
            return;
        }
        sleep(RADIO).await;
        let mut order = map(serde_json::from_str(&order).unwrap());
        let is_on = |state: Option<&Value>| state == Some(&json!("ON"));
        let dims = order.contains_key("brightness");
        if order.get("state") == Some(&Value::Null) {
            order.remove("state");
            if !is_on(self.world().things[&name].real.get("state")) {
                order.clear();
            }
        } else if dims {
            // Like a real one: a brightness turns it on.
            order.insert("state".into(), json!("ON"));
        }
        let level = order.get("brightness").cloned();
        if way != Way::Stubborn {
            let mut first = order.clone();
            if way == Way::Fades && dims {
                first.insert("brightness".into(), json!(9));
            }
            self.change_quietly(&name, Value::Object(first));
        }
        // The device says that it got something. So everything that is remembered goes out, still
        // from before the order.
        self.hear(&name, Map::new());
        // And now what it should be, whether it is or not.
        self.world()
            .things
            .get_mut(&name)
            .unwrap()
            .remembered
            .extend(order);
        self.publish(&name);
        if let (Way::Fades, Some(level)) = (way, level) {
            sleep(FADE).await;
            self.change_quietly(&name, json!({ "brightness": level }));
        }
    }

    async fn get(self, name: String, question: String) {
        for what in map(serde_json::from_str(&question).unwrap()).keys() {
            sleep(RADIO).await;
            // Also when it only went deaf since the question.
            if self.way_of(&name) == Way::Deaf {
                return;
            }
            let is = self.world().things[&name].real.get(what).cloned();
            self.hear(&name, is.map(|is| (what.clone(), is)).into_iter().collect());
        }
    }
}

fn online(online: bool) -> String {
    json!({ "state": if online { "online" } else { "offline" } }).to_string()
}

/// Reads a text off the front.
fn text(from: &mut &[u8]) -> String {
    let length = usize::from(u16::from_be_bytes([from[0], from[1]]));
    let text = str::from_utf8(&from[2..2 + length]).unwrap().to_owned();
    *from = &from[2 + length..];
    text
}

pub fn message(topic: &str, payload: &[u8], kept: bool) -> Vec<u8> {
    let mut bytes = vec![if kept { 0x31 } else { 0x30 }];
    let mut left = 2 + topic.len() + payload.len();
    while left > 127 {
        bytes.push(u8::try_from(left % 128).unwrap() | 0x80);
        left /= 128;
    }
    bytes.push(u8::try_from(left).unwrap());
    bytes.extend_from_slice(&u16::try_from(topic.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(topic.as_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

async fn packet(from: &mut OwnedReadHalf) -> io::Result<(u8, Vec<u8>)> {
    let kind = from.read_u8().await?;
    let (mut length, mut shift) = (0, 0);
    loop {
        let byte = from.read_u8().await?;
        length |= usize::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            break;
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body).await?;
    Ok((kind, body))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, user, password] = args.as_slice() else {
        panic!("usage: pretend-radio PORT USER PASSWORD");
    };
    let port = port.parse().expect("the port is a number");
    let radio = PretendRadio::start(port, user, password).await;
    radio.add("lantern-fish", json!({ "state": "OFF", "brightness": 180 }));
    radio.add("whale-kettle", json!({ "state": "OFF" }));
    radio.add("kelp-sink", json!({ "water_leak": false, "battery": 90 }));
    radio.add("shell-window", json!({ "contact": true, "battery": 80 }));
    let waves = [
        ("lantern-fish/level", json!(0)),
        ("whale-kettle/on", json!(false)),
        ("kelp-sink/water", json!(0)),
        ("shell-window/open", json!(23)),
    ];
    for (name, value) in &waves {
        radio.add_wave(name, value.clone());
    }
    let asks = radio.clone();
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_secs(10)).await;
            for (name, _) in &waves {
                asks.poll(name);
            }
        }
    });
    eprintln!("pretend-radio: listening on {}", radio.address);
    let (typed, mut lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if typed.send(line).is_err() {
                return;
            }
        }
    });
    while let Some(line) = lines.recv().await {
        if !play(&radio, line.trim()) {
            eprintln!("pretend-radio: no such thing");
        }
    }
    std::future::pending().await
}

fn play(radio: &PretendRadio, line: &str) -> bool {
    let Some((name, what)) = line.split_once(' ') else {
        match line {
            "offline" => radio.there(false),
            "online" => radio.there(true),
            "remember" => radio.remember(),
            "gone" => radio.mood(Mood::Gone),
            "stuck" => radio.mood(Mood::Stuck),
            "fine" => radio.mood(Mood::Fine),
            _ => return false,
        }
        return true;
    };
    let is_wave = radio.world().waves.contains_key(name);
    if !is_wave && !radio.world().things.contains_key(name) {
        return false;
    }
    match what {
        "deaf" => radio.way(name, Way::Deaf),
        "lost" if is_wave => radio.way(name, Way::Lost),
        "stubborn" => radio.way(name, Way::Stubborn),
        "fades" => radio.way(name, Way::Fades),
        "fine" => radio.way(name, Way::Fine),
        _ => match serde_json::from_str(what) {
            Ok(value) if is_wave => radio.wave(name, value),
            Ok(state @ Value::Object(_)) => radio.say(name, state),
            _ => return false,
        },
    }
    true
}
