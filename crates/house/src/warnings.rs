//! Short texts to a phone when something in the house needs a person, and a regular "still here" to
//! somebody outside, who says so when it stops.
//!
//! The texts go to a message service such as ntfy, and "still here" goes to a watcher such as
//! healthchecks.io. Nothing that they answer is read.
//!
//! No text says who is home, or lets anybody guess it: none about a door, about the bolt being locked
//! or unlocked, or about a warning that is over.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyper::header::{AUTHORIZATION, HeaderValue};
use hyper::{Method, Request};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use crate::apple::title;
use crate::hub::Hub;
use crate::outside::{Address, Failing, Outside, Problem, Trouble, bearer};
use crate::settings::{self, BadSettings};
use crate::{log, secrets};

/// After a warning was delivered, the same one about the same device waits at least this long.
const AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);

/// What a warning is about. The most urgent comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum What {
    /// A leak sensor is wet.
    Water,
    /// The bolt jammed, or auto-lock gave up. Or the door isn't known to be locked, for too long or
    /// although a person asked for it.
    Lock,
    /// Nobody has heard from a leak sensor for too long, so it wouldn't warn either.
    QuietSensor,
    /// A rule didn't get it to turn off.
    StillOn,
    /// Apple Home hasn't been able to reach the house for too long.
    NoAppleHome,
    /// It could, but no home hub got in for too long.
    NoHomeHub,
    /// The screen-time app hasn't heard from the house for too long.
    ScreenTime,
    /// A fan, a light or a plug hasn't been known for so many hours. Keep it the last one.
    Gone(u64),
}

impl What {
    /// What the phone shows. The lock's doesn't say whether the door is locked: whoever sees the
    /// phone, or runs a service on the way to it, has no business knowing.
    ///
    /// The one about screen time names no TV, because then somebody would be watching it.
    fn text(self, device: &str) -> String {
        let device = title(device);
        match self {
            Self::Water => format!("{device}: there is water."),
            Self::Lock => format!("{device} needs a look."),
            Self::QuietSensor => format!("{device} went quiet. It wouldn't notice water now."),
            Self::StillOn => format!("{device} may still be on. A rule couldn't turn it off."),
            Self::NoAppleHome => "Apple Home can't reach the house.".into(),
            Self::NoHomeHub => "Apple Home's hub doesn't reach the house.".into(),
            Self::ScreenTime => {
                "Screen time may be wrong. The app doesn't hear from the house.".into()
            }
            Self::Gone(hours) => format!("{device} hasn't answered for {}.", time(hours)),
        }
    }

    /// As ntfy counts: 5 rings through, 3 is ordinary.
    const fn priority(self) -> &'static str {
        match self {
            Self::Water => "5",
            Self::Lock => "4",
            Self::QuietSensor
            | Self::StillOn
            | Self::NoAppleHome
            | Self::NoHomeHub
            | Self::ScreenTime
            | Self::Gone(_) => "3",
        }
    }
}

/// 24 is "a day".
fn time(hours: u64) -> String {
    match (hours / 24, hours % 24) {
        (0, 1) => "an hour".into(),
        (1, 0) => "a day".into(),
        (days, 0) => format!("{days} days"),
        _ => format!("{hours} hours"),
    }
}

/// Something that the hub noticed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct News {
    pub what: What,
    pub device: Arc<str>,
    /// Not true any more. A text that didn't go out yet isn't sent then.
    pub over: bool,
}

/// The news that nobody has looked at yet, such as during a call.
///
/// It keeps only the newest about each device and thing that can be wrong with it. So there is never
/// much, and a device that changes all the time can't push out what is said about another.
#[derive(Default)]
pub(crate) struct Unread {
    /// Whether it is over.
    newest: Mutex<BTreeMap<(What, Arc<str>), bool>>,
    more: Notify,
}

impl Unread {
    /// Never waits for whoever reads it.
    pub fn tell(&self, news: News) {
        self.tell_all([news]);
    }

    /// Whoever reads gets all of it at once.
    pub fn tell_all(&self, news: impl IntoIterator<Item = News>) {
        let news = news.into_iter();
        let news = news.map(|News { what, device, over }| ((what, device), over));
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        newest.extend(news);
        self.more.notify_one();
    }

