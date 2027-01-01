//! Everything that our service and the program say to each other. There is no word for a node number, for
//! any other device, or for anything that a light can't do.
//!
//! Each message is its length in two bytes, and then JSON.

use std::io::{Error, ErrorKind, Result};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// Nothing that they say is longer.
pub const MAX: u16 = 512;
/// How often each side says that it is there.
pub const HERE_EVERY: Duration = Duration::from_secs(2);
/// A side that said nothing for this long is gone.
pub const GONE_AFTER: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dimmer,
    /// A light that can't be dimmed, or a plug.
    Switch,
}

/// How bright a dimmer is that is on, in Z-Wave's own numbers: 1 to 99.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8")]
pub struct Level(u8);

impl Level {
    /// The nearest one there is.
    #[must_use]
    pub const fn near(level: u8) -> Self {
        match level {
            0 => Self(1),
            1..=99 => Self(level),
            _ => Self(99),
        }
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Level {
    type Error = &'static str;

    fn try_from(level: u8) -> std::result::Result<Self, Self::Error> {
        match level {
            1..=99 => Ok(Self(level)),
            _ => Err("a level is 1 to 99"),
        }
    }
}

/// How a light is, or how it should be. A dimmer that is on always has a level, and a switch never has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Off,
    On,
    Level(Level),
}

/// What our service says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FromHouse {
    Here,
    /// Sets a light, once. It has to leave by this time on the program's clock.
    Set {
        id: u64,
        light: String,
        to: State,
        leave_by: u64,
    },
    /// Asks the light itself. The answer is a [`FromLights::Light`].
    Ask {
        light: String,
    },
}

/// What the program says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FromLights {
    /// What its clock says: milliseconds since it started. A clock that nobody sets, and that never
    /// jumps back.
    Here {
        clock: u64,
    },
    /// How a light is. `None`: nobody knows. At the start there is one of these for each light.
    Light {
        light: String,
        kind: Kind,
        state: Option<State>,
    },
    Order {
        id: u64,
        came: Came,
    },
}

/// What came of an order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Came {
    /// The light itself said so, after the order.
    Done,
    /// It never left: too late, or the light can't be reached, or there is no such light.
    NotSent,
    /// There was a newer one for the same light.
    Replaced,
    /// The light, or the radio program, said no.
    Refused,
    /// It left, and the light didn't say that it is done.
    NotConfirmed,
}

/// Reads one message. Dropped halfway, it loses the place, and then the connection is of no more use.
///
/// # Errors
/// When the connection ends, or the message is too long or none of ours. The error never quotes it.
pub async fn read<T: DeserializeOwned>(from: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let length = from.read_u16().await?;
    if length > MAX {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut text = vec![0; length.into()];
    from.read_exact(&mut text).await?;
    serde_json::from_slice(&text).map_err(|_| ErrorKind::InvalidData.into())
}

/// Writes one message.
///
/// # Errors
/// When the connection is over.
pub async fn write(to: &mut (impl AsyncWrite + Unpin), word: &impl Serialize) -> Result<()> {
    let text = serde_json::to_vec(word)?;
    let length = u16::try_from(text.len()).ok().filter(|it| *it <= MAX);
    let length = length.ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
    let message = [&length.to_be_bytes()[..], &text].concat();
    to.write_all(&message).await?;
    to.flush().await
}
