//! The guard, and the only way out to the radio program. Whoever wants to know what this program can do at the
//! worst reads this file.
//!
//! The radio program can do everything with every device, a lock and its codes included. Only this file knows where
//! it is, which nodes are ours, and how to say something to it. The first two come from the settings file, which is
//! read here, and each node has to pass [`check`]. So the rest of this program may have mistakes: lights could then
//! be shown wrong, or be on when they shouldn't. But it can't write on this connection, name a node that isn't in
//! the settings, or make another command. The compiler sees to that, because all that could is private in here.
//!
//! Three things are elsewhere. `socket.rs` has the greeting, and packs each text that it gets from here. `lights.rs`
//! says when a node has to be looked at again. And `house.rs` opens the only other connection, to our service.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use std::{fmt, fs, io};

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncWriteExt as _, ReadBuf};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use zwave_lights::words::{Kind, State};

use crate::heard::{Node, Thing};
use crate::line::Problem;
use crate::socket;

/// The version of the radio program's language. From this one on it says when everything starts anew. The
/// later ones have nothing for a light, and from 48 on it also tells about people's codes.
pub const SCHEMA: u16 = 40;

const SWITCH: u16 = 37;
const DIMMER: u16 = 38;

/// Between two commands for the radio there is always this much time. Over a longer time there are two each
/// second, orders and questions for all lights together, and so many can be saved up for a busy moment.
const BETWEEN: Duration = Duration::from_millis(100);
const EACH: Duration = Duration::from_millis(500);
const SAVED: u32 = 60;
/// So many of them are only for orders, and for what came of those.
const FOR_ORDERS: u32 = 30;

/// So many lights are enough for a house, and few enough for the radio.
const MOST: usize = 64;

/// What the settings file says. Nothing else is ever read into one of these.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// Then this program has no connection, and does nothing.
    #[serde(default)]
    stopped: bool,
    /// Where the radio program's WebSocket server listens. Only ever on this computer, because nothing is
    /// encrypted on the way there.
    radio: SocketAddr,
    house: String,
    keys: PathBuf,
    light: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    /// The same as in our service's settings.
    name: String,
    node: u16,
    kind: Kind,
    /// The numbers of its manufacturer, its product type and its product ID. Z-Wave JS UI shows them.
    model: [u16; 3],
}

/// The program's settings. Only [`Settings::read`] makes one.
pub struct Settings {
    pub stopped: bool,
    pub radio: Radio,
    /// Where our service listens, such as `192.0.2.10:8770`.
    pub house: String,
    /// This program's certificate and key, beside the settings.
    pub keys: PathBuf,
    pub lights: Vec<Chosen>,
}

/// Where the radio program is. Only this file can look inside.
pub struct Radio(SocketAddr);

/// A light or a plug that the settings name. There is no other way to get one.
pub struct Chosen(Entry);

impl Settings {
    /// Reads and checks them.
    ///
    /// # Errors
    /// Says what is wrong.
    pub fn read(file: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(file).map_err(|error| error.to_string())?;
        // Neither the line itself nor a value of the wrong type: somebody may have put a key there.
        let said: File = toml::from_str(&text).map_err(|error| {
            let before = error.span().and_then(|at| text.get(..at.start));
            let line = before.map_or(0, |before| before.matches('\n').count() + 1);
            let message = error.message();
            match message.rsplit_once(", expected ") {
                Some((_, it)) if message.starts_with("invalid ") => {
                    format!("line {line}: this should be {it}")
                }
                _ => format!("line {line}: {message}"),
            }
        })?;
        if !said.radio.ip().is_loopback() {
            return Err("radio: it should be on this computer, such as 127.0.0.1:3000".into());
        }
        let house = said.house.rsplit_once(':');
        if !house.is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok()) {
            return Err("house: it should be an address and a port".into());
        }
        if said.light.is_empty() || said.light.len() > MOST {
            return Err(format!("light: there should be 1 to {MOST}"));
        }
        let (mut names, mut nodes) = (HashSet::new(), HashSet::new());
        for Entry { name, node, .. } in &said.light {
            let simple = |it: u8| it.is_ascii_lowercase() || it.is_ascii_digit() || it == b'-';
            if name.is_empty() || name.len() > 40 || !name.bytes().all(simple) {
                return Err(format!("{name:?}: a name is 1 to 40 of a-z, 0-9 and -"));
            }
            // The numbers in between aren't for one node, and 255 would be all of them.
            if !matches!(node, 1..=232 | 256..=4000) {
                return Err(format!("{name}: there is no node {node}"));
            }
            if !names.insert(name) || !nodes.insert(node) {
                return Err(format!("{name}: its name or its node is there twice"));
            }
        }
        Ok(Self {
            stopped: said.stopped,
            radio: Radio(said.radio),
            house: said.house,
            keys: file.parent().unwrap_or(Path::new("")).join(said.keys),
            lights: said.light.into_iter().map(Chosen).collect(),
        })
    }
}

