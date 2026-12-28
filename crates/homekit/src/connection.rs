//! One connection: requests in, answers and events out, all in turn.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime},
};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use socket2::{SockRef, TcpKeepalive};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::OwnedSemaphorePermit,
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::{
    Devices, Refusal, State,
    accessory::{BRIDGE, Place, Source},
    crypto::Refused,
    frames::Direction,
    http::{Request, Response, take_request},
    pairing::{Setup, Verified, Verify, manage},
    server::Shared,
    store::Pairing,
};

/// Pair-setup's largest message is under 1 KB.
const LARGEST_STRANGER_BODY: usize = 4 * 1024;
/// A scene that sets everything in the house at once.
const LARGEST_BODY: usize = 64 * 1024;

// HAP status codes, from table 6-11 of the specification.
const NOT_ALLOWED: i32 = -70401;
const READ_ONLY: i32 = -70404;
const WRITE_ONLY: i32 = -70405;
const NO_EVENTS: i32 = -70406;
const NOT_FOUND: i32 = -70409;
const INVALID: i32 = -70410;

impl Refusal {
    fn status(self) -> i32 {
        match self {
            Self::Unreachable => -70402,
            Self::Busy => -70403,
            Self::TimedOut => -70408,
            Self::NotNow => -70412,
        }
    }
}

pub(crate) struct Connection<D> {
    shared: Arc<Shared<D>>,
    stream: TcpStream,
    id: u64,
    received: Vec<u8>,
    /// When the first byte of an unfinished request came.
    began: Option<Instant>,
    /// When a connection without a session ends.
    until: Instant,
    setup: Setup,
    verify: Verify,
    session: Option<Session>,
}

/// After pair-verify.
struct Session {
    controller: Pairing,
    incoming: Direction,
    outgoing: Direction,
    plain: Vec<u8>,
    known: BTreeMap<Place, Known>,
    prepared: Option<Prepared>,
    _seat: OwnedSemaphorePermit,
}

/// Something the controller has read, or wants to hear about.
struct Known {
    /// The last change it was told, or that it didn't need to hear.
    seen: u64,
    /// What it thinks the value is. It isn't told its own change.
    told: Option<State>,
    /// It wants to hear about it. When that comes after a read, a change in between still counts.
    follows: bool,
}

/// A timed write that may come.
struct Prepared {
    pid: u64,
    time: Time,
}

/// How long a timed write may take, from its promise on. The steady clock can stand still while the
/// computer sleeps, and the wall clock can be set, so both have to agree that there is time left.
#[derive(Clone, Copy)]
struct Time {
    steady: Instant,
    wall: SystemTime,
    lasts: Duration,
}

impl Time {
    fn starts(lasts: Duration) -> Self {
        Self {
            steady: Instant::now(),
            wall: SystemTime::now(),
            lasts,
        }
    }

    fn is_up(self) -> bool {
        self.is_up_at(Instant::now(), SystemTime::now())
    }

    fn is_up_at(self, steady: Instant, wall: SystemTime) -> bool {
        // An error: the wall clock was set back, and then nobody knows.
        let wall = wall.duration_since(self.wall);
        steady.duration_since(self.steady) > self.lasts || !wall.is_ok_and(|it| it <= self.lasts)
    }
}

#[derive(Deserialize)]
struct PrepareRequest {
    pid: u64,
    /// In milliseconds.
    ttl: u64,
}

#[derive(Deserialize)]
struct WriteRequest {
    characteristics: Vec<Write>,
    pid: Option<u64>,
}

#[derive(Deserialize)]
struct Write {
    aid: u64,
    iid: u64,
    value: Option<Value>,
    ev: Option<bool>,
}

impl Session {
    fn new(verified: Verified, seat: OwnedSemaphorePermit) -> Result<Self, Refused> {
        let Verified { controller, secret } = verified;
        Ok(Self {
            controller,
            incoming: Direction::from_controller(secret.as_bytes())?,
            outgoing: Direction::to_controller(secret.as_bytes())?,
            plain: Vec::new(),
            known: BTreeMap::new(),
            prepared: None,
            _seat: seat,
        })
    }

