//! The HTTP API: JSON, one request per connection, and a key for every request.
//!
//! | Request | Body | Answer |
//! |---|---|---|
//! | `GET /devices` | | every device the caller may see |
//! | `GET /devices/{name}` | | one device |
//! | `PATCH /devices/{name}` | `{"state": {"on": true, "speed": 40}}` or `{"state": "locked"}` | 204 when the device has done it |
//! | `POST /pretend/{name}` | `{"door": "open"}`, `{"jams": true}`: see [`crate::pretend`] | 204 |

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, WWW_AUTHENTICATE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rules::lock::Alert;
use rules::{Bolt, Command, Door, Kind, Leak, Level, Setting, State, Turn};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};

use crate::hub::{Device, Hub, SendError};
use crate::log;

const MAX_CONNECTIONS: usize = 32;
const MAX_BODY: usize = 4 * 1024;
const MAX_HEAD: usize = 16 * 1024;
/// For the head of a request, and again for its body.
const READ_WITHIN: Duration = Duration::from_secs(5);
/// For everything, so more than the slowest lock takes.
const DONE_WITHIN: Duration = Duration::from_secs(40);

/// Answers requests until the listener fails for good.
///
/// # Errors
/// When the listener isn't on an address of this computer.
pub async fn serve(listener: TcpListener, hub: Hub) -> io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(io::Error::other("only an address of this computer"));
    }
    let places = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                log(format_args!("api: can't take a connection: {error}"));
                sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        // When all places are taken, it is closed at once, so no order waits here.
        let Ok(place) = Arc::clone(&places).try_acquire_owned() else {
            continue;
        };
        let hub = hub.clone();
        tokio::spawn(async move {
            let _place = place;
            let service = service_fn(|request| async {
                Ok::<_, Infallible>(
                    answer(&hub, request)
                        .await
                        .unwrap_or_else(Problem::response),
                )
            });
            let connection = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(READ_WITHIN)
                .keep_alive(false)
                .max_buf_size(MAX_HEAD)
                .serve_connection(TokioIo::new(stream), service);
            // Whoever hung up or took too long doesn't need an answer.
            let _ = timeout(DONE_WITHIN, connection).await;
        });
    }
}

struct Problem(StatusCode, &'static str);

const NOT_FOUND: Problem = Problem(StatusCode::NOT_FOUND, "there is no such thing");
const NOT_UNDERSTOOD: Problem = Problem(StatusCode::BAD_REQUEST, "the body makes no sense here");

impl Problem {
    fn response(self) -> Response<Full<Bytes>> {
        let mut response = json_response(self.0, &json!({ "error": self.1 }));
        if self.0 == StatusCode::UNAUTHORIZED {
            let bearer = hyper::header::HeaderValue::from_static("Bearer");
            response.headers_mut().insert(WWW_AUTHENTICATE, bearer);
        }
        response
    }
}

impl From<SendError> for Problem {
    fn from(error: SendError) -> Self {
        match error {
            // The same answer as for any other path, so it doesn't say that the device exists.
            SendError::NoSuchDevice => NOT_FOUND,
            SendError::WrongKind => NOT_UNDERSTOOD,
            SendError::Forbidden => Self(StatusCode::FORBIDDEN, "you may not do that"),
            SendError::DoorOpen => Self(StatusCode::CONFLICT, "the door is open"),
            SendError::Replaced => Self(StatusCode::CONFLICT, "there was a newer order"),
            // Not 503: some programs then ask again by themselves, whenever they like.
            SendError::AskAgain => {
                Self(StatusCode::CONFLICT, "it stood still until now: ask again")
            }
            SendError::UnlockFirst => Self(
                StatusCode::CONFLICT,
                "the bolt was out in an open door: unlock it once, then lock again",
            ),
            SendError::Offline => Self(StatusCode::BAD_GATEWAY, "the device is not connected"),
            SendError::Failed => Self(StatusCode::BAD_GATEWAY, "the device failed"),
            SendError::Jammed => Self(StatusCode::BAD_GATEWAY, "the bolt is jammed"),
            SendError::NotConfirmed => {
                Self(StatusCode::GATEWAY_TIMEOUT, "the device didn't confirm it")
            }
        }
    }
}

fn json_response(status: StatusCode, body: &Value) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    let json = hyper::header::HeaderValue::from_static("application/json");
    response.headers_mut().insert(CONTENT_TYPE, json);
    response
}

fn done() -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::default());
    *response.status_mut() = StatusCode::NO_CONTENT;
    response
}