impl Chosen {
    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub const fn kind(&self) -> Kind {
        self.0.kind
    }

    /// Only to compare it.
    pub const fn node(&self) -> Thing {
        Thing::Number(self.0.node)
    }
}

/// A node that has one of these is never ours.
const NEVER: &[(u16, &str)] = &[
    (0x62, "Door Lock"),
    (0x63, "User Code"),
    (0x83, "User Credential"),
    (0x4C, "Door Lock Logging"),
    (0x4E, "Schedule Entry Lock"),
    (0x76, "Lock"),
    (0x7E, "Anti-Theft Unlock"),
    (0xA1, "Authentication"),
    (0xA2, "Authentication Media Write"),
    (0x6F, "Entry Control"),
    (0x66, "Barrier Operator"),
    // These move something, too: blinds, awnings, gates and valves.
    (0x50, "Basic Window Covering"),
    (0x51, "Move To Position Window Covering"),
    (0x6A, "Window Covering"),
    (0x6B, "Irrigation"),
];

/// The kinds of node that are a light or a plug: the general class, and the special ones in it. Left out are
/// motors, sirens, valves, watering and fans. A node that doesn't say which special one it is has 0.
const DIMMERS: (u16, &[u16]) = (0x11, &[0, 1, 2, 4]);
const SWITCHES: (u16, &[u16]) = (0x10, &[0, 1, 2, 3, 4]);

/// Why a node with this class gets nothing, whatever else it can do.
pub fn never(class: Thing) -> Option<String> {
    let (_, name) = (NEVER.iter()).find(|(never, _)| class == Thing::Number(*never))?;
    Some(format!("this node has {name}, so it gets nothing from us"))
}

pub const NOT_READY: &str = "the radio program doesn't know yet what this node is";
const OTHER_KIND: &str = "this node isn't of this kind";

/// A light that was looked at. There is no other way to get one, and it can't be changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    node: u16,
    kind: Kind,
}

/// Looks at a node before anything is sent to it: whether it is the one from the settings, and nothing
/// but a light or a plug. What isn't clear is refused. It can't tell a plug from a relay that opens a garage door.
///
/// # Errors
/// Why not.
pub fn check(chosen: &Chosen, node: &Node) -> Result<Target, String> {
    if node.node_id != chosen.node() {
        return Err("this is about another node".into());
    }
    if node.is_controller_node != Thing::Bool(false) {
        return Err("this node is the stick itself".into());
    }
    let listed = (node.endpoints.iter()).flat_map(|it| &it.command_classes);
    let listed: Vec<_> = listed.map(|class| class.id).collect();
    let of_values = node.values.iter().map(|value| value.command_class);
    for class in listed.iter().copied().chain(of_values) {
        if !matches!(class, Thing::Number(_)) {
            return Err("what this node says about itself makes no sense".into());
        }
        never(class).map_or(Ok(()), Err)?;
    }
    if node.ready != Thing::Bool(true) {
        return Err(NOT_READY.into());
    }
    let model = [node.manufacturer_id, node.product_type, node.product_id];
    if model != chosen.0.model.map(Thing::Number) {
        return Err("this node is another model".into());
    }
    let (value, (general, special)) = match chosen.kind() {
        Kind::Dimmer => (DIMMER, DIMMERS),
        Kind::Switch => (SWITCH, SWITCHES),
    };
    let class = node.device_class.as_ref().ok_or(OTHER_KIND)?;
    if class.generic.key != Thing::Number(general)
        || !special
            .iter()
            .any(|it| class.specific.key == Thing::Number(*it))
    {
        return Err(OTHER_KIND.into());
    }
    // One that doesn't say what it can do may be anything.
    if !listed.contains(&Thing::Number(value)) {
        return Err("this node doesn't list what a light or a plug can do".into());
    }
    for needed in ["currentValue", "targetValue"] {
        if !node.values.iter().any(|it| it.is(value, needed)) {
            return Err("this node has nothing that turns it on and off".into());
        }
    }
    Ok(Target {
        node: chosen.0.node,
        kind: chosen.kind(),
    })
}

