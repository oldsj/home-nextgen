//! One big-endian length, then a CastMessage. Only the receiver and its heartbeat interest us.

use std::time::Duration;

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use super::{Facts, Why};

pub(super) const TV: &str = "receiver-0";
pub(super) const US: &str = "sender-0";
pub(super) const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub(super) const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub(super) const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const LIMIT: usize = 64 * 1024;

/// Everything the reader can say. It ends the connection by dropping the socket.
pub(super) enum Request {
    Connect,
    Ping,
    Pong,
    Status(u32),
}

impl Request {
    fn encode(self) -> Vec<u8> {
        let status;
        let (namespace, json) = match self {
            Self::Connect => (CONNECTION, r#"{"type":"CONNECT"}"#),
            Self::Ping => (HEARTBEAT, r#"{"type":"PING"}"#),
            Self::Pong => (HEARTBEAT, r#"{"type":"PONG"}"#),
            Self::Status(id) => {
                status = format!(r#"{{"type":"GET_STATUS","requestId":{id}}}"#);
                (RECEIVER, status.as_str())
            }
        };
        frame(US, TV, namespace, json)
    }

    pub(super) async fn send(
        self,
        stream: &mut (impl AsyncWrite + Unpin),
        within: Duration,
    ) -> Result<(), Why> {
        write(stream, &self.encode(), within).await
    }
}

async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    packet: &[u8],
    within: Duration,
) -> Result<(), Why> {
    timeout(within, async {
        stream.write_all(packet).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| Why::Silent)?
    .map_err(|_| Why::Unreachable)
}

fn text(out: &mut Vec<u8>, tag: u8, value: &str) {
    out.push(tag);
    let mut n = value.len();
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend_from_slice(value.as_bytes());
}

fn frame(from: &str, to: &str, namespace: &str, json: &str) -> Vec<u8> {
    let mut out = vec![0; 4];
    out.extend([8, 0]); // CASTV2_1_0
    text(&mut out, 18, from);
    text(&mut out, 26, to);
    text(&mut out, 34, namespace);
    out.extend([40, 0]); // STRING
    text(&mut out, 50, json);
    let len = (out.len() - 4) as u32;
    if let Some(header) = out.first_chunk_mut::<4>() {
        *header = len.to_be_bytes();
    }
    out
}

#[cfg(feature = "pretend")]
pub(super) enum Reply {
    Ping,
    Pong,
    Status(u32, Option<bool>),
}

#[cfg(feature = "pretend")]
impl Reply {
    pub async fn send(
        self,
        stream: &mut (impl AsyncWrite + Unpin),
        to: &str,
        within: Duration,
    ) -> Result<(), Why> {
        let (namespace, json) = match self {
            Self::Ping => (HEARTBEAT, serde_json::json!({"type":"PING"})),
            Self::Pong => (HEARTBEAT, serde_json::json!({"type":"PONG"})),
            Self::Status(id, standby) => {
                let mut status = serde_json::json!({
                    "isActiveInput": true,
                    "applications": [],
                    "volume": {"level": 0.5, "muted": false}
                });
                if let Some(value) = standby {
                    status
                        .as_object_mut()
                        .ok_or(Why::Odd)?
                        .insert("isStandBy".into(), value.into());
                }
                (
                    RECEIVER,
                    serde_json::json!({"type":"RECEIVER_STATUS", "requestId":id, "status":status}),
                )
            }
        };
        write(stream, &frame(TV, to, namespace, &json.to_string()), within).await
    }
}

/// The caller bounds the wait for the first byte with the heartbeat. Once started, even a trickle has a deadline.
pub(super) async fn read(
    stream: &mut (impl AsyncRead + Unpin),
    within: Duration,
) -> Result<Vec<u8>, Why> {
    let first = stream.read_u8().await.map_err(|_| Why::Unreachable)?;
    timeout(within, async {
        let mut rest = [0; 3];
        stream
            .read_exact(&mut rest)
            .await
            .map_err(|_| Why::Unreachable)?;
        let [a, b, c] = rest;
        let len = u32::from_be_bytes([first, a, b, c]) as usize;
        if !(1..=LIMIT).contains(&len) {
            return Err(Why::Odd);
        }
        let mut buf = vec![0; len];
        stream
            .read_exact(&mut buf)
            .await
            .map_err(|_| Why::Unreachable)?;
        Ok(buf)
    })
    .await
    .map_err(|_| Why::Silent)?
}

fn byte(input: &mut &[u8]) -> Result<u8, Why> {
    input.split_off_first().copied().ok_or(Why::Odd)
}

/// Three bytes suffice for every length we accept.
fn field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Why> {
    let mut len = 0;
    for shift in [0, 7, 14] {
        let b = byte(input)?;
        len |= usize::from(b & 127) << shift;
        if b < 128 {
            return input.split_off(..len).ok_or(Why::Odd);
        }
    }
    Err(Why::Odd)
}

fn string<'a>(input: &mut &'a [u8]) -> Result<&'a str, Why> {
    str::from_utf8(field(input)?).map_err(|_| Why::Odd)
}

pub(super) struct Message<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub namespace: &'a str,
    pub json: Option<&'a str>,
}

/// Each field at most once, in any order. A binary message can never be a status.
pub(super) fn decode(mut input: &[u8]) -> Result<Message<'_>, Why> {
    let (mut from, mut to, mut namespace, mut json) = (None, None, None, None);
    let (mut kind, mut binary) = (None, false);
    while !input.is_empty() {
        match byte(&mut input)? {
            18 if from.is_none() => from = Some(string(&mut input)?),
            26 if to.is_none() => to = Some(string(&mut input)?),
            34 if namespace.is_none() => namespace = Some(string(&mut input)?),
            40 if kind.is_none() => kind = Some(byte(&mut input)?),
            50 if json.is_none() => json = Some(string(&mut input)?),
            58 if !binary => {
                field(&mut input)?;
                binary = true;
            }
            // One of ours a second time, or as another type.
            16..=63 => return Err(Why::Odd),
            // The version, and what a newer TV may add: a number or some bytes.
            tag if tag < 128 && tag & 7 == 0 => number(&mut input)?,
            tag if tag < 128 && tag & 7 == 2 => {
                field(&mut input)?;
            }
            _ => return Err(Why::Odd),
        }
    }
    if kind != Some(u8::from(binary)) || binary == json.is_some() {
        return Err(Why::Odd);
    }
    let from = from
        .filter(|id| (1..=128).contains(&id.len()))
        .ok_or(Why::Odd)?;
    Ok(Message {
        from,
        to: to.ok_or(Why::Odd)?,
        namespace: namespace.ok_or(Why::Odd)?,
        json,
    })
}