async fn answer(hub: &Hub, request: Request<Incoming>) -> Result<Response<Full<Bytes>>, Problem> {
    // The key comes first: without one, nothing says what there is.
    let front = bearer(request.headers()).and_then(|key| hub.front_with_key(key));
    let front = front.ok_or(Problem(StatusCode::UNAUTHORIZED, "a key is needed"))?;
    let (head, body) = request.into_parts();
    let path: Vec<&str> = head.uri.path().split('/').skip(1).collect();
    match (&head.method, path.as_slice()) {
        (&Method::GET, ["devices"]) => {
            let devices: Vec<Value> = front.devices().iter().map(view).collect();
            Ok(json_response(
                StatusCode::OK,
                &json!({ "devices": devices }),
            ))
        }
        (&Method::GET, ["devices", name]) => {
            let device = front.device(name).ok_or(NOT_FOUND)?;
            Ok(json_response(StatusCode::OK, &view(&device)))
        }
        (&Method::PATCH, ["devices", name]) => {
            // Before the body: what is wrong with it would say what kind of device it is.
            let kind = front.kind(name).ok_or(NOT_FOUND)?;
            let command = command(kind, &read(body).await?).ok_or(NOT_UNDERSTOOD)?;
            front.send(name, command).await?;
            Ok(done())
        }
        (&Method::POST, ["pretend", name]) => {
            front.kind(name).ok_or(NOT_FOUND)?;
            let what = parse(&read(body).await?).ok_or(NOT_UNDERSTOOD)?;
            front.pretend(name, what)?;
            Ok(done())
        }
        _ => Err(NOT_FOUND),
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn read(body: Incoming) -> Result<Bytes, Problem> {
    match timeout(READ_WITHIN, Limited::new(body, MAX_BODY).collect()).await {
        Ok(Ok(body)) => Ok(body.to_bytes()),
        Ok(Err(_)) => Err(Problem(StatusCode::PAYLOAD_TOO_LARGE, "too much")),
        Err(_) => Err(Problem(StatusCode::REQUEST_TIMEOUT, "too slow")),
    }
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Option<T> {
    serde_json::from_slice(body).ok()
}

fn view(device: &Device) -> Value {
    let (kind, state) = match device.state {
        State::Fan(fan) => (
            "fan",
            fan.map(|fan| json!({ "on": fan.on, "speed": fan.speed.percent() })),
        ),
        State::Light(light) => (
            "light",
            light.map(|light| match light.brightness {
                Some(brightness) => json!({ "on": light.on, "brightness": brightness.percent() }),
                None => json!({ "on": light.on }),
            }),
        ),
        State::Plug(on) => ("plug", on.map(|on| json!({ "on": on }))),
        State::Door(door) => (
            "door",
            match door {
                Door::Open => Some(json!("open")),
                Door::Closed => Some(json!("closed")),
                Door::Unknown => None,
            },
        ),
        State::Leak(leak) => (
            "leak",
            match leak {
                Leak::Wet => Some(json!("wet")),
                Leak::Dry => Some(json!("dry")),
                Leak::Unknown => None,
            },
        ),
        State::Lock(bolt) => (
            "lock",
            match bolt {
                Bolt::Locked => Some(json!("locked")),
                Bolt::Unlocked => Some(json!("unlocked")),
                Bolt::Jammed => Some(json!("jammed")),
                Bolt::Unknown => None,
            },
        ),
    };
    let state = state.unwrap_or_else(|| json!("unknown"));
    let mut view = json!({ "name": &*device.name, "kind": kind, "state": state });
    if let (Some(alert), Some(view)) = (device.alert, view.as_object_mut()) {
        let alert = match alert {
            Alert::Jammed => "jammed",
            Alert::NotLocking => "not_locking",
        };
        view.insert("alert".into(), json!(alert));
    }
    let look = device.look;
    let reasons = [
        (look.lock_failed, "lock_failed"),
        (look.too_long, "not_locked_for_too_long"),
    ];
    let reasons = reasons.iter().filter(|(is_so, _)| *is_so);
    let reasons: Vec<_> = reasons.map(|(_, why)| *why).collect();
    if let (false, Some(view)) = (reasons.is_empty(), view.as_object_mut()) {
        view.insert("needs_a_look".into(), json!(reasons));
    }
    if let (true, Some(view)) = (device.may_not_hold_door, view.as_object_mut()) {
        view.insert("bolt".into(), json!("may_not_hold_door"));
    }
    view
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change<T> {
    state: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FanChange {
    on: Option<bool>,
    speed: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LightChange {
    on: Option<bool>,
    brightness: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlugChange {
    on: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LockChange {
    Locked,
    Unlocked,
}

/// Reads a command for this kind of device.
fn command(kind: Kind, body: &[u8]) -> Option<Command> {
    // Outside is "it makes no sense", inside is "it wasn't mentioned".
    let level = |percent: Option<u8>| match percent {
        Some(percent) => Level::new(percent).map(Some),
        None => Some(None),
    };
    Some(match kind {
        Kind::Fan => {
            let Change { state } = parse::<Change<FanChange>>(body)?;
            let (on, speed) = (state.on, level(state.speed)?);
            Command::Set(Setting::Fan { on, speed })
        }
        Kind::Light => {
            let Change { state } = parse::<Change<LightChange>>(body)?;
            let (on, brightness) = (state.on, level(state.brightness)?);
            Command::Set(Setting::Light { on, brightness })
        }
        Kind::Plug => {
            let Change { state } = parse::<Change<PlugChange>>(body)?;
            Command::Set(Setting::Plug { on: state.on })
        }
        Kind::Lock => Command::Turn(match parse::<Change<LockChange>>(body)?.state {
            LockChange::Locked => Turn::Lock,
            LockChange::Unlocked => Turn::Unlock,
        }),
        Kind::Door | Kind::Leak => return None,
    })
}
