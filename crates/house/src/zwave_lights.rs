//! Lights and plugs on Z-Wave, through the program `zwave-lights`. That runs beside Z-Wave JS UI, and
//! can use these and nothing else there.
//!
//! It calls us, and this is where we listen. rustls decides who gets in: only somebody with a certificate
//! from the root in our file, and only this program has one. Everything else happens in one task, so how
//! a light is comes before what became of an order.

use std::future::{pending, poll_fn};
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rules::{Level, Light, Setting, State};
use tokio::io::{WriteHalf, split};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::select;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::server::TlsStream;
use zwave_lights::keys;
use zwave_lights::words::{self, Came, FromHouse, FromLights, GONE_AFTER, HERE_EVERY, Kind};

use crate::asked::Asked;
use crate::hub::{Driver, Job, Link, Order, SendError};
use crate::log;
use crate::settings::{BadSettings, ZWaveLights};

/// So many may be on their way in at a time, and each has so long to show its certificate.
const CALLS: usize = 8;
const SHOWS_WITHIN: Duration = Duration::from_secs(5);
const TRY_AGAIN: Duration = Duration::from_secs(5);
/// Anybody on this network can call with wrong keys. The log says so this often at most.
const A_MINUTE: Duration = Duration::from_secs(60);
/// How often to look whether somebody waited for too long.
const TICK: Duration = Duration::from_millis(500);
/// A brightness alone mustn't turn on a light that somebody just turned off. What the light said longer
/// ago than this isn't good enough for that.
const FRESH: Duration = Duration::from_secs(10);

/// Our certificate and key, and whom we trust.
pub(crate) type Keys = ServerConfig;

/// Reads the file with them.
///
/// # Errors
/// When it isn't there, others may read it, or it isn't right.
pub(crate) fn read_keys(settings: &ZWaveLights) -> Result<Keys, BadSettings> {
    let file = settings.keys_file.display();
    keys::answer(&settings.keys_file).map_err(|why| BadSettings(format!("{file}: {why}")))
}

/// Runs these lights and plugs. It never returns.
pub(crate) async fn run(settings: ZWaveLights, keys: Keys, drivers: Vec<Driver>) {
    let (calls, mut called) = mpsc::channel(1);
    let mut lamps: Vec<_> = drivers.into_iter().map(Lamp::new).collect();
    let work = async {
        let mut talk: Option<Talk> = None;
        loop {
            let mut still = select! {
                // The one that is here stays, or two copies would throw each other out for ever. When it hangs, it
                // is gone in a moment, and a new one tries again.
                Some(stream) = called.recv() => {
                    let second = "a second one calls, and there may be only one";
                    let what = talk.as_ref().map_or("connected", |_| second);
                    log(format_args!("zwave-lights: {what}"));
                    talk.get_or_insert_with(|| Talk::new(stream));
                    Ok(())
                }
                (index, order) = next_order(&mut lamps) => match (&mut talk, lamps.get_mut(index)) {
                    (Some(talk), Some(lamp)) => talk.act(lamp, order).await,
                    _ => {
                        finish(order, Err(SendError::Offline));
                        Ok(())
                    }
                },
                word = next_word(&mut talk) => match (word, &mut talk) {
                    (Ok(word), Some(talk)) => talk.hear(&mut lamps, word).await,
                    (word, _) => word.map(drop),
                },
                () = sleep(TICK) => Ok(()),
            };
            if let (Ok(()), Some(talk)) = (&still, &mut talk) {
                still = talk.tick(&mut lamps).await;
            }
            if let Err(error) = still {
                log(format_args!("zwave-lights: gone: {}", error.kind()));
                talk = None;
                end(&mut lamps);
            }
        }
    };
    tokio::join!(listen(&settings, keys, calls), work);
}