impl Target {
    /// Which value of its node says how it is.
    pub const fn value(self) -> u16 {
        match self.kind {
            Kind::Dimmer => DIMMER,
            Kind::Switch => SWITCH,
        }
    }

    /// `None` when it can't be like that: a switch has no level, and a dimmer needs one.
    pub fn set(self, to: State) -> Option<Command> {
        let node = self.node;
        Some(Command(match (self.kind, to) {
            (Kind::Dimmer, State::Off) => Say::Level(node, 0),
            (Kind::Dimmer, State::Level(level)) => Say::Level(node, level.get().min(99)),
            (Kind::Switch, State::Off) => Say::On(node, false),
            (Kind::Switch, State::On) => Say::On(node, true),
            (Kind::Dimmer, State::On) | (Kind::Switch, State::Level(_)) => return None,
        }))
    }

    pub const fn ask(self) -> Command {
        Command(Say::Ask(self))
    }
}

/// Something that may leave. Only this file can make one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command(Say);

/// Everything that this program can say to the radio program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Say {
    Initialize,
    StartListening,
    Level(u16, u8),
    On(u16, bool),
    Ask(Target),
}

impl Command {
    /// Which language we speak.
    pub const INITIALIZE: Self = Self(Say::Initialize);
    /// Tell us what there is, and from then on what changes.
    pub const START_LISTENING: Self = Self(Say::StartListening);

    /// What goes out. All there is to fill in are numbers, `true` and `false`.
    pub fn text(self, id: u64) -> String {
        let set = |node: u16, class: u16, value: &dyn fmt::Display| {
            format!(
                r#"{{"messageId":"{id}","command":"node.set_value","nodeId":{node},"valueId":{{"commandClass":{class},"endpoint":0,"property":"targetValue"}},"value":{value}}}"#
            )
        };
        match self.0 {
            Say::Initialize => {
                format!(r#"{{"messageId":"{id}","command":"initialize","schemaVersion":{SCHEMA}}}"#)
            }
            Say::StartListening => format!(r#"{{"messageId":"{id}","command":"start_listening"}}"#),
            Say::Level(node, level) => set(node, DIMMER, &level),
            Say::On(node, on) => set(node, SWITCH, &on),
            Say::Ask(target) => format!(
                r#"{{"messageId":"{id}","command":"node.poll_value","nodeId":{},"valueId":{{"commandClass":{},"endpoint":0,"property":"currentValue"}}}}"#,
                target.node,
                target.value()
            ),
        }
    }
}

/// The way out. There is one for as long as this program runs, so neither a new connection nor other settings
/// start the limit over.
#[derive(Default)]
pub struct Gate {
    writer: Option<OwnedWriteHalf>,
    pace: Pace,
}

/// The half of the connection that only reads. What is in it stays here: tokio's own half leads back to the whole
/// connection, and that can write.
pub struct Ear(OwnedReadHalf);

impl AsyncRead for Ear {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        to: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(context, to)
    }
}

/// How much may leave for the radio.
#[derive(Default)]
struct Pace {
    last: Option<Instant>,
    /// When all that left so far is paid for.
    paid: Option<Instant>,
}

impl Pace {
    /// Whether one more may leave, and so many are still there after that.
    fn is_free(&self, now: Instant, left: u32) -> bool {
        let owed = (self.paid).map_or(Duration::ZERO, |paid| paid.saturating_duration_since(now));
        self.last.is_none_or(|last| now >= last + BETWEEN)
            && owed + EACH * (left + 1) <= EACH * SAVED
    }

    fn take(&mut self, now: Instant) {
        self.last = Some(now);
        self.paid = Some(self.paid.map_or(now, |paid| paid.max(now)) + EACH);
    }
}

impl Gate {
    /// Opens a connection, and gives away the half that only reads.
    pub async fn open(&mut self, radio: &Radio) -> Result<Ear, Problem> {
        let stream = TcpStream::connect(radio.0).await;
        let stream = stream.map_err(|_| Problem::NoConnection)?;
        stream.set_nodelay(true)?;
        let (reader, mut writer) = stream.into_split();
        let mut ear = Ear(reader);
        writer.write_all(socket::HELLO).await?;
        socket::greeted(&mut ear).await?;
        self.writer = Some(writer);
        Ok(ear)
    }