    /// `now` is the last change there was, for something it hears of for the first time.
    fn known(&mut self, place: Place, now: u64) -> &mut Known {
        self.known.entry(place).or_insert(Known {
            seen: now,
            told: None,
            follows: false,
        })
    }
}

impl<D: Devices> Connection<D> {
    pub(crate) fn new(shared: Arc<Shared<D>>, stream: TcpStream, id: u64) -> Self {
        let until = Instant::now() + shared.limits.verify;
        let (setup, verify) = (Setup::default(), Verify::default());
        Self {
            shared,
            stream,
            id,
            received: Vec::new(),
            began: None,
            until,
            setup,
            verify,
            session: None,
        }
    }

    /// Ends when either side has had enough. Why doesn't matter to anyone: controllers just connect again.
    pub(crate) async fn run(mut self) {
        let _ = self.serve().await;
        self.shared.no_stranger(self.id);
    }

    async fn serve(&mut self) -> Result<(), Refused> {
        // Without keepalive a phone that left the house would hold its place for ever.
        let keepalive = TcpKeepalive::new()
            .with_time(Duration::from_secs(60))
            .with_interval(Duration::from_secs(15));
        let _ = SockRef::from(&self.stream).set_tcp_keepalive(&keepalive);
        let _ = self.stream.set_nodelay(true);
        let mut news = self.shared.news.follow();
        let mut chunk = [0; 2048];
        loop {
            while let Some(request) = self.next_request()? {
                if self.session.is_none() {
                    self.shared.wait_for_turn().await;
                }
                let (response, session) = self.answer(request).await?;
                self.send(response.encode()).await?;
                // Not before its answer, which isn't encrypted yet.
                if session.is_some() {
                    self.session = session;
                }
            }
            news.mark_unchanged();
            self.send_news().await?;

            let deadline = match (self.began, &self.session) {
                (began, None) => Some(began.map_or(self.until, |at| {
                    self.until.min(at + self.shared.limits.request)
                })),
                (began, Some(_)) => began.map(|at| at + self.shared.limits.request),
            };
            tokio::select! {
                read = self.stream.read(&mut chunk) => match read {
                    Ok(size @ 1..) => self.received.extend(chunk.get(..size).unwrap_or_default()),
                    _ => return Ok(()),
                },
                _ = news.changed() => {}
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => return Err(Refused),
            }
        }
    }

    /// The next whole request. From pair-verify on, every byte must come out of a frame.
    fn next_request(&mut self) -> Result<Option<Request>, Refused> {
        let request = match &mut self.session {
            None => take_request(&mut self.received, LARGEST_STRANGER_BODY)?,
            Some(session) => {
                session
                    .incoming
                    .open(&mut self.received, &mut session.plain)?;
                take_request(&mut session.plain, LARGEST_BODY)?
            }
        };
        let rest = !self.received.is_empty()
            || self
                .session
                .as_ref()
                .is_some_and(|session| !session.plain.is_empty());
        self.began = match self.began {
            Some(began) if request.is_none() && rest => Some(began),
            _ => rest.then(Instant::now),
        };
        Ok(request)
    }

    async fn send(&mut self, mut bytes: Vec<u8>) -> Result<(), Refused> {
        if let Some(session) = &mut self.session {
            bytes = session.outgoing.seal(&bytes)?;
        }
        let sent = timeout(self.shared.limits.request, self.stream.write_all(&bytes)).await;
        sent.map_err(|_| Refused)?.map_err(|_| Refused)
    }