    /// All of it, the most urgent first.
    pub fn take(&self) -> Vec<News> {
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        let news = std::mem::take(&mut *newest).into_iter();
        news.map(|((what, device), over)| News { what, device, over })
            .collect()
    }
}

/// How often things happen.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    pub still_here: Duration,
    pub try_again: Duration,
    pub answer_within: Duration,
    /// When a warning can't be delivered for this long, "still here" stops too. Then the watcher
    /// outside is the one who speaks up.
    pub stuck_after: Duration,
}

pub(crate) const PACE: Pace = Pace {
    still_here: Duration::from_secs(5 * 60),
    try_again: Duration::from_secs(30),
    answer_within: Duration::from_secs(10),
    stuck_after: Duration::from_secs(15 * 60),
};

struct Waiting {
    what: What,
    device: Arc<str>,
    /// Not before this.
    due: Instant,
}

/// The texts that have to go out. Each stays until it is delivered or over, and there is at most one
/// for each device and thing that can be wrong with it.
struct Queue {
    stuck_after: Duration,
    waiting: Vec<Waiting>,
    sent: Vec<(What, Arc<str>, Instant)>,
    /// It isn't about one text: when each is over before it goes out, the way to the phone is broken
    /// all the same.
    failing: Failing,
}

impl Queue {
    const fn new(pace: Pace) -> Self {
        Self {
            stuck_after: pace.stuck_after,
            waiting: Vec::new(),
            sent: Vec::new(),
            failing: Failing::new(pace.stuck_after),
        }
    }

    fn take(&mut self, now: Instant, news: News) {
        let News { what, device, over } = news;
        let before = self.waiting.len();
        let same = |waiting: &Waiting| waiting.what == what && waiting.device == device;
        if over {
            self.waiting.retain(|waiting| !same(waiting));
            if self.waiting.len() < before {
                log(format_args!("warnings: {device}: over before it was sent"));
            }
        } else if !self.waiting.iter().any(same) {
            let mut sent = self.sent.iter();
            let last = sent.find(|(it, about, _)| *it == what && *about == device);
            let due = last.map_or(now, |(.., at)| now.max(*at + AGAIN_AFTER));
            self.waiting.push(Waiting { what, device, due });
        }
    }

    /// When there is something to send.
    fn next(&self) -> Option<Instant> {
        self.waiting.iter().map(|waiting| waiting.due).min()
    }

    /// What to send now, the most urgent first.
    fn due(&self, now: Instant) -> Vec<(What, Arc<str>)> {
        let due = self.waiting.iter().filter(|waiting| waiting.due <= now);
        let mut due: Vec<_> = due.map(|it| (it.what, Arc::clone(&it.device))).collect();
        due.sort_by_key(|(what, _)| *what);
        due
    }

    /// The texts to send now, each with the devices that it is about. All that are gone are in one.
    fn texts(&self, now: Instant) -> Vec<(What, String, Vec<Arc<str>>)> {
        let mut texts: Vec<(What, String, Vec<Arc<str>>)> = Vec::new();
        for (what, device) in self.due(now) {
            match (what, texts.last_mut()) {
                (What::Gone(hours), Some((What::Gone(_), text, devices))) => {
                    let first = devices.first().map_or_else(String::new, |it| title(it));
                    let (others, time) = (devices.len(), time(hours));
                    let word = if others == 1 { "other" } else { "others" };
                    *text = format!("{first} and {others} {word} haven't answered for {time}.");
                    devices.push(device);
                }
                _ => texts.push((what, what.text(&device), vec![device])),
            }
        }
        texts
    }

    fn sent(&mut self, now: Instant, what: What, device: &Arc<str>) {
        self.waiting
            .retain(|waiting| waiting.what != what || waiting.device != *device);
        self.sent
            .retain(|(it, about, _)| *it != what || about != device);
        self.sent.push((what, Arc::clone(device), now));
        self.failing.worked();
    }

    fn failed(&mut self, now: Instant) {
        self.failing.failed(now);
    }

    fn is_stuck(&self, now: Instant) -> bool {
        let too_long = |since| now.saturating_duration_since(since) >= self.stuck_after;
        self.failing.too_long(now)
            // One text can be refused while others get through.
            || self.waiting.iter().any(|waiting| too_long(waiting.due))
    }
}

/// Everything needed to reach the phone and the watcher.
pub struct Phone {
    outside: Outside,
    send_to: Address,
    key: HeaderValue,
    still_here: Address,
}

