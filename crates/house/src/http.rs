//! The HTTP API: JSON, one request per connection, and a key for every request.
//!
//! | Request | Body | Answer |
//! |---|---|---|
//! | `GET /devices` | | every device the caller may see |
//! | `GET /changes` | | an event stream with those devices, then each change |
//! | `GET /devices/{name}` | | one device |
//! | `PATCH /devices/{name}` | `{"state": {"on": true, "speed": 40}}`, `{"state": "locked"}`, or `{"state": "on"}` for an alarm | 204 when the device has done it |
//! | `POST /devices/{name}/ticket` | | `{"ticket": "…", "seconds": 30}`, for one PIN |
//! | `PATCH /devices/{name}` | `{"state": "unlocked", "ticket": "…", "pin": "…"}`, for a garage door with `"open"`, for an alarm with `"off"` | `{"wrong_tries": 0}` when the device has done it |
//! | `POST /passes/{purpose}/ticket` | | `{"ticket": "…", "seconds": 30}`, for one PIN |
//! | `POST /passes/{purpose}` | `{"ticket": "…", "pin": "…"}` | `{"pass": "…", "seconds": 300, "wrong_tries": 0}` |
//! | `DELETE /passes/{purpose}` | | 204: this screen has no pass for this any more |
//! | `POST /passes/{purpose}/check` | `{"pass": "…", "screen": "hall-screen"}` | `{"seconds": 287}` when it is good and that screen's |
//! | `POST /pretend/{name}` | `{"door": "open"}`, `{"jams": true}`: see [`crate::pretend`] | 204 |
//!
//! A `temperature` is read only. Its state is `{"fahrenheit": 69}` in whole degrees or `"unknown"`.
//! Set a pretend thermometer with `POST /pretend/{name}` and `{"fahrenheit": 80}`.
//!
//! A `garage` is `"closed"`, `"open"`, `"moving"` or `"unknown"`, and nothing here closes one. An `alarm` is `"off"`, `"on"`,
//! `"ringing"` or `"unknown"`.
//!
//! A `purpose` is `cameras`, `wall` or `family`. A pass for one is worth nothing for another, and nothing for a device.
//!
//! In a JSON error, `error` is a sentence for people and `code` stays the same for programs.
//!
//! | HTTP status | Codes |
//! |---|---|
//! | 400 | `not_understood` |
//! | 401 | `key_needed` |
//! | 403 | `not_allowed`, `pin_needed`, `wrong_pin` with `tries_left` |
//! | 404 | `not_found` |
//! | 408 | `too_slow` |
//! | 409 | `door_open`, `replaced`, `unlock_first`, `ask_again`, `ticket_gone`, `busy`, `pins_off`, `pass_gone`, `ringing` |
//! | 413 | `too_large` |
//! | 423 | `paused` with `seconds` |
//! | 500 | `stream_failed` |
//! | 502 | `not_connected`, `device_failed`, `jammed` |
//! | 504 | `not_confirmed` |

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::{BodyExt as _, Either, Full, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderValue, WWW_AUTHENTICATE,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rules::lock::Alert;
use rules::pins::Want;
use rules::{Alarm, Bolt, Command, Door, Garage, Goal, Kind, Leak, Level, Setting, State, Turn};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, timeout};

use crate::hub::{Device, Hub, SendError, Stream};
use crate::log;

mod passes;
mod unlock;

const MAX_CONNECTIONS: usize = 32;
const STILL_HERE: Duration = Duration::from_secs(15);
const WRITE_WITHIN: Duration = Duration::from_secs(5);
const MAX_BODY: usize = 4 * 1024;
const MAX_HEAD: usize = 16 * 1024;
/// For the head of a request, and again for its body.
const READ_WITHIN: Duration = Duration::from_secs(5);
/// For an ordinary request, so more than the slowest lock takes.
const DONE_WITHIN: Duration = Duration::from_secs(40);

type Reply = Response<Either<Full<Bytes>, Events>>;
type Feed = (Stream, mpsc::Sender<Bytes>);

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
        tokio::spawn(serve_one(stream, hub.clone(), place));
    }
}