/// Skips a number: ten bytes at most.
fn number(input: &mut &[u8]) -> Result<(), Why> {
    for _ in 0..10 {
        if byte(input)? < 128 {
            return Ok(());
        }
    }
    Err(Why::Odd)
}

// Serde normally accepts an array in field order for a struct. Only named fields can tell us the power.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        d.deserialize_map(Fields(std::marker::PhantomData))
    }
}

// Missing is allowed. A value of the wrong type, even null, isn't.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Body {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, deserialize_with = "present")]
    pub request_id: Option<u32>,
    status: Option<Object<Status>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    #[serde(default, deserialize_with = "present")]
    is_stand_by: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    is_active_input: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    applications: Option<Vec<Object<App>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct App {
    app_id: String,
    #[serde(default, deserialize_with = "present")]
    is_idle_screen: Option<bool>,
}

impl Body {
    pub fn facts(&self) -> Result<Facts, Why> {
        let Object(status) = self.status.as_ref().ok_or(Why::Odd)?;
        let mut facts = Facts {
            standby: status.is_stand_by,
            active_input: status.is_active_input,
            app: None,
            idle_screen: None,
        };
        if let Some(apps) = &status.applications {
            if apps.len() > 16 || apps.iter().any(|Object(a)| a.app_id.is_empty()) {
                return Err(Why::Odd);
            }
            facts.app = Some(!apps.is_empty());
            if apps.iter().any(|Object(a)| a.is_idle_screen == Some(false)) {
                facts.idle_screen = Some(false);
            } else if !apps.is_empty()
                && apps.iter().all(|Object(a)| a.is_idle_screen == Some(true))
            {
                facts.idle_screen = Some(true);
            }
        }
        Ok(facts)
    }
}