    async fn send_news(&mut self) -> Result<(), Refused> {
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        if !self.shared.access.knows(&session.controller) {
            return Err(Refused);
        }
        let mut events = Vec::new();
        {
            let latest = self.shared.news.latest();
            let following = session.known.iter_mut().filter(|(_, known)| known.follows);
            for (place, known) in following {
                if let Some((count, state)) = latest.get(place)
                    && *count > known.seen
                {
                    known.seen = *count;
                    if known.told.replace(*state) != Some(*state) {
                        events.push(
                            json!({ "aid": place.0, "iid": place.1, "value": state.to_json() }),
                        );
                    }
                }
            }
        }
        if events.is_empty() {
            return Ok(());
        }
        self.send(Response::json("200 OK", &json!({ "characteristics": events })).encode_event())
            .await
    }

    /// The answer, and a session when that begins with it. An error closes the connection.
    async fn answer(&mut self, request: Request) -> Result<(Response, Option<Session>), Refused> {
        let Request {
            method,
            path,
            query,
            body,
        } = request;
        let bad = || Response::empty("400 Bad Request");
        let response = match (method.as_str(), path.as_str(), &mut self.session) {
            ("POST", "/pair-setup", _) => self.pair_setup(&body).await.unwrap_or_else(bad),
            ("POST", "/pair-verify", None) => return self.pair_verify(&body),
            ("POST", "/identify", _) => self.identify(),
            (_, _, None) => Response::json(
                "470 Connection Authorization Required",
                &json!({ "status": NOT_ALLOWED }),
            ),
            // It was removed while this request was on its way.
            (_, _, Some(session)) if !self.shared.access.knows(&session.controller) => {
                return Err(Refused);
            }
            ("POST", "/pairings", Some(session)) => {
                let answer = manage(&self.shared.access, &session.controller, &body);
                answer.map_or_else(bad, |answer| {
                    if answer.pairings_changed {
                        self.shared.pairings_changed();
                    }
                    Response::pairing(answer.tlv)
                })
            }
            ("GET", "/accessories", Some(session)) => accessories(&self.shared, session).await,
            ("GET", "/characteristics", Some(session)) => read(&self.shared, session, &query)
                .await
                .unwrap_or_else(bad),
            ("PUT", "/characteristics", Some(session)) => write(&self.shared, session, &body)
                .await
                .unwrap_or_else(bad),
            ("PUT", "/prepare", Some(session)) => {
                prepare(session, &body, self.shared.limits.timed_write).unwrap_or_else(bad)
            }
            _ => Response::empty("404 Not Found"),
        };
        // It was removed while this was being done. Only a controller that removes itself still gets its answer.
        if let Some(session) = &self.session
            && path != "/pairings"
            && !self.shared.access.knows(&session.controller)
        {
            return Err(Refused);
        }
        Ok((response, None))
    }

    async fn pair_setup(&mut self, body: &[u8]) -> Option<Response> {
        let was_busy = self.setup.busy();
        let answer = self.setup.handle(&self.shared.access, body)?;
        if self.setup.busy() && !was_busy {
            self.until = Instant::now() + self.shared.limits.setup;
        }
        self.shared.setting_up(self.id, self.setup.busy());
        if answer.pairings_changed {
            self.shared.pairings_changed();
        }
        if self.setup.busy() {
            sleep(self.shared.limits.pace).await; // and nobody else gets a turn
        }
        Some(Response::pairing(answer.tlv))
    }

    fn pair_verify(&mut self, body: &[u8]) -> Result<(Response, Option<Session>), Refused> {
        let Some((answer, verified)) = self.verify.handle(&self.shared.access, body) else {
            return Ok((Response::empty("400 Bad Request"), None));
        };
        let session = verified.map(|verified| {
            let seats = &self.shared.seats;
            // A guest can't take the last quarter: an admin needs a seat to throw the guest out.
            let kept = self.shared.limits.sessions / 4;
            let full = !verified.controller.admin && seats.available_permits() <= kept;
            let seat = Arc::clone(seats).try_acquire_owned().ok();
            let seat = seat.filter(|_| !full).ok_or_else(|| {
                log::warn!("too many HomeKit sessions");
                Refused
            })?;
            self.shared.no_stranger(self.id);
            Session::new(verified, seat)
        });
        Ok((Response::pairing(answer.tlv), session.transpose()?))
    }

