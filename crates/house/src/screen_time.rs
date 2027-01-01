//! Tells a screen-time app when a TV goes on or off. The app counts a child's minutes while a TV is on,
//! so an "off" that gets lost would cost them.
//!
//! The TVs are no devices of the house: no caller can see them, and nothing here goes to the hub.
//! Whatever learns the state of a TV hands it to a [`Tv`], and a task for each TV brings it to the app.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use hyper::{Method, Request};
use serde_json::json;
use tokio::sync::Notify;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, sleep_until};
use tv::{Keys, Place, Power, Why, cast};

#[cfg(not(test))]
use crate::log;
use crate::outside::{Address, Failing, Outside, Problem, Trouble, bearer};
use crate::secrets;
use crate::settings::{self, BadSettings, TvSource};
use crate::warnings::{News, Unread, What, until};
#[cfg(test)]
use tests::log;

/// How often a pretend TV looks into its file.
const LOOK: Duration = Duration::from_secs(1);

/// How often things happen.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    pub answer_within: Duration,
    /// Between two reports about one TV that arrived.
    pub rest: Duration,
    /// After the first try that failed. It doubles each time, up to `longest_pause`.
    pub first_pause: Duration,
    pub longest_pause: Duration,
    /// When somebody has to change something before it can work.
    pub refused_pause: Duration,
    /// A call that got no answer may still arrive, after a newer one. So this long after the newest
    /// arrived, it is said once more.
    pub once_more: Duration,
    /// A TV that nobody has known for this long counts as off, because the app would go on counting.
    pub silent_after: Duration,
    pub stuck_after: Duration,
}

pub(crate) const PACE: Pace = Pace {
    answer_within: Duration::from_secs(10),
    rest: Duration::from_secs(5),
    first_pause: Duration::from_secs(1),
    longest_pause: Duration::from_secs(30),
    refused_pause: Duration::from_secs(2 * 60),
    once_more: Duration::from_secs(60),
    silent_after: Duration::from_secs(60),
    stuck_after: Duration::from_secs(10 * 60),
};

/// Everything needed to reach the app.
pub(crate) struct App {
    outside: Outside,
    send_to: Address,
    key: HeaderValue,
    pace: Pace,
    /// One per TV, in settings order. Taken out before the app is shared.
    readers: Vec<Reader>,
}

impl App {
    /// Reads every key before anything starts. `house check` stops here.
    pub fn open(settings: &settings::ScreenTime, pace: Pace) -> Result<Self, BadSettings> {
        let file = settings.key_file.display();
        let bad = |why: &str| BadSettings(format!("screen_time: {file}: {why}"));
        let key = secrets::read_word(&settings.key_file).map_err(|why| bad(&why))?;
        Ok(Self {
            outside: Outside::new(pace.answer_within)
                .ok_or_else(|| BadSettings("screen_time: there is no TLS".into()))?,
            send_to: settings.send_to.clone(),
            key: bearer(&key).ok_or_else(|| bad("it can't be a key"))?,
            pace,
            readers: settings
                .tvs
                .iter()
                .map(Reader::open)
                .collect::<Result<_, _>>()?,
        })
    }

    async fn tell(&self, id: &str, on: bool) -> Result<(), Problem> {
        let request = Request::builder()
            .method(Method::POST)
            .header(AUTHORIZATION, self.key.clone())
            .header(CONTENT_TYPE, "application/json");
        let state = if on { "on" } else { "off" };
        let body = json!({ "entityId": id, "state": state }).to_string();
        self.outside.call(&self.send_to, request, body).await
    }
}

/// Starts all that the settings name. `unread` takes the warning, if there is a phone for it.
pub(crate) fn start(mut app: App, tvs: Vec<settings::Tv>, unread: Option<Arc<Unread>>) {
    let readers = std::mem::take(&mut app.readers);
    let app = Arc::new(app);
    let alarm = Arc::new(Alarm::new(unread));
    for (settings::Tv { name, id, .. }, reader) in tvs.into_iter().zip(readers) {
        let tv = Arc::new(Tv::new(name));
        tokio::spawn(reader.follow(Arc::clone(&tv)));
        tokio::spawn(run(Arc::clone(&app), id, tv, Arc::clone(&alarm)));
    }
}

enum Reader {
    Pretend(std::path::PathBuf),
    Apple(Place, Box<Keys>),
    Google(IpAddr),
    #[cfg(test)]
    LocalGoogle(u16),
}

enum Watch {
    Apple(tv::Watch),
    Google(cast::Watch),
}