/// Bound even the parts serde skips. Count containers and separators outside strings before allocating a list.
pub(super) fn body(json: &str) -> Result<Body, Why> {
    let (mut quoted, mut escape) = (false, false);
    let (mut depth, mut count) = (0_u32, 0);
    for b in json.bytes() {
        match b {
            _ if escape => escape = false,
            b'\\' if quoted => escape = true,
            b'"' => quoted = !quoted,
            _ if quoted => (),
            b'[' | b'{' => {
                depth += 1;
                count += 1;
            }
            b']' | b'}' => depth = depth.checked_sub(1).ok_or(Why::Odd)?,
            b',' => count += 1,
            _ => (),
        }
        if depth > 16 || count > 512 {
            return Err(Why::Odd);
        }
    }
    serde_json::from_str(json)
        .map(|Object(body)| body)
        .map_err(|_| Why::Odd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_message() {
        let ping = Request::Ping.encode();
        let expected = b"\x08\0\x12\x08sender-0\x1a\x0areceiver-0\x22\x27urn:x-cast:com.google.cast.tp.heartbeat\x28\0\x32\x0f{\"type\":\"PING\"}";
        assert_eq!(&ping[..4], &(expected.len() as u32).to_be_bytes());
        assert_eq!(&ping[4..], expected);
        let json = r#"{"type":"RECEIVER_STATUS","requestId":0,"status":{"isStandBy":false,"isActiveInput":true,"applications":[{"appId":"abc","isIdleScreen":true,"displayName":"Private"}]}}"#;
        let packet = frame(TV, "*", RECEIVER, json);
        let msg = decode(&packet[4..]).unwrap();
        assert_eq!((msg.from, msg.to, msg.namespace), (TV, "*", RECEIVER));
        let facts = body(msg.json.unwrap()).unwrap().facts().unwrap();
        assert_eq!(
            facts,
            Facts {
                standby: Some(false),
                active_input: Some(true),
                app: Some(true),
                idle_screen: Some(true)
            }
        );
        for end in 4..packet.len() {
            assert!(decode(&packet[4..end]).is_err());
        }
        let mut wrong = expected.to_vec();
        wrong[2] = 16; // integer in place of a string
        assert!(decode(&wrong).is_err());
        assert!(decode(&[18, 255, 255, 255, 255, 255, 255]).is_err());
        // A newer TV may say more. What we know may still come only once.
        let more = |extra: &[u8]| decode(&[expected, extra].concat()).is_ok();
        assert!(more(b"\x40\x01\x48\xff\x01\x52\x02hi"));
        assert!(!more(b"\x40\xff"));
        assert!(!more(b"\x52\x05hi"));
        assert!(!more(b"\x12\x01x"));
    }

    #[tokio::test]
    async fn lengths_and_hostile_json() {
        let wait = Duration::from_secs(1);
        assert_eq!(read(&mut &b"\0\x01\0\x01"[..], wait).await, Err(Why::Odd));
        assert!(read(&mut &b"\0\0\0"[..], wait).await.is_err());
        assert!(read(&mut &b"\0\0\0\x03ab"[..], wait).await.is_err());
        assert!(body(r#"{"type":"RECEIVER_STATUS","status":[false,true,[]]}"#).is_err());
        for fields in [
            r#""isStandBy":"false""#,
            r#""isStandBy":null"#,
            r#""isActiveInput":1"#,
            r#""isStandBy":true,"isStandBy":false"#,
            r#""applications":{}"#,
            r#""applications":[["x",true]]"#,
            r#""applications":[{"appId":"x","isIdleScreen":0}]"#,
            &format!(r#""unused":{}0{}"#, "[".repeat(20), "]".repeat(20)),
            &format!(r#""unused":[{}0]"#, "0,".repeat(600)),
            &format!(
                r#""applications":[{}{{"appId":"x"}}]"#,
                r#"{"appId":"x"},"#.repeat(16)
            ),
        ] {
            let json =
                format!(r#"{{"type":"RECEIVER_STATUS","requestId":0,"status":{{{fields}}}}}"#);
            assert!(body(&json).and_then(|b| b.facts()).is_err());
        }
    }
}
