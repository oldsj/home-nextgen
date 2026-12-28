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
use crate::outside::{Address, Outside, Problem};
use crate::settings::{self, BadSettings};
use crate::{log, secrets};

/// After a warning was delivered, the same one about the same device waits at least this long.
const AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
/// The same trouble, in the log.
const SAY_AGAIN: Duration = Duration::from_secs(60 * 60);

/// What a warning is about. The most urgent comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum What {
    /// A leak sensor is wet.
    Water,
    /// The bolt jammed, or auto-lock gave up.
    Lock,
    /// Nobody has heard from a leak sensor for too long, so it wouldn't warn either.
    QuietSensor,
    /// A rule at a set time didn't get it to turn off.
    StillOn,
}

impl What {
    /// What the phone shows. The lock's doesn't say whether the door is locked: whoever sees the
    /// phone, or runs a service on the way to it, has no business knowing.
    fn text(self, device: &str) -> String {
        let device = title(device);
        match self {
            Self::Water => format!("{device}: there is water."),
            Self::Lock => format!("{device} needs a look."),
            Self::QuietSensor => format!("{device} went quiet. It wouldn't notice water now."),
            Self::StillOn => format!("{device} may still be on. A rule couldn't turn it off."),
        }
    }

    /// As ntfy counts: 5 rings through, 3 is ordinary.
    const fn priority(self) -> &'static str {
        match self {
            Self::Water => "5",
            Self::Lock => "4",
            Self::QuietSensor | Self::StillOn => "3",
        }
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
        let News { what, device, over } = news;
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        newest.insert((what, device), over);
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
    /// The first and the last time that sending failed, since it worked. It isn't about one text: when
    /// each is over before it goes out, the way to the phone is broken all the same.
    failing: Option<(Instant, Instant)>,
}

impl Queue {
    const fn new(pace: Pace) -> Self {
        Self {
            stuck_after: pace.stuck_after,
            waiting: Vec::new(),
            sent: Vec::new(),
            failing: None,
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

    fn sent(&mut self, now: Instant, what: What, device: &Arc<str>) {
        self.waiting
            .retain(|waiting| waiting.what != what || waiting.device != *device);
        self.sent
            .retain(|(it, about, _)| *it != what || about != device);
        self.sent.push((what, Arc::clone(device), now));
        self.failing = None;
    }

    /// The way to the phone still doesn't work, as far as anybody tried.
    fn failing(&self, now: Instant) -> Option<(Instant, Instant)> {
        self.failing
            .filter(|(_, last)| now.saturating_duration_since(*last) < self.stuck_after)
    }

    fn failed(&mut self, now: Instant) {
        let since = self.failing(now).map_or(now, |(since, _)| since);
        self.failing = Some((since, now));
    }

    fn is_stuck(&self, now: Instant) -> bool {
        let too_long = |since| now.saturating_duration_since(since) >= self.stuck_after;
        self.failing(now).is_some_and(|(since, _)| too_long(since))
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
            secrets::read(file)
                .map_err(|why| bad(&why))
                .map(|it| (it, bad(ADDRESS)))
        };
        let (key, not_a_key) = read(&settings.key_file)?;
        let mut key = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| not_a_key)?;
        key.set_sensitive(true);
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

/// Says the same trouble once an hour, not every time.
#[derive(Default)]
struct Trouble(Option<(Problem, Instant)>);

impl Trouble {
    fn say(&mut self, who: &str, result: Result<(), Problem>) {
        let Err(problem) = result else {
            if self.0.take().is_some() {
                log(format_args!("warnings: {who}: it works again"));
            }
            return;
        };
        let known = |(said, at): &(Problem, Instant)| *said == problem && at.elapsed() < SAY_AGAIN;
        if !self.0.as_ref().is_some_and(known) {
            log(format_args!("warnings: {who}: {problem}"));
            self.0 = Some((problem, Instant::now()));
        }
    }
}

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
                    watcher_trouble.say("the watcher", phone.say_still_here().await);
                }
            }
            () = until(send_at) => {
                for (what, device) in queue.due(Instant::now()) {
                    let result = phone.send(what.text(&device), what.priority()).await;
                    phone_trouble.say("the phone", result);
                    let Err(problem) = result else {
                        log(format_args!("warnings: {device}: sent"));
                        queue.sent(Instant::now(), what, &device);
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
    } else if queue.is_stuck(Instant::now()) {
        Some("a warning can't be delivered")
    } else {
        None
    }
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