    /// Before pairing anyone may ask the bridge to show itself.
    fn identify(&self) -> Response {
        if self.shared.access.store().paired() {
            return Response::json("400 Bad Request", &json!({ "status": NOT_ALLOWED }));
        }
        self.shared.devices.identify(BRIDGE);
        Response::empty("204 No Content")
    }
}

async fn accessories<D: Devices>(shared: &Arc<Shared<D>>, session: &mut Session) -> Response {
    let places = shared.database.readable();
    let values: BTreeMap<Place, Value> = read_all(shared, session, &places)
        .await
        .into_iter()
        .zip(&places)
        // It has no place for a status, so null: a guess could show an open door as closed.
        .map(|(value, place)| (*place, value.unwrap_or_default()))
        .collect();
    let list = shared
        .database
        .to_json(|place| values.get(&place).cloned().unwrap_or_default());
    Response::json("200 OK", &list)
}

/// `GET /characteristics?id=2.11,3.62`, with `meta`, `perms`, `type` and `ev` for more about each.
async fn read<D: Devices>(
    shared: &Arc<Shared<D>>,
    session: &mut Session,
    query: &str,
) -> Option<Response> {
    let wants = |name| {
        query
            .split('&')
            .any(|part| part.split_once('=') == Some((name, "1")))
    };
    let ids = query.split('&').find_map(|part| part.strip_prefix("id="))?;
    let place = |id: &str| {
        let (aid, iid) = id.split_once('.')?;
        Some((aid.parse().ok()?, iid.parse().ok()?))
    };
    let places = ids.split(',').map(place).collect::<Option<Vec<Place>>>()?;

    let results = read_all(shared, session, &places).await;
    let all_well = results.iter().all(Result::is_ok);
    let mut list = Vec::new();
    for (place, result) in places.iter().zip(results) {
        let mut json = Map::from_iter([
            ("aid".into(), place.0.into()),
            ("iid".into(), place.1.into()),
        ]);
        if !all_well {
            json.insert(
                "status".into(),
                result.as_ref().err().copied().unwrap_or(0).into(),
            );
        }
        if let Ok(value) = result {
            json.insert("value".into(), value);
        }
        if let Some(found) = shared.database.find(*place) {
            if wants("meta") {
                found.describe(&mut json);
            }
            if wants("perms") {
                json.insert("perms".into(), found.perms().into());
            }
            if wants("type") {
                json.insert("type".into(), found.kind().into());
            }
            if wants("ev") {
                let follows = session.known.get(place).is_some_and(|known| known.follows);
                json.insert("ev".into(), follows.into());
            }
        }
        list.push(Value::Object(json));
    }
    let status = if all_well {
        "200 OK"
    } else {
        "207 Multi-Status"
    };
    Some(Response::json(status, &json!({ "characteristics": list })))
}