impl Reader {
    fn open(tv: &settings::Tv) -> Result<Self, BadSettings> {
        Ok(match &tv.source {
            TvSource::Pretend(file) => Self::Pretend(file.clone()),
            TvSource::Google(ip) => Self::Google(*ip),
            TvSource::Apple { address, keys_file } => {
                let keys = secrets::read(keys_file, Keys::from_text).map_err(|why| {
                    let file = keys_file.display();
                    BadSettings(format!("screen_time: {}: {file}: {why}", tv.name))
                })?;
                Self::Apple(Place::of(*address), Box::new(keys))
            }
        })
    }

    async fn follow(self, tv: Arc<Tv>) {
        let pace = tv::Pace::default();
        let mut last = None;
        loop {
            let mut watch = match self {
                Self::Pretend(file) => return pretend(file, tv).await,
                Self::Apple(place, ref keys) => {
                    Watch::Apple(tv::Watch::start(place, keys.as_ref().clone(), pace))
                }
                Self::Google(ip) => Watch::Google(cast::Watch::start(ip, pace)),
                #[cfg(test)]
                Self::LocalGoogle(port) => Watch::Google(cast::Watch::local(port, pace)),
            };
            let first = match &watch {
                Watch::Apple(it) => it.now(),
                Watch::Google(it) => it.now(),
            };
            let mut next = Some(first);
            while let Some(report) = next {
                tv.report(report.power, &mut last);
                next = match &mut watch {
                    Watch::Apple(it) => it.changed().await,
                    Watch::Google(it) => it.changed().await,
                };
            }
            // The watch retries a lost connection itself. Only a broken reader ends here.
            tv.report(Power::Unknown(Why::Stopped), &mut last);
            sleep(Duration::from_mins(1)).await;
        }
    }
}

fn reason(why: Why) -> &'static str {
    match why {
        Why::Starting => "waiting for the first answer",
        Why::Unreachable => "can't reach the TV",
        Why::Silent => "the TV didn't answer",
        Why::Odd => "the TV's answer makes no sense",
        Why::Refused => "the TV refused to say",
        Why::AnotherTv => "another device is at this address, check the TV's address",
        Why::NotPaired => "the TV has forgotten us, pair it again",
        Why::Stopped => "the TV reader stopped, trying again in a minute",
    }
}

/// What still has to be said about one TV.
pub(crate) struct Tv {
    name: Arc<str>,
    said: Mutex<Said>,
    more: Notify,
}

struct Said {
    /// Whether it is on. `None`: not known.
    now: Option<bool>,
    /// When that began.
    since: Instant,
    waiting: Option<Report>,
    /// How many reports there were.
    count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Report {
    on: bool,
    number: u64,
}

impl Said {
    fn wait(&mut self, on: bool) {
        self.count += 1;
        let number = self.count;
        self.waiting = Some(Report { on, number });
    }
}

impl Tv {
    fn report(&self, power: Power, last: &mut Option<Why>) {
        let (on, why) = match power {
            Power::On => (Some(true), None),
            Power::Off => (Some(false), None),
            Power::Unknown(why) => (None, Some(why)),
        };
        self.is(on);
        if why != *last
            && let Some(why) = why
        {
            log(format_args!("screen_time: {}: {}", self.name, reason(why)));
        }
        *last = why;
    }

    pub fn new(name: Arc<str>) -> Self {
        Self {
            name,
            said: Mutex::new(Said {
                now: None,
                since: Instant::now(),
                waiting: None,
                count: 0,
            }),
            more: Notify::new(),
        }
    }

    /// Takes the state from whatever knows it: on, off, or `None` for not known. It never waits, and the
    /// same again changes nothing, so it can be called as often as somebody likes.
    pub fn is(&self, on: Option<bool>) {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        let before = std::mem::replace(&mut said.now, on);
        if before == on {
            return;
        }
        said.since = Instant::now();
        if before.is_none() || on.is_none() {
            let is = if on.is_some() { "is" } else { "isn't" };
            let more = if on.is_some() { "" } else { " any more" };
            log(format_args!(
                "screen_time: {}: the state {is} known{more}",
                self.name
            ));
        }
        match on {
            Some(on) => said.wait(on),
            // Nobody knows any more whether it is on, so no minutes start now. But an "off" was true. If
            // the app still has an "on", `silent` ends that.
            None => said.waiting = said.waiting.filter(|report| !report.on),
        }
        self.more.notify_one();
    }

    fn waiting(&self) -> Option<Report> {
        let said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        said.waiting
    }

    /// What came since then still waits.
    fn arrived(&self, report: Report) {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        said.waiting = said.waiting.filter(|waiting| *waiting != report);
    }

    /// When it has been unknown for so long that the app has to hear "off". `None`: it is known.
    fn silent_at(&self, after: Duration) -> Option<Instant> {
        let said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        said.now.is_none().then(|| said.since + after)
    }