    /// Ends the connection. What was used up stays used up.
    pub fn close(&mut self) {
        self.writer = None;
    }

    pub fn is_free(&self, now: Instant) -> bool {
        self.pace.is_free(now, 0)
    }

    /// Whether there is enough left for orders, too.
    pub fn has_spare(&self, now: Instant) -> bool {
        self.pace.is_free(now, FOR_ORDERS)
    }

    /// Says something, once.
    pub async fn say(&mut self, id: u64, command: Command) -> Result<(), Problem> {
        if !matches!(command.0, Say::Initialize | Say::StartListening) {
            let now = Instant::now();
            if !self.is_free(now) {
                return Err(Problem::TooMuch);
            }
            self.pace.take(now);
        }
        self.write(socket::TEXT, command.text(id).as_bytes()).await
    }

    /// Asks the radio program whether it is awake. The answer has the same number.
    pub async fn ping(&mut self, number: u32) -> Result<(), Problem> {
        self.write(socket::PING, &number.to_be_bytes()).await
    }

    async fn write(&mut self, kind: u8, text: &[u8]) -> Result<(), Problem> {
        let writer = self.writer.as_mut().ok_or(Problem::NoConnection)?;
        Ok(writer.write_all(&socket::pack(kind, text)?).await?)
    }
}

#[cfg(test)]
pub mod tests {
    use serde_json::{Value, json};
    use zwave_lights::words::Level;

    use super::*;

    pub const MODEL: [u16; 3] = [0x1234, 1, 2];

    pub fn chosen(name: &str, node: u16, kind: Kind) -> Chosen {
        let (name, model) = (name.into(), MODEL);
        Chosen(Entry {
            name,
            node,
            kind,
            model,
        })
    }

    /// A light as the radio program describes it.
    pub fn light(node: u16, kind: Kind) -> Value {
        let (general, class) = match kind {
            Kind::Dimmer => (0x11, 38),
            Kind::Switch => (0x10, 37),
        };
        json!({
            "nodeId": node, "index": 0, "status": 4, "ready": true, "isControllerNode": false,
            "manufacturerId": 0x1234, "productType": 1, "productId": 2, "label": "Made up",
            "deviceClass": {
                "basic": {"key": 4, "label": "Routing End Node"},
                "generic": {"key": general, "label": "Switch"},
                "specific": {"key": 1, "label": "Power Switch"}
            },
            "endpoints": [{
                "nodeId": node, "index": 0,
                "commandClasses": [{"id": class, "name": "Switch", "version": 4}, {"id": 114}]
            }],
            "values": [
                {"endpoint": 0, "commandClass": class, "property": "currentValue", "value": 77},
                {"endpoint": 0, "commandClass": class, "property": "targetValue", "value": 77},
                {"endpoint": 0, "commandClass": 112, "property": 3, "propertyKey": 1, "value": 5}
            ]
        })
    }

    fn look(chosen: &Chosen, node: Value) -> Result<Target, String> {
        check(chosen, &serde_json::from_value(node).unwrap())
    }

    /// Something leaves, as far as the limits are concerned.
    pub fn takes(gate: &mut Gate, now: Instant) {
        assert!(gate.is_free(now));
        gate.pace.take(now);
    }

    /// Everything that can ever leave.
    #[test]
    fn says_only_this() {
        let hall = look(&chosen("hall", 12, Kind::Dimmer), light(12, Kind::Dimmer)).unwrap();
        let fan = look(&chosen("plug", 300, Kind::Switch), light(300, Kind::Switch)).unwrap();
        let text = |command: Option<Command>| command.unwrap().text(7);
        let level = |level| State::Level(Level::near(level));
        assert_eq!(
            Command::INITIALIZE.text(7),
            r#"{"messageId":"7","command":"initialize","schemaVersion":40}"#
        );
        assert_eq!(
            Command::START_LISTENING.text(7),
            r#"{"messageId":"7","command":"start_listening"}"#
        );
        for (to, value) in [(State::Off, 0), (level(1), 1), (level(99), 99)] {
            assert_eq!(
                text(hall.set(to)),
                format!(
                    r#"{{"messageId":"7","command":"node.set_value","nodeId":12,"valueId":{{"commandClass":38,"endpoint":0,"property":"targetValue"}},"value":{value}}}"#
                )
            );
        }
        for (to, value) in [(State::Off, "false"), (State::On, "true")] {
            assert_eq!(
                text(fan.set(to)),
                format!(
                    r#"{{"messageId":"7","command":"node.set_value","nodeId":300,"valueId":{{"commandClass":37,"endpoint":0,"property":"targetValue"}},"value":{value}}}"#
                )
            );
        }
        assert_eq!(
            hall.ask().text(7),
            r#"{"messageId":"7","command":"node.poll_value","nodeId":12,"valueId":{"commandClass":38,"endpoint":0,"property":"currentValue"}}"#
        );
        assert_eq!(
            fan.ask().text(7),
            r#"{"messageId":"7","command":"node.poll_value","nodeId":300,"valueId":{"commandClass":37,"endpoint":0,"property":"currentValue"}}"#
        );
        assert_eq!(hall.set(State::On), None);
        assert_eq!(fan.set(level(50)), None);
    }