/// Asks all devices at once, so one that doesn't answer holds up nothing but itself.
async fn read_all<D: Devices>(
    shared: &Arc<Shared<D>>,
    session: &mut Session,
    places: &[Place],
) -> Vec<Result<Value, i32>> {
    let mut results = Vec::with_capacity(places.len());
    let mut reads = JoinSet::new();
    let now = shared.news.count();
    for (index, place) in places.iter().copied().enumerate() {
        results.push(match shared.database.find(place) {
            None => Err(NOT_FOUND),
            Some(found) if !found.may("pr") => Err(WRITE_ONLY),
            Some(found) => match &found.source {
                Source::Identify => Err(WRITE_ONLY),
                Source::Fixed(value) => Ok(value.clone()),
                Source::Live(property) => {
                    // Unless it answers, the controller shows an error from here on, not what it was told
                    // before. So it must hear the next change, even back to the same value.
                    let known = session.known(place, now);
                    known.told = None;
                    if !known.follows {
                        known.seen = now;
                    }
                    let (shared, property) = (Arc::clone(shared), *property);
                    reads.spawn(async move {
                        let read = shared.devices.read(place.0, property);
                        let state = timeout(shared.limits.device, read)
                            .await
                            .unwrap_or(Err(Refusal::TimedOut));
                        if state.is_ok_and(|state| state.property() != property) {
                            log::error!(
                                "accessory {} answered another question than {property:?}",
                                place.0
                            );
                            return (index, place, Err(Refusal::Unreachable));
                        }
                        (index, place, state)
                    });
                    // Unless it answers. This also covers a bug that ends its task.
                    Err(Refusal::Unreachable.status())
                }
            },
        });
    }
    while let Some(done) = reads.join_next().await {
        let Ok((index, place, state)) = done else {
            continue;
        };
        if let (Ok(state), Some(known)) = (state, session.known.get_mut(&place)) {
            known.told = Some(state);
        }
        if let Some(result) = results.get_mut(index) {
            *result = state.map(State::to_json).map_err(Refusal::status);
        }
    }
    results
}

async fn write<D: Devices>(
    shared: &Arc<Shared<D>>,
    session: &mut Session,
    body: &[u8],
) -> Option<Response> {
    let WriteRequest {
        characteristics,
        pid,
    } = serde_json::from_slice(body).ok()?;
    // A timed write counts once, and only in time.
    let mut time = None;
    let in_time = pid.map(|pid| {
        let prepared = session.prepared.take();
        time = prepared.as_ref().map(|prepared| prepared.time);
        prepared.is_some_and(|prepared| prepared.pid == pid && !prepared.time.is_up())
    });
    let mut statuses = Vec::with_capacity(characteristics.len());
    let mut states: BTreeMap<u64, Vec<(usize, Place, State)>> = BTreeMap::new();
    for (index, wanted) in characteristics.iter().enumerate() {
        let status = if in_time == Some(false) {
            Err(INVALID)
        } else {
            check_write(shared, session, wanted, in_time.is_some()).map(|state| {
                if let Some(state) = state {
                    states.entry(wanted.aid).or_default().push((
                        index,
                        (wanted.aid, wanted.iid),
                        state,
                    ));
                }
            })
        };
        statuses.push(status.err().unwrap_or(0));
    }

    let now = shared.news.count();
    let results = write_all(shared, &session.controller, time, states).await;
    for (index, place, state, result) in results {
        session.known(place, now).told = result.is_ok().then_some(state);
        if let Some(status) = statuses.get_mut(index) {
            *status = result.err().unwrap_or(0);
        }
    }

    if statuses.iter().all(|status| *status == 0) {
        return Some(Response::empty("204 No Content"));
    }
    let list: Vec<Value> = characteristics
        .iter()
        .zip(statuses)
        .map(|(wanted, status)| json!({ "aid": wanted.aid, "iid": wanted.iid, "status": status }))
        .collect();
    Some(Response::json(
        "207 Multi-Status",
        &json!({ "characteristics": list }),
    ))
}

/// Does what needs no device, and gives the state that one must be asked for.
fn check_write<D: Devices>(
    shared: &Shared<D>,
    session: &mut Session,
    wanted: &Write,
    timed: bool,
) -> Result<Option<State>, i32> {
    let place = (wanted.aid, wanted.iid);
    let found = shared.database.find(place).ok_or(NOT_FOUND)?;
    let state = match (&wanted.value, &found.source) {
        // It asks for nothing, or for null. "Done" would be a lie.
        (None, _) if wanted.ev.is_none() => return Err(INVALID),
        (None, _) => None,
        (Some(_), _) if !found.may("pw") => return Err(READ_ONLY),
        (Some(_), _) if found.may("tw") && !timed => return Err(INVALID),
        (Some(_), Source::Identify) => {
            shared.devices.identify(wanted.aid);
            None
        }
        (Some(_), Source::Fixed(_)) => return Err(READ_ONLY),
        (Some(value), Source::Live(property)) => {
            Some(State::from_json(*property, value).ok_or(INVALID)?)
        }
    };
    match wanted.ev {
        Some(true) if !found.may("ev") => return Err(NO_EVENTS),
        Some(true) => {
            session.known(place, shared.news.count()).follows = true;
        }
        Some(false) => {
            if let Some(known) = session.known.get_mut(&place) {
                known.follows = false;
            }
        }
        None => {}
    }
    Ok(state)
}