    /// Says "off", if it is still unknown for so long.
    fn silent(&self, after: Duration) {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        if said.now.is_none() && said.waiting.is_none() && said.since.elapsed() >= after {
            said.wait(false);
        }
    }

    /// Says it again, if it is still the newest and still holds.
    fn once_more(&self, report: Report) {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        if said.count == report.number && (!report.on || said.now == Some(true)) {
            said.wait(report.on);
        }
    }
}

/// Brings the newest state of one TV to the app. One request at a time, so nothing overtakes.
async fn run(app: Arc<App>, id: String, tv: Arc<Tv>, alarm: Arc<Alarm>) {
    let pace = app.pace;
    let mut trouble = Trouble::default();
    let mut failing = Failing::new(pace.stuck_after);
    let mut pause = pace.first_pause;
    // A call that got no answer may still arrive. See `Pace::once_more`.
    let mut is_unsure = false;
    let mut again: Option<(Report, Instant)> = None;
    // "Off" was the last thing that arrived, and no "on" went out since that may have arrived too. After
    // a start nobody knows what the app heard before.
    let mut has_off = false;
    let mut not_before = Instant::now();
    loop {
        sleep_until(not_before).await;
        let Some(report) = tv.waiting() else {
            // Nothing is late any more, such as an "on" of a TV that nobody hears from now.
            alarm.set(&tv.name, false);
            let silent_at = tv.silent_at(pace.silent_after).filter(|_| !has_off);
            tokio::select! {
                () = tv.more.notified() => {}
                () = until(silent_at) => tv.silent(pace.silent_after),
                () = until(again.map(|(_, at)| at)) => {
                    if let Some((report, _)) = again.take() {
                        tv.once_more(report);
                    }
                }
            }
            continue;
        };
        let result = app.tell(&id, report.on).await;
        let now = Instant::now();
        trouble.say(format_args!("screen_time: {}", tv.name), result);
        let Err(problem) = result else {
            tv.arrived(report);
            has_off = !report.on;
            let late = is_unsure || again.is_some();
            again = late.then(|| (report, now + pace.once_more));
            is_unsure = false;
            failing.worked();
            alarm.set(&tv.name, false);
            pause = pace.first_pause;
            not_before = now + pace.rest;
            continue;
        };
        if problem == Problem::NoAnswer {
            is_unsure = true;
            has_off &= !report.on;
        }
        failing.failed(now);
        if failing.too_long(now) {
            alarm.set(&tv.name, true);
        }
        if problem.needs_a_person() {
            not_before = now + pace.refused_pause;
        } else {
            not_before = now + pause;
            pause = (pause * 2).min(pace.longest_pause);
        }
    }
}

/// One warning for all TVs together, and it doesn't say which.
struct Alarm {
    /// The TVs about which nothing has got through for too long.
    stuck: Mutex<BTreeSet<Arc<str>>>,
    unread: Option<Arc<Unread>>,
}

impl Alarm {
    const fn new(unread: Option<Arc<Unread>>) -> Self {
        Self {
            stuck: Mutex::new(BTreeSet::new()),
            unread,
        }
    }

    fn set(&self, tv: &Arc<str>, is_stuck: bool) {
        let mut stuck = self.stuck.lock().unwrap_or_else(PoisonError::into_inner);
        let before = stuck.is_empty();
        if is_stuck {
            stuck.insert(Arc::clone(tv));
        } else {
            stuck.remove(tv);
        }
        let over = stuck.is_empty();
        if over == before {
            return;
        }
        if over {
            log(format_args!("screen_time: the alert is over"));
        } else {
            log(format_args!(
                "ALERT screen_time: the app doesn't hear from the house, so its minutes may be wrong"
            ));
        }
        if let Some(unread) = &self.unread {
            unread.tell(News {
                what: What::ScreenTime,
                device: "screen-time".into(),
                over,
            });
        }
    }
}

/// A TV that somebody plays with: it is what its file says.
async fn pretend(file: std::path::PathBuf, tv: Arc<Tv>) {
    let file: Arc<Path> = file.into();
    loop {
        let from = Arc::clone(&file);
        // A slow disk mustn't hold up the house.
        let on = spawn_blocking(move || read(&from)).await;
        tv.is(on.ok().flatten());
        sleep(LOOK).await;
    }
}

/// Anything but `on` or `off` in it is not known.
fn read(file: &Path) -> Option<bool> {
    // Opening a pipe would wait for ever.
    if !fs::metadata(file).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let open = fs::File::open(file).ok()?;
    open.take(16).read_to_string(&mut text).ok()?;
    match text.trim() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