async fn serve_one(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    hub: Hub,
    place: OwnedSemaphorePermit,
) {
    let (start, mut started) = mpsc::channel(1);
    let service = service_fn(|request| async {
        Ok::<_, Infallible>(
            answer(&hub, request, &start)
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
    tokio::pin!(connection);
    // Only an accepted stream trades its ordinary place and deadline for a stream place.
    tokio::select! {
        _ = &mut connection => {}
        _ = sleep(DONE_WITHIN) => {}
        Some((stream, send)) = started.recv() => {
            drop(place);
            tokio::select! {
                biased;
                _ = stream.replaced => {}
                _ = connection => {}
                _ = send_events(stream.first, stream.changes, send) => {}
            }
        }
    }
}

struct Problem(StatusCode, &'static str, &'static str);

const NOT_FOUND: Problem = Problem(StatusCode::NOT_FOUND, "not_found", "there is no such thing");
const NOT_UNDERSTOOD: Problem = Problem(
    StatusCode::BAD_REQUEST,
    "not_understood",
    "the body makes no sense here",
);

impl Problem {
    fn response(self) -> Reply {
        let Self(status, code, error) = self;
        let mut response = json_response(status, &json!({ "error": error, "code": code }));
        if status == StatusCode::UNAUTHORIZED {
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
            SendError::Forbidden => {
                Self(StatusCode::FORBIDDEN, "not_allowed", "you may not do that")
            }
            SendError::DoorOpen => Self(StatusCode::CONFLICT, "door_open", "the door is open"),
            SendError::Replaced => {
                Self(StatusCode::CONFLICT, "replaced", "there was a newer order")
            }
            // Not 503: some programs then ask again by themselves, whenever they like.
            SendError::AskAgain => Self(
                StatusCode::CONFLICT,
                "ask_again",
                "it stood still until now: ask again",
            ),
            SendError::NeedsPin => Self(
                StatusCode::FORBIDDEN,
                "pin_needed",
                "it needs a parent's PIN",
            ),
            SendError::Ringing => Self(
                StatusCode::CONFLICT,
                "ringing",
                "the alarm is ringing: only a parent's PIN turns it off",
            ),
            SendError::UnlockFirst => Self(
                StatusCode::CONFLICT,
                "unlock_first",
                "the bolt was out in an open door: unlock it once, then lock again",
            ),
            SendError::Offline => Self(
                StatusCode::BAD_GATEWAY,
                "not_connected",
                "the device is not connected",
            ),
            SendError::Failed => Self(
                StatusCode::BAD_GATEWAY,
                "device_failed",
                "the device failed",
            ),
            SendError::Jammed => Self(StatusCode::BAD_GATEWAY, "jammed", "the bolt is jammed"),
            SendError::NotConfirmed => Self(
                StatusCode::GATEWAY_TIMEOUT,
                "not_confirmed",
                "the device didn't confirm it",
            ),
        }
    }
}

fn json_response(status: StatusCode, body: &Value) -> Reply {
    let mut response = Response::new(Either::Left(Full::new(Bytes::from(body.to_string()))));
    *response.status_mut() = status;
    let json = hyper::header::HeaderValue::from_static("application/json");
    response.headers_mut().insert(CONTENT_TYPE, json);
    response
}

fn done() -> Reply {
    let mut response = Response::new(Either::Left(Full::default()));
    *response.status_mut() = StatusCode::NO_CONTENT;
    response
}

async fn answer(
    hub: &Hub,
    request: Request<Incoming>,
    start: &mpsc::Sender<Feed>,
) -> Result<Reply, Problem> {
    // The key comes first: without one, nothing says what there is.
    let front = bearer(request.headers()).and_then(|key| hub.front_with_key(key));
    let front = front.ok_or(Problem(
        StatusCode::UNAUTHORIZED,
        "key_needed",
        "a key is needed",
    ))?;
    let (head, body) = request.into_parts();
    let path: Vec<&str> = head.uri.path().split('/').skip(1).collect();
    match (&head.method, path.as_slice()) {
        (&Method::GET, ["changes"]) => {
            if !body.is_end_stream() {
                return Err(NOT_UNDERSTOOD);
            }
            let stream = front.stream()?;
            let (send, receive) = mpsc::channel(1);
            start.try_send((stream, send)).map_err(|_| {
                Problem(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "stream_failed",
                    "couldn't start listening",
                )
            })?;
            let mut response = Response::new(Either::Right(Events(receive)));
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(response)
        }
        (&Method::GET, ["devices"]) => Ok(json_response(StatusCode::OK, &all(&front.devices()))),
        (&Method::GET, ["devices", name]) => {
            let device = front.device(name).ok_or(NOT_FOUND)?;
            Ok(json_response(StatusCode::OK, &view(&device)))
        }
        (&Method::PATCH, ["devices", name]) => {
            // Before the body: what is wrong with it would say what kind of device it is.
            let kind = front.kind(name).ok_or(NOT_FOUND)?;
            let body = read(body).await?;
            if let Some(pin) = unlock::read(kind, &body) {
                return Ok(unlock::with_pin(&front, Want::with(name, kind), pin).await);
            }
            let command = command(kind, &body).ok_or(NOT_UNDERSTOOD)?;
            front.send(name, command).await?;
            Ok(done())
        }
        (&Method::POST, ["devices", name, "ticket"]) => {
            Ok(unlock::ticket(front.ticket(name).await))
        }
        (method, ["passes", purpose, rest @ ..]) => {
            passes::answer(&front, method, purpose, rest, body).await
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

/// Hyper asks for frames only while it can write. Let just one wait for it.
struct Events(mpsc::Receiver<Bytes>);

impl Body for Events {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0
            .poll_recv(cx)
            .map(|bytes| bytes.map(|data| Ok(Frame::data(data))))
    }
}

/// End the connection on a gap or when Hyper can't take the next event in time.
/// Until the socket buffers fill, a reader that stopped can still look healthy.
async fn send_events(
    first: Vec<Device>,
    mut changes: broadcast::Receiver<Device>,
    send: mpsc::Sender<Bytes>,
) {
    let mut heartbeat = interval_at(Instant::now() + STILL_HERE, STILL_HERE);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut event = Bytes::from(format!("event: all\ndata: {}\n\n", all(&first)));
    drop(first);
    while let Ok(Ok(())) = timeout(WRITE_WITHIN, send.send(event)).await {
        event = tokio::select! {
            biased;
            _ = heartbeat.tick() => Bytes::from_static(b": still here\n\n"),
            change = changes.recv() => match change {
                Ok(device) => Bytes::from(format!("event: device\ndata: {}\n\n", view(&device))),
                Err(_) => return,
            },
        };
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
        Ok(Err(_)) => Err(Problem(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "too much",
        )),
        Err(_) => Err(Problem(StatusCode::REQUEST_TIMEOUT, "too_slow", "too slow")),
    }
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Option<T> {
    serde_json::from_slice(body).ok()
}

fn all(devices: &[Device]) -> Value {
    let devices: Vec<_> = devices.iter().map(view).collect();
    json!({ "devices": devices })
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
        State::Temperature(degrees) => ("temperature", degrees.map(|f| json!({ "fahrenheit": f }))),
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
        State::Garage(garage) => (
            "garage",
            match garage {
                Garage::Closed => Some(json!("closed")),
                Garage::Open => Some(json!("open")),
                Garage::Moving => Some(json!("moving")),
                Garage::Unknown => None,
            },
        ),
        State::Alarm(alarm) => (
            "alarm",
            match alarm {
                Alarm::Off => Some(json!("off")),
                Alarm::On => Some(json!("on")),
                Alarm::Ringing => Some(json!("ringing")),
                Alarm::Unknown => None,
            },
        ),
    };
    let state = state.unwrap_or_else(|| json!("unknown"));
    let mut view =
        json!({ "name": &*device.name, "label": &*device.label, "kind": kind, "state": state });
    if let (Some(room), Some(view)) = (&device.room, view.as_object_mut()) {
        view.insert("room".into(), json!(&**room));
    }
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
    if let (Some(door), Some(view)) = (&device.door, view.as_object_mut()) {
        view.insert("door".into(), json!(&**door));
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

/// There is no word for closing one.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum GarageChange {
    Open,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AlarmChange {
    On,
    Off,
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
        Kind::Garage => Command::Reach(match parse::<Change<GarageChange>>(body)?.state {
            GarageChange::Open => Goal::GarageOpen,
        }),
        Kind::Alarm => Command::Reach(match parse::<Change<AlarmChange>>(body)?.state {
            AlarmChange::On => Goal::AlarmOn,
            AlarmChange::Off => Goal::AlarmOff,
        }),
        Kind::Door | Kind::Leak | Kind::Temperature => return None,
    })
}

#[cfg(test)]
mod tests {
    use hyper::client::conn::http1::handshake;
    use tokio::io::{AsyncRead, AsyncWrite, duplex};
    use tokio::net::TcpStream;

    use super::*;
    use crate::Settings;
    use crate::keys::{KeyHash, new_key};

    #[tokio::test]
    async fn an_open_door_has_its_own_code() {
        let response = Problem::from(SendError::DoorOpen).response();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let error = parse::<Value>(&body).unwrap();
        assert_eq!(error.get("code"), Some(&json!("door_open")));
    }

    async fn listen(
        client: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        key: &str,
    ) -> Response<Incoming> {
        let (mut ask, connection) = handshake(TokioIo::new(client)).await.unwrap();
        tokio::spawn(connection);
        let request = Request::get("/changes")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Full::<Bytes>::default())
            .unwrap();
        ask.send_request(request).await.unwrap()
    }

    async fn event(body: &mut Incoming) -> String {
        let mut text = Vec::new();
        while !text.ends_with(b"\n\n") {
            let frame = body.frame().await.unwrap().unwrap();
            text.extend_from_slice(frame.data_ref().unwrap());
        }
        String::from_utf8(text).unwrap()
    }

    #[tokio::test]
    async fn a_third_stream_replaces_only_that_callers_oldest_connection() {
        let [key, other] = std::array::from_fn(|_| new_key().unwrap());
        let settings = format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [{{ name = "sea-lamp", kind = "plug" }}]
            callers = [
                {{ name = "watch", key_hash = "{}", devices = "all", may = ["read"] }},
                {{ name = "other", key_hash = "{}", devices = "all", may = ["read"] }},
            ]
        "#,
            KeyHash::of(&key).to_hex(),
            KeyHash::of(&other).to_hex()
        );
        let (hub, drivers) = Hub::new(Settings::parse(&settings).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, hub));
        let mut bodies = Vec::new();
        // The oldest connection overall belongs to somebody else.
        for key in [&other, &key, &key, &key] {
            let client = TcpStream::connect(address).await.unwrap();
            let mut body = listen(client, key).await.into_body();
            assert!(event(&mut body).await.starts_with("event: all\n"));
            bodies.push(body);
        }
        let mut oldest = bodies.remove(1);
        let end = timeout(Duration::from_secs(2), oldest.frame())
            .await
            .unwrap();
        assert!(!matches!(end, Some(Ok(_))));
        let [plug] = drivers.try_into().ok().unwrap();
        plug.link.report(State::Plug(Some(true)));
        for mut body in bodies {
            assert!(event(&mut body).await.starts_with("event: device\n"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_only_hears_its_devices_and_starts_over_after_a_gap() {
        let key = new_key().unwrap();
        let settings = format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [
                {{ name = "sea-door", kind = "door", room = "Hall", silent_after_minutes = 5 }},
                {{ name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true }},
            ]
            [[callers]]
            name = "watch"
            key_hash = "{}"
            may = ["read", "lock"]
            devices = ["sea-door"]
        "#,
            KeyHash::of(&key).to_hex()
        );
        let (hub, drivers) = Hub::new(Settings::parse(&settings).unwrap());
        let [door, bolt] = drivers.try_into().ok().unwrap();
        let places = Arc::new(Semaphore::new(1));
        let open = || {
            let (client, server) = duplex(4096);
            let place = Arc::clone(&places).try_acquire_owned().unwrap();
            tokio::spawn(serve_one(server, hub.clone(), place));
            listen(client, &key)
        };
        let response = open().await;
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "text/event-stream"
        );
        let mut body = response.into_body();
        // Before reading even the first event, two visible changes, then a busy hidden lock.
        door.link.report(State::Door(Door::Open));
        door.link.report(State::Door(Door::Closed));
        for _ in 0..128 {
            bolt.link.report(State::Lock(Bolt::Locked));
            bolt.link.report(State::Lock(Bolt::Unlocked));
        }
        let state = |state: &str| json!({"name":"sea-door","label":"Sea door","room":"Hall","kind":"door","state":state});
        let first = |value| {
            format!(
                "event: all\ndata: {}\n\n",
                json!({"devices":[state(value)]})
            )
        };
        assert_eq!(event(&mut body).await, first("unknown"));
        for value in ["open", "closed"] {
            assert_eq!(
                event(&mut body).await,
                format!("event: device\ndata: {}\n\n", state(value))
            );
        }
        // The ordinary place is free. The clock passes the ordinary deadline without a change.
        assert_eq!(places.available_permits(), 1);
        for _ in 0..3 {
            assert_eq!(event(&mut body).await, ": still here\n\n");
        }
        // The connection gets no turn until the hub has already filled the queue.
        for _ in 0..128 {
            door.link.report(State::Door(Door::Open));
            door.link.report(State::Door(Door::Closed));
        }
        door.link.report(State::Door(Door::Open));
        let end = timeout(WRITE_WITHIN, body.frame()).await.unwrap();
        assert!(!matches!(end, Some(Ok(_))));
        let mut fresh = open().await.into_body();
        assert_eq!(event(&mut fresh).await, first("open"));
    }
}