/// All accessories at once, but each one's own writes in order. One that had to wait for others isn't begun
/// any more when that took too long, or when its sender was removed meanwhile: it could move a bolt minutes
/// later. `time` is the one of a timed write.
async fn write_all<D: Devices>(
    shared: &Arc<Shared<D>>,
    by: &Pairing,
    time: Option<Time>,
    states: BTreeMap<u64, Vec<(usize, Place, State)>>,
) -> Vec<(usize, Place, State, Result<(), i32>)> {
    // Unless they answer. This also covers a bug that ends a task.
    let silent = Err(Refusal::Unreachable.status());
    let mut results: Vec<_> = states
        .values()
        .flatten()
        .map(|&(at, place, state)| (at, place, state, silent))
        .collect();
    let mut writes = JoinSet::new();
    let latest = Instant::now() + shared.limits.device;
    for (accessory, states) in states {
        let (shared, by) = (Arc::clone(shared), by.clone());
        writes.spawn(async move {
            let mut done = Vec::new();
            let mut rest = states.as_slice();
            // What came together goes together. The same property twice is two writes.
            while !rest.is_empty() {
                let mut seen = Vec::new();
                let together = rest
                    .iter()
                    .take_while(|(.., state)| {
                        let new = !seen.contains(&state.property());
                        seen.push(state.property());
                        new
                    })
                    .count();
                let (group, later) = rest.split_at(together);
                rest = later;
                let states: Vec<_> = group.iter().map(|(.., state)| *state).collect();
                let now = Instant::now();
                let result = if !shared.access.knows(&by) {
                    Err(NOT_ALLOWED)
                } else if time.is_some_and(Time::is_up) {
                    Err(INVALID)
                } else if now > latest {
                    Err(Refusal::Busy.status())
                } else {
                    let write = shared.devices.write_together(accessory, &states);
                    timeout(shared.limits.device, write)
                        .await
                        .unwrap_or(Err(Refusal::TimedOut))
                        .map_err(Refusal::status)
                };
                done.extend(group.iter().map(|(index, ..)| (*index, result)));
            }
            done
        });
    }
    while let Some(done) = writes.join_next().await {
        for (index, answer) in done.unwrap_or_default() {
            if let Some((.., result)) = results.iter_mut().find(|(at, ..)| *at == index) {
                *result = answer;
            }
        }
    }
    results
}

fn prepare(session: &mut Session, body: &[u8], longest: Duration) -> Option<Response> {
    let PrepareRequest { pid, ttl } = serde_json::from_slice(body).ok()?;
    let time = Time::starts(Duration::from_millis(ttl).min(longest));
    session.prepared = Some(Prepared { pid, time });
    Some(Response::json("200 OK", &json!({ "status": 0 })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timed_write_runs_out_on_either_clock() {
        let time = Time::starts(Duration::from_secs(5));
        // Seconds later on the steady clock and on the wall clock.
        for (steady, wall, is_up) in [
            (0, 0, false),
            (5, 5, false),
            (6, 5, true),
            (1, 3600, true), // it slept
        ] {
            let later = Duration::from_secs;
            let now = (time.steady + later(steady), time.wall + later(wall));
            assert_eq!(time.is_up_at(now.0, now.1), is_up, "{steady} {wall}");
        }
        let set_back = time.wall - Duration::from_secs(1);
        assert!(time.is_up_at(time.steady, set_back));
    }
}