/// Opens our port. With `only_on`, Linux drops what comes in anywhere else. This computer's address there
/// wouldn't be enough: Linux takes what is for it from every network. The settings refuse it on other systems.
fn open(settings: &ZWaveLights) -> io::Result<TcpListener> {
    let socket = match settings.listen {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_reuseaddr(true)?;
    #[cfg(target_os = "linux")]
    if let Some(interface) = &settings.only_on {
        socket.bind_device(Some(interface.as_bytes()))?;
    }
    socket.bind(settings.listen)?;
    socket.listen(128)
}

/// Lets in who has the right certificate.
async fn listen(settings: &ZWaveLights, keys: Keys, calls: mpsc::Sender<TlsStream<TcpStream>>) {
    let listener = loop {
        match open(settings) {
            Ok(listener) => break listener,
            Err(error) => log(format_args!("zwave-lights: {}: {error}", settings.listen)),
        }
        sleep(TRY_AGAIN).await;
    };
    let acceptor = TlsAcceptor::from(Arc::new(keys));
    let (mut coming, mut told) = (JoinSet::new(), None::<Instant>);
    loop {
        let stream = select! {
            Some(good) = coming.join_next() => {
                if !good.unwrap_or(true) && told.is_none_or(|it| it.elapsed() >= A_MINUTE) {
                    log(format_args!("zwave-lights: a call without the right keys"));
                    told = Some(Instant::now());
                }
                continue;
            }
            call = listener.accept(), if coming.len() < CALLS => call,
        };
        let Ok((stream, _)) = stream else {
            sleep(TRY_AGAIN).await;
            continue;
        };
        let (acceptor, calls) = (acceptor.clone(), calls.clone());
        coming.spawn(async move {
            let _ = stream.set_nodelay(true);
            let stream = timeout(SHOWS_WITHIN, acceptor.accept(stream)).await;
            let Ok(Ok(stream)) = stream else { return false };
            calls.send(stream).await.is_ok()
        });
    }
}

/// Tells whoever gave this order what came of it. An error only means that nobody waits any more.
fn finish(order: Order, came: Result<(), SendError>) {
    let _ = order.answer.send(came);
}

/// The next order, and for which lamp.
async fn next_order(lamps: &mut [Lamp]) -> (usize, Order) {
    poll_fn(|context| {
        for (index, lamp) in lamps.iter_mut().enumerate() {
            while let Poll::Ready(Some(Job::Set(job))) = lamp.jobs.poll_recv(context) {
                if let Some(order) = job.take(&lamp.link) {
                    return Poll::Ready((index, order));
                }
            }
        }
        Poll::Pending
    })
    .await
}

async fn next_word(talk: &mut Option<Talk>) -> io::Result<FromLights> {
    match talk {
        Some(talk) => (talk.words.recv().await).unwrap_or(Err(ErrorKind::BrokenPipe.into())),
        None => pending().await,
    }
}

/// Without a connection nothing is known, and nothing comes of an order.
fn end(lamps: &mut [Lamp]) {
    for lamp in lamps {
        lamp.is = None;
        lamp.report();
        lamp.give_up();
    }
}

/// A light or a plug.
struct Lamp {
    link: Link,
    jobs: mpsc::Receiver<Job>,
    kind: Kind,
    plug: bool,
    is: Option<words::State>,
    /// When the light itself said so.
    heard: Instant,
    asked: Asked,
    /// How bright it was when it was on the last time.
    last_on: Option<Level>,
    /// The newest order that isn't answered yet, and its number. `None`: it is a brightness alone, and waits
    /// for whether the light is still on.
    order: Option<(Option<u64>, Order)>,
}

/// What an order says about on and off, and about the brightness. A brightness alone never turns a light on.
const fn wanted(order: &Order) -> (Option<bool>, Option<Level>) {
    match order.setting {
        Setting::Plug { on } => (Some(on), None),
        Setting::Light { on, brightness } => (on, brightness),
        // The hub checked the kind.
        Setting::Fan { .. } => (None, None),
    }
}

impl Lamp {
    fn new(driver: Driver) -> Self {
        let plug = driver.kind == rules::Kind::Plug;
        let dimmer = driver.dimmable && !plug;
        Self {
            link: driver.link,
            jobs: driver.jobs,
            kind: if dimmer { Kind::Dimmer } else { Kind::Switch },
            plug,
            is: None,
            heard: Instant::now(),
            asked: Asked::default(),
            last_on: None,
            order: None,
        }
    }

    fn replace(&mut self, id: Option<u64>, order: Order) {
        if let Some((_, older)) = self.order.replace((id, order)) {
            finish(older, Err(SendError::Replaced));
        }
    }

    fn give_up(&mut self) {
        if let Some((id, order)) = self.order.take() {
            let left = id.is_some();
            finish(
                order,
                Err(if left {
                    SendError::NotConfirmed
                } else {
                    SendError::Offline
                }),
            );
        }
    }

    /// Tells the hub how it is.
    fn report(&mut self) {
        let Some(is) = self.is else {
            return self.link.lost();
        };
        let on = is != words::State::Off;
        if self.plug {
            return self.link.report(State::Plug(Some(on)));
        }
        let real = match (self.kind, is) {
            (Kind::Switch, _) => None,
            // As bright as it gets is 99 there, and 100 here.
            (_, words::State::Level(level)) => Level::new(level.get() + level.get() / 99),
            _ => Some(self.next_brightness()),
        };
        let brightness = real.map(|real| {
            let near = |level: Level| level.percent().abs_diff(real.percent()) <= 1;
            self.asked.shown(on, real, near)
        });
        if on {
            self.last_on = brightness;
        }
        self.link
            .report(State::Light(Some(Light { on, brightness })));
    }

    /// How bright a dimmer that is off comes on from here. It doesn't tell how bright it was, and an
    /// order has to say something. A light that wasn't on yet since we started comes on fully.
    fn next_brightness(&self) -> Level {
        const FULL: Level = Level::new(100).unwrap();
        self.asked.waiting().or(self.last_on).unwrap_or(FULL)
    }
}

/// One connection.
struct Talk {
    writer: WriteHalf<TlsStream<TcpStream>>,
    words: mpsc::Receiver<io::Result<FromLights>>,
    /// Stops when this is dropped.
    _reader: JoinSet<()>,
    heard: Instant,
    said: Option<Instant>,
    /// What the program's clock said, and when we heard that.
    clock: Option<(u64, Instant)>,
    last_id: u64,
}

impl Talk {
    fn new(stream: TlsStream<TcpStream>) -> Self {
        let (mut from, writer) = split(stream);
        let (heard, words) = mpsc::channel(16);
        let mut reader = JoinSet::new();
        reader.spawn(async move {
            loop {
                let word = words::read(&mut from).await;
                let over = word.is_err();
                if heard.send(word).await.is_err() || over {
                    return;
                }
            }
        });
        Self {
            writer,
            words,
            _reader: reader,
            heard: Instant::now(),
            said: None,
            clock: None,
            last_id: 0,
        }
    }

    async fn say(&mut self, word: &FromHouse) -> io::Result<()> {
        let said = timeout(SHOWS_WITHIN, words::write(&mut self.writer, word)).await;
        said.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
    }

    /// Does what somebody wants, once. An error is only about the connection.
    async fn act(&mut self, lamp: &mut Lamp, order: Order) -> io::Result<()> {
        // By the program's own clock. What it said took a moment to get here, so this is a little too
        // early, and never too late.
        let by = order.times.leave_by;
        let leave_by = self.clock.filter(|_| Instant::now() < by);
        let leave_by = leave_by.and_then(|(clock, heard)| {
            clock.checked_add(u64::try_from((by - heard).as_millis()).ok()?)
        });
        let (Some(is), Some(leave_by)) = (lamp.is, leave_by) else {
            finish(order, Err(SendError::Offline));
            return Ok(());
        };
        let light = lamp.link.name().to_owned();
        let (on, brightness) = wanted(&order);
        // An order that is on its way says more than what the light said before it.
        let ordered = lamp.order.as_ref().and_then(|(_, it)| wanted(it).0);
        if on.is_none() && ordered.is_none() && lamp.heard.elapsed() >= FRESH {
            lamp.replace(None, order);
            return self.say(&FromHouse::Ask { light }).await;
        }
        let on_then = on.or(ordered).unwrap_or(is != words::State::Off);
        let to = match (on_then, lamp.kind) {
            // On Z-Wave every level turns a light on. So this one is kept for when it is on.
            (false, _) if on.is_none() => {
                lamp.asked.wait(brightness);
                lamp.report();
                finish(order, Ok(()));
                return Ok(());
            }
            (false, _) => words::State::Off,
            (true, Kind::Switch) => words::State::On,
            (true, Kind::Dimmer) => {
                let level = brightness.unwrap_or_else(|| lamp.next_brightness());
                words::State::Level(words::Level::near(level.percent()))
            }
        };
        self.last_id += 1;
        let id = self.last_id;
        lamp.replace(Some(id), order);
        let set = FromHouse::Set {
            id,
            light,
            to,
            leave_by,
        };
        self.say(&set).await
    }

    async fn hear(&mut self, lamps: &mut [Lamp], word: FromLights) -> io::Result<()> {
        self.heard = Instant::now();
        match word {
            FromLights::Here { clock } => {
                self.clock = Some((clock, self.heard));
                // It hears them when they speak, and asks them often enough. So what it said last is still
                // true.
                for lamp in lamps.iter_mut().filter(|lamp| lamp.is.is_some()) {
                    lamp.report();
                }
            }
            FromLights::Light { light, kind, state } => {
                let mut all = lamps.iter_mut();
                let Some(lamp) = all.find(|it| it.link.name() == light && it.kind == kind) else {
                    log(format_args!(
                        "zwave-lights: a light that our settings don't have"
                    ));
                    return Ok(());
                };
                lamp.is = state;
                lamp.heard = self.heard;
                lamp.report();
                if let Some((_, order)) = lamp.order.take_if(|(id, _)| id.is_none()) {
                    return self.act(lamp, order).await;
                }
            }
            FromLights::Order { id, came } => {
                for lamp in lamps {
                    let Some((_, order)) = lamp.order.take_if(|(it, _)| *it == Some(id)) else {
                        continue;
                    };
                    if let ((on, Some(level)), Came::Done) = (wanted(&order), came) {
                        match on {
                            Some(false) => lamp.asked.wait(Some(level)),
                            _ => lamp.asked.done(level),
                        }
                        lamp.report();
                    }
                    let came = match came {
                        Came::Done => Ok(()),
                        Came::NotSent => Err(SendError::Offline),
                        Came::Replaced => Err(SendError::Replaced),
                        Came::Refused => Err(SendError::Failed),
                        Came::NotConfirmed => Err(SendError::NotConfirmed),
                    };
                    finish(order, came);
                }
            }
        }
        Ok(())
    }

    /// Ends what waited for too long, and says that we are here.
    async fn tick(&mut self, lamps: &mut [Lamp]) -> io::Result<()> {
        let now = Instant::now();
        if now > self.heard + GONE_AFTER {
            return Err(ErrorKind::TimedOut.into());
        }
        for lamp in lamps {
            if (lamp.order.as_ref()).is_some_and(|(_, it)| it.times.until <= now) {
                lamp.give_up();
            }
        }
        if self.said.is_none_or(|said| now >= said + HERE_EVERY) {
            self.said = Some(now);
            self.say(&FromHouse::Here).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
