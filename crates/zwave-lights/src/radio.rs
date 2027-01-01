//! Talks with the radio program: when to say something, and what to do with what comes back. What may be said is in
//! [`crate::guard`].

use std::cell::Cell;
use std::time::{Duration, Instant};

use tokio::time::{sleep, timeout};
use zeroize::Zeroizing;

use crate::Shared;
use crate::guard::{Command, Ear, Gate, Radio, SCHEMA};
use crate::heard::{Message, Outcome, Thing};
use crate::line::{Line, Problem};
use crate::socket::{self, Heard};

/// The first answer, with everything about every device. That can be 80 KB for each of them, so this is enough
/// for about 100.
const MAX_FIRST: usize = 8 * 1024 * 1024;
/// Everything else. The longest is all about one device.
const MAX: usize = 1024 * 1024;
const CONNECT_WITHIN: Duration = Duration::from_secs(5);
const START_WITHIN: Duration = Duration::from_secs(60);
/// How often to ask whether the radio program is awake, and how long it may take to say so. It is asked
/// right before each command, too, so that none lies there for later when it hangs.
const PING_EVERY: Duration = Duration::from_secs(2);
const HANGS_AFTER: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(50);

/// Stays connected. It never returns. Whoever drops it has to close the gate.
pub async fn run(shared: &Shared, gate: &mut Gate, radio: &Radio) {
    let line = Line::new("the radio program");
    loop {
        let why = connection(shared, gate, radio, &line).await.err();
        gate.close();
        shared.lights.borrow_mut().radio_gone();
        shared.for_house.notify_one();
        line.ended(why.unwrap_or(Problem::Gone)).await;
    }
}

/// One connection, until it ends.
async fn connection(
    shared: &Shared,
    gate: &mut Gate,
    radio: &Radio,
    line: &Line,
) -> Result<(), Problem> {
    let reader = timeout(CONNECT_WITHIN, gate.open(radio)).await;
    let mut reader = reader.map_err(|_| Problem::Silent)??;
    let start = timeout(START_WITHIN, start(shared, gate, &mut reader)).await;
    start.map_err(|_| Problem::Silent)??;
    line.connected();
    let pong = Cell::new(0);
    tokio::select! {
        why = listen(shared, &mut reader, &pong) => why,
        why = speak(shared, gate, &pong) => why,
    }
}

/// Says who we are, and hears what there is.
async fn start(shared: &Shared, gate: &mut Gate, reader: &mut Ear) -> Result<(), Problem> {
    let text = next(reader, MAX).await?;
    let version = parse(&text)?;
    let speaks = match (version.min_schema_version, version.max_schema_version) {
        (Thing::Number(min), Thing::Number(max)) => (min..=max).contains(&SCHEMA),
        _ => false,
    };
    if version.r#type != Thing::Word("version") || !speaks {
        return Err(Problem::OtherLanguage);
    }
    answer(shared, gate, reader, Command::INITIALIZE, |_| {}).await?;
    let listen = Command::START_LISTENING;
    answer(shared, gate, reader, listen, |outcome| {
        let world = outcome.state.unwrap_or_default();
        shared.lights.borrow_mut().start(&world, Instant::now());
    })
    .await?;
    shared.for_house.notify_one();
    Ok(())
}

/// Says one of the two commands that come first, and waits for its answer.
async fn answer(
    shared: &Shared,
    gate: &mut Gate,
    reader: &mut Ear,
    command: Command,
    take: impl FnOnce(Outcome),
) -> Result<(), Problem> {
    let id = shared.lights.borrow_mut().new_id();
    gate.say(id, command).await?;
    loop {
        let text = next(reader, MAX_FIRST).await?;
        let message = parse(&text)?;
        if message.message_id.and_then(|it| it.parse().ok()) != Some(id) {
            continue;
        }
        if message.success != Thing::Bool(true) {
            return Err(Problem::OtherLanguage);
        }
        take(message.result);
        return Ok(());
    }
}

/// The next text.
async fn next(reader: &mut Ear, max: usize) -> Result<Zeroizing<Vec<u8>>, Problem> {
    loop {
        if let Heard::Text(text) = socket::next(reader, max).await? {
            return Ok(text);
        }
    }
}

/// An error never quotes what there was.
fn parse(text: &[u8]) -> Result<Message<'_>, Problem> {
    serde_json::from_slice(text).map_err(|_| Problem::Odd)
}

async fn listen(shared: &Shared, reader: &mut Ear, pong: &Cell<u32>) -> Result<(), Problem> {
    loop {
        match socket::next(reader, MAX).await? {
            Heard::Pong(number) => pong.set(number),
            Heard::Text(text) => {
                let (message, now) = (parse(&text)?, Instant::now());
                shared.lights.borrow_mut().heard(&message, now)?;
                shared.for_house.notify_one();
            }
        }
        shared.for_radio.notify_one();
    }
}

async fn speak(shared: &Shared, gate: &mut Gate, pong: &Cell<u32>) -> Result<(), Problem> {
    let mut ping = 0;
    // Since when a ping is out.
    let mut out = None;
    let mut last = Instant::now();
    loop {
        let now = Instant::now();
        shared.lights.borrow_mut().tick(now)?;
        shared.for_house.notify_one();
        let spare = gate.has_spare(now);
        let ready = gate.is_free(now) && shared.lights.borrow().ready(now, spare);
        match out {
            Some(since) if pong.get() != ping => {
                if now.duration_since(since) > HANGS_AFTER {
                    return Err(Problem::Silent);
                }
            }
            Some(_) => {
                out = None;
                // It is awake, right now.
                let next = ready.then(|| shared.lights.borrow_mut().next(now, spare));
                if let Some((id, command)) = next.flatten() {
                    gate.say(id, command).await?;
                    shared.for_house.notify_one();
                }
            }
            None if ready || now.duration_since(last) >= PING_EVERY => {
                ping += 1;
                gate.ping(ping).await?;
                (out, last) = (Some(now), now);
            }
            None => {}
        }
        tokio::select! {
            () = shared.for_radio.notified() => {}
            () = sleep(TICK) => {}
        }
    }
}
