//! How Z-Wave JS UI says things. Seen on version 11.28.1 with made-up devices, and what a door says is
//! from the source of Z-Wave JS 15.34.1.
//!
//! Each value has a topic of its own, and its own time. There is no question to ask: the program asks
//! the device itself every few minutes and says what it heard, even when nothing changed.

use jiff::Timestamp;
use rules::{Door, Kind, Leak, Level, State};
use serde_json::{Map, Value, json};

use super::heard::Said;
use super::{Thermometer, Topics};
use crate::settings::ZWave;

/// A dimmer's brightest. A device takes 255 for "as it was the last time", and anything between is
/// nothing at all.
const MAX: u8 = 99;

/// Where it says whether it is there, and whether it has its radio. Killed, it says only the first,
/// through the broker. Stopped, only the second. Neither has to be there.
pub(super) fn status_topics(program: &ZWave) -> [String; 2] {
    let ZWave { prefix, name } = program;
    [
        format!("{prefix}/_CLIENTS/ZWAVE_GATEWAY-{name}/status"),
        format!("{prefix}/driver/status"),
    ]
}

/// `None`: it makes no sense.
pub(super) fn read_status(payload: &[u8]) -> Option<bool> {
    match serde_json::from_slice(payload).ok()? {
        Value::Bool(there) => Some(there),
        Value::Object(status) => status.get("value")?.as_bool(),
        _ => None,
    }
}

/// `value` is the name of the device and of its value, such as `lantern-fish/level`.
pub(super) fn topics(program: &ZWave, value: &str) -> Topics {
    let state = format!("{}/{value}", program.prefix);
    let device = state.rsplit_once('/').map_or(&*state, |(device, _)| device);
    Topics {
        set: format!("{state}/set"),
        ask: None,
        status: Some(format!("{device}/status")),
        state,
    }
}

/// How the program finds a device.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reach {
    /// It doesn't answer, as far as anybody knows since this time.
    Dead(Option<Timestamp>),
    /// Anything else says too little: a device can be "Alive" and its value old.
    Other,
}

/// What makes no sense counts as dead.
pub(super) fn read_reach(payload: &[u8]) -> Reach {
    let status: Map<String, Value> = serde_json::from_slice(payload).unwrap_or_default();
    // Not its `value`: at the start that says `true` for a device that nobody has heard yet.
    match status.get("status").and_then(Value::as_str) {
        Some("Alive" | "Awake" | "Asleep" | "Unknown") => Reach::Other,
        _ => Reach::Dead(time(&status)),
    }
}

/// An order for a dimmer (0 is off), or for something that is only on or off.
pub(super) fn order(dimmable: bool, on: bool, brightness: Option<Level>) -> String {
    let level = brightness.map_or(MAX, |level| level.percent().min(MAX));
    if dimmable {
        json!({ "value": if on { level } else { 0 } })
    } else {
        json!({ "value": on })
    }
    .to_string()
}

/// Reads a message about a value of a device of this kind. `None`: it makes no sense.
pub(super) fn read(
    kind: Kind,
    dimmable: bool,
    payload: &[u8],
    thermometer: Option<Thermometer>,
) -> Option<Said> {
    let message: Map<String, Value> = serde_json::from_slice(payload).ok()?;
    let value = message.get("value")?;
    let mut said = Said {
        heard: time(&message),
        ..Said::default()
    };
    match kind {
        Kind::Light if dimmable => {
            let level = u8::try_from(value.as_u64()?).ok()?;
            if level > MAX {
                return None;
            }
            said.on = Some(level > 0);
            // Off says nothing about how bright it was.
            said.brightness = Level::new(if level == MAX { 100 } else { level });
        }
        Kind::Light | Kind::Plug => said.on = Some(value.as_bool()?),
        // A plain sensor says `true`. One that sends notifications says which one: 22 is open and 23
        // closed, and 22 with "regular" or "tilted" is 256 times that, plus 0 or 1.
        Kind::Door => {
            said.sensor = Some(State::Door(match (value.as_bool(), value.as_u64()) {
                (Some(true), _) | (_, Some(22 | 5632 | 5633)) => Door::Open,
                (Some(false), _) | (_, Some(23)) => Door::Closed,
                _ => return None,
            }));
        }
        // 1 and 2 are both a leak, with and without a place.
        Kind::Leak => {
            said.sensor = Some(State::Leak(match (value.as_bool(), value.as_u64()) {
                (Some(true), _) | (_, Some(1 | 2)) => Leak::Wet,
                (Some(false), _) | (_, Some(0)) => Leak::Dry,
                _ => return None,
            }));
        }
        Kind::Temperature => said.sensor = Some(thermometer?.read(&message, value)?),
        Kind::Fan | Kind::Lock | Kind::Garage | Kind::Alarm => return None,
    }
    Some(said)
}

fn time(message: &Map<String, Value>) -> Option<Timestamp> {
    Timestamp::from_millisecond(message.get("time")?.as_i64()?).ok()
}