impl Phone {
    /// Reads the files with the key and the watcher's address.
    ///
    /// # Errors
    /// When one is missing or wrong.
    pub fn open(settings: &settings::Warnings) -> Result<Self, BadSettings> {
        Self::open_at(settings, PACE)
    }

    pub(crate) fn open_at(settings: &settings::Warnings, pace: Pace) -> Result<Self, BadSettings> {
        let read = |file: &std::path::Path| {
            let bad = |why: &str| BadSettings(format!("warnings: {}: {why}", file.display()));
            secrets::read_word(file)
                .map_err(|why| bad(&why))
                .map(|it| (it, bad(ADDRESS)))
        };
        let (key, not_a_key) = read(&settings.key_file)?;
        let key = bearer(&key).ok_or(not_a_key)?;
        let (still_here, not_an_address) = read(&settings.still_here_file)?;
        Ok(Self {
            outside: Outside::new(pace.answer_within)
                .ok_or_else(|| BadSettings("warnings: there is no TLS".into()))?,
            send_to: settings.send_to.clone(),
            key,
            still_here: Address::parse(&still_here).ok_or(not_an_address)?,
        })
    }

    async fn send(&self, text: String, priority: &str) -> Result<(), Problem> {
        let request = Request::builder()
            .method(Method::POST)
            .header(AUTHORIZATION, self.key.clone())
            .header("title", "House")
            .header("priority", priority);
        self.outside.call(&self.send_to, request, text).await
    }

    async fn say_still_here(&self) -> Result<(), Problem> {
        let request = Request::builder().method(Method::GET);
        self.outside
            .call(&self.still_here, request, String::new())
            .await
    }

    /// Sends one text and one "still here", to see that both arrive.
    ///
    /// # Errors
    /// Which of them didn't, and why.
    pub async fn test(&self) -> Result<(), String> {
        let text = "This is only a test.".to_owned();
        let sent = self.send(text, What::StillOn.priority()).await;
        sent.map_err(|problem| format!("the text to the phone: {problem}"))?;
        let heard = self.say_still_here().await;
        heard.map_err(|problem| format!("\"still here\" to the watcher: {problem}"))
    }
}

const ADDRESS: &str = "it should hold one address, such as https://watcher.example/made-up";

/// Runs as long as the house does.
pub(crate) async fn run(phone: Phone, unread: Arc<Unread>, hub: Hub, pace: Pace) {
    let mut queue = Queue::new(pace);
    let (mut phone_trouble, mut watcher_trouble) = (Trouble::default(), Trouble::default());
    let mut try_at = Instant::now();
    // Not at once: a service that starts again and again would sound healthy.
    let mut visit_at = Instant::now() + pace.still_here;
    loop {
        for news in unread.take() {
            queue.take(Instant::now(), news);
        }
        let send_at = queue.next().map(|due| due.max(try_at));
        tokio::select! {
            biased;
            () = sleep_until(visit_at) => {
                visit_at = Instant::now() + pace.still_here;
                if let Some(why) = not_well(&hub, &queue) {
                    log(format_args!("warnings: no \"still here\" to the watcher: {why}"));
                } else {
                    watcher_trouble.say("warnings: the watcher", phone.say_still_here().await);
                }
            }
            () = until(send_at) => {
                for (what, text, devices) in queue.texts(Instant::now()) {
                    let result = phone.send(text, what.priority()).await;
                    phone_trouble.say("warnings: the phone", result);
                    let Err(problem) = result else {
                        for device in devices {
                            log(format_args!("warnings: {device}: sent"));
                            queue.sent(Instant::now(), what, &device);
                        }
                        continue;
                    };
                    queue.failed(Instant::now());
                    try_at = Instant::now() + pace.try_again;
                    if problem.is_about_the_way() {
                        break;
                    }
                }
            }
            // The last one: when news comes all the time, the others still have their turn.
            () = unread.more.notified() => {}
        }
    }
}

/// Why somebody outside should notice that something is wrong.
fn not_well(hub: &Hub, queue: &Queue) -> Option<impl fmt::Display> {
    if !hub.is_ticking() {
        Some("the rules stand still")
    } else if hub.has_broken_driver() {
        Some("a driver broke")
    } else if queue.is_stuck(Instant::now()) {
        Some("a warning can't be delivered")
    } else {
        None
    }
}

pub(crate) async fn until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
