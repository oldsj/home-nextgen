//! How Zigbee2MQTT says things. Read from its source, version 2.14.4.
//!
//! Every message about a device holds everything that Zigbee2MQTT remembers of it, whatever the
//! message is about. Only `last_seen` tells something new from something old.

use jiff::Timestamp;
use rules::{Door, Kind, Leak, Level, State};
use serde_json::{Map, Value, json};

use super::heard::{Said, Watts};
use super::{Thermometer, Topics};
use crate::settings::MAX_WATTS;

/// A light's brightest.
const MAX: u16 = 254;

/// Where Zigbee2MQTT says whether it is there. The broker says "offline" for it when it is gone.
pub(super) fn status_topic(base: &str) -> String {
    format!("{base}/bridge/state")
}

/// `None`: it makes no sense.
pub(super) fn read_status(payload: &[u8]) -> Option<bool> {
    let status: Value = serde_json::from_slice(payload).ok()?;
    match status.get("state")?.as_str()? {
        "online" => Some(true),
        "offline" => Some(false),
        _ => None,
    }
}

pub(super) fn topics(base: &str, device: &str) -> Topics {
    let state = format!("{base}/{device}");
    Topics {
        set: format!("{state}/set"),
        ask: Some(format!("{state}/get")),
        status: None,
        state,
    }
}

/// What a light or a plug can be asked.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Question {
    On,
    Brightness,
    Both,
}

pub(super) fn ask(question: Question) -> String {
    match question {
        Question::On => json!({ "state": "" }),
        Question::Brightness => json!({ "brightness": "" }),
        Question::Both => json!({ "state": "", "brightness": "" }),
    }
    .to_string()
}

/// An order. `on` is `None` for a brightness that doesn't turn the light on.
pub(super) fn order(on: Option<bool>, brightness: Option<Level>) -> String {
    let mut order = Map::new();
    let on = on.map(|on| if on { "ON" } else { "OFF" });
    // Without a `state`, a brightness turns the light on. With one that is null it doesn't.
    order.insert("state".into(), on.into());
    if let Some(level) = brightness {
        order.insert("brightness".into(), to_raw(level).into());
    }
    Value::Object(order).to_string()
}

fn to_raw(level: Level) -> u16 {
    (u16::from(level.percent()) * MAX + 50) / 100
}

/// [`to_raw`] turns it back into the same number, or one beside it. A light that is on is never at 0,
/// even when it says so.
fn to_level(raw: u16) -> Option<Level> {
    let percent = (raw.min(MAX) * 100 + MAX / 2) / MAX;
    Level::new(u8::try_from(percent.max(1)).ok()?)
}

/// Reads a message about a device of this kind. `None`: it makes no sense.
pub(super) fn read(
    kind: Kind,
    dimmable: bool,
    payload: &[u8],
    thermometer: Option<Thermometer>,
) -> Option<Said> {
    let message: Map<String, Value> = serde_json::from_slice(payload).ok()?;
    let mut said = Said {
        heard: message.get("last_seen").and_then(time),
        ..Said::default()
    };
    match kind {
        Kind::Light | Kind::Plug => {
            said.on = part(&message, "state", on)?;
            if dimmable && kind == Kind::Light {
                said.brightness = part(&message, "brightness", level)?;
            }
            if kind == Kind::Plug {
                // An odd one says nothing against the rest of the message.
                said.watts = message.get("power").map(watts);
            }
        }
        Kind::Door => {
            let closed = part(&message, "contact", Value::as_bool)?;
            let door = |closed| if closed { Door::Closed } else { Door::Open };
            said.sensor = closed.map(door).map(State::Door);
        }
        Kind::Leak => {
            let wet = part(&message, "water_leak", Value::as_bool)?;
            let leak = |wet| if wet { Leak::Wet } else { Leak::Dry };
            said.sensor = wet.map(leak).map(State::Leak);
        }
        Kind::Temperature => {
            let thermometer = thermometer?;
            let read = |value: &Value| thermometer.read(&message, value);
            said.sensor = part(&message, "temperature", read)?;
        }
        Kind::Fan | Kind::Lock | Kind::Garage | Kind::Alarm => return None,
    }
    Some(said)
}

/// One part of a message. It may be missing, but when it is there, it has to make sense.
fn part<T>(
    message: &Map<String, Value>,
    name: &str,
    read: impl Fn(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match message.get(name) {
        None => Some(None),
        Some(value) => read(value).map(Some),
    }
}

fn on(state: &Value) -> Option<bool> {
    match state.as_str()? {
        "ON" => Some(true),
        "OFF" => Some(false),
        _ => None,
    }
}

/// `null`, text and less than nothing are odd: before the first measurement, some meters say the lowest
/// number that they have.
fn watts(power: &Value) -> Watts {
    let power = power.as_f64().map(f64::round);
    match power.filter(|power| (0.0..=f64::from(MAX_WATTS)).contains(power)) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(power) => Watts::Known(power as u32),
        None => Watts::Odd,
    }
}

fn level(brightness: &Value) -> Option<Level> {
    to_level(u16::try_from(brightness.as_u64()?).ok()?)
}

/// `ISO_8601`, `ISO_8601_local` or `epoch`.
fn time(seen: &Value) -> Option<Timestamp> {
    match seen {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => Timestamp::from_millisecond(number.as_i64()?).ok(),
        _ => None,
    }
}