    /// Ten minutes of as much as anybody can ask for.
    #[test]
    fn leaves_the_radio_free() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        let mut left = Vec::new();
        for step in 0..60_000 {
            let now = start + Duration::from_millis(10 * step);
            if pace.is_free(now, 0) {
                pace.take(now);
                left.push(now);
            }
        }
        assert_eq!(left.len(), 60 + 1199);
        assert!((left.windows(11)).all(|it| it[10] - it[0] >= Duration::from_secs(1)));
    }

    #[test]
    fn refuses_every_other_node() {
        let hall = chosen("hall", 12, Kind::Dimmer);
        let with = |path: &str, value: Value| {
            let mut node = light(12, Kind::Dimmer);
            *node.pointer_mut(path).unwrap() = value;
            look(&hall, node)
        };
        assert!(look(&hall, light(12, Kind::Dimmer)).is_ok());
        for (path, value, why) in [
            ("/nodeId", json!(13), "another node"),
            ("/nodeId", json!("12"), "another node"),
            ("/ready", json!(false), "yet"),
            ("/isControllerNode", json!(true), "stick"),
            ("/isControllerNode", Value::Null, "stick"),
            ("/manufacturerId", json!(1), "another model"),
            ("/productType", json!(9), "another model"),
            ("/productId", json!(0x10002), "another model"),
            ("/productId", Value::Null, "another model"),
            ("/deviceClass", Value::Null, "kind"),
            // A switch, a class of locks and garage doors, and a blind.
            ("/deviceClass/generic/key", json!(0x10), "kind"),
            ("/deviceClass/generic/key", json!(0x40), "kind"),
            ("/deviceClass/generic/key", json!(0x09), "kind"),
            // Motors and a fan.
            ("/deviceClass/specific/key", json!(3), "kind"),
            ("/deviceClass/specific/key", json!(7), "kind"),
            ("/deviceClass/specific/key", json!(8), "kind"),
            ("/values/0/property", json!("other"), "nothing that turns"),
            ("/values/1/endpoint", json!(1), "nothing that turns"),
            ("/values/2/commandClass", json!("99"), "no sense"),
            ("/endpoints/0/commandClasses/1/id", json!(-1), "no sense"),
            // It doesn't say what it can do.
            ("/endpoints", json!([]), "list"),
            ("/endpoints/0/commandClasses", json!([]), "list"),
            ("/endpoints/0/commandClasses/0/id", json!(37), "list"),
        ] {
            assert!(with(path, value).unwrap_err().contains(why), "{path}");
        }
        for kind in [5, 6, 7] {
            let mut siren = light(12, Kind::Switch);
            siren["deviceClass"]["specific"]["key"] = json!(kind);
            let refused = look(&chosen("plug", 12, Kind::Switch), siren);
            assert!(refused.unwrap_err().contains("kind"));
        }
        // Wherever it says so, and even when it isn't ready.
        let guarded = [
            0x62, 0x63, 0x83, 0x4C, 0x4E, 0x76, 0x7E, 0xA1, 0xA2, 0x6F, 0x66, 0x50, 0x51, 0x6A,
            0x6B,
        ];
        for class in guarded {
            let mut at_an_endpoint = light(12, Kind::Dimmer);
            at_an_endpoint["endpoints"] = json!([
                {"index": 0, "commandClasses": [{"id": 38}]},
                {"index": 1, "commandClasses": [{"id": 38}, {"id": class}]}
            ]);
            at_an_endpoint["ready"] = json!(false);
            for refused in [
                look(&hall, at_an_endpoint),
                with("/values/2/commandClass", json!(class)),
            ] {
                assert!(refused.unwrap_err().contains("gets nothing"), "{class:#x}");
            }
        }
    }
}
