//! Follows one TV for as long as somebody wants to know.

use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    select,
    sync::watch::{self, Receiver, Sender},
    task::JoinHandle,
    time::{sleep, sleep_until, timeout},
};

use crate::{
    Error, dns,
    keys::Keys,
    session::{Heard, Session},
};

/// Whether somebody can watch something on it.
///
/// **On** is everything but asleep, the screen saver too. The picture is still there, one press goes on with the
/// film, and an Apple TV with a screen saver falls asleep by itself later.
///
/// **Off** is only what the TV itself says: "asleep". It isn't about the screen that the Apple TV is connected to.
/// Somebody can switch that off, or to another input, and leave the Apple TV awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    On,
    Off,
    /// Neither of them, and nobody should act as if it were.
    Unknown(Why),
}

/// Why it isn't known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Nobody has asked yet.
    Starting,
    /// It can't be reached, or the connection ended.
    Unreachable,
    /// There is a connection, but no answer.
    Silent,
    /// It said something that makes no sense, or that is new to us.
    Odd,
    /// It doesn't want to say.
    Refused,
    /// Another device is at this address. It needs somebody to look.
    AnotherTv,
    /// The TV has forgotten us. Somebody has to pair again.
    NotPaired,
    /// Nobody watches any more, because of a mistake in this program. Only a new [`Watch`] helps.
    Stopped,
}

/// How the TV is, and since when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub power: Power,
    /// For on and off: when we first said so. After a gap, that can be long after it happened.
    ///
    /// For unknown: when the TV last said how it was, or when we began to watch if it never did. So between that and the
    /// next report, anything can have happened.
    pub since: Instant,
}

/// Where a TV is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// It is asked for its port before every connection, with one DNS question to this address and to nobody else.
    Ask(SocketAddr),
    /// It is always at this port, as a pretend TV is.
    Port(SocketAddr),
}

impl Place {
    /// A TV at its address, which the router has to keep for it.
    #[must_use]
    pub fn of(address: IpAddr) -> Self {
        Self::Ask((address, 5353).into())
    }

    pub(crate) async fn connect(self, within: Duration) -> Result<TcpStream, Error> {
        let address = match self {
            Self::Port(address) => address,
            Self::Ask(mut address) => {
                let port = dns::ask(address, within).await;
                address.set_port(port.ok_or(Error::Unreachable)?);
                address
            }
        };
        match timeout(within, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => Ok(stream),
            _ => Err(Error::Unreachable),
        }
    }
}

/// How often we ask and try. The usual is [`Pace::default`].
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// How long any answer may take.
    pub answer: Duration,
    /// While the TV is on. It says by itself when it falls asleep, but not always.
    pub ask_when_on: Duration,
    /// While it sleeps.
    pub ask_when_off: Duration,
    /// How long after its news we ask, to be sure. If the answer is another one, we ask twice more, after two and then
    /// four times as long.
    pub settle: Duration,
    /// The first pause before connecting again. Each one is twice as long as the last.
    pub first_pause: Duration,
    /// They don't get longer than this.
    pub longest_pause: Duration,
    /// A connection that lasted this long was a good one, so the pauses start again from the first. So this is also how
    /// often a TV that always hangs up gets a new connection soon after the last.
    pub steady: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            answer: Duration::from_secs(5),
            ask_when_on: Duration::from_secs(30),
            ask_when_off: Duration::from_mins(5),
            settle: Duration::from_secs(1),
            first_pause: Duration::from_secs(5),
            longest_pause: Duration::from_mins(5),
            steady: Duration::from_mins(30),
        }
    }
}

impl Pace {
    pub(crate) fn ask_after(&self, power: Power) -> Duration {
        match power {
            Power::Off => self.ask_when_off,
            Power::On | Power::Unknown(_) => self.ask_when_on,
        }
    }

    /// The next pause, after one of `last` and a connection of `lasted`. A sleeping TV may take a connection and end it
    /// soon, again and again, so only a long one counts as a good one.
    pub(crate) fn pause(&self, last: Option<Duration>, lasted: Duration) -> Duration {
        match last {
            Some(last) if lasted < self.steady => last.saturating_mul(2).min(self.longest_pause),
            _ => self.first_pause,
        }
    }
}

/// Watches one TV until it is dropped.
pub struct Watch {
    reports: Receiver<Report>,
    task: JoinHandle<()>,
}

impl Watch {
    /// Must be called in a tokio runtime.
    #[must_use]
    pub fn start(place: Place, keys: Keys, pace: Pace) -> Self {
        Self::spawn(move |known| run(place, keys, pace, known))
    }

    pub(crate) fn spawn<F: Future<Output = ()> + Send + 'static>(
        run: impl FnOnce(Known) -> F,
    ) -> Self {
        let now = Instant::now();
        let (sender, reports) = watch::channel(Report {
            power: Power::Unknown(Why::Starting),
            since: now,
        });
        let known = Known { sender, last: now };
        let task = tokio::spawn(run(known));
        Self { reports, task }
    }

    /// How the TV is now, as far as we know.
    #[must_use]
    pub fn now(&self) -> Report {
        *self.reports.borrow()
    }

    /// Waits until there is something new. When two things happen quickly, only the later one may come.
    ///
    /// `None` when nothing new can ever come, which doesn't happen unless this program has a mistake. The report before
    /// that was [`Why::Stopped`].
    pub async fn changed(&mut self) -> Option<Report> {
        self.reports.changed().await.ok()?;
        Some(*self.reports.borrow_and_update())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) struct Known {
    sender: Sender<Report>,
    /// When the TV last said how it is.
    last: Instant,
}

impl Known {
    pub(crate) fn set(&mut self, power: Power) {
        let since = match power {
            Power::Unknown(_) => self.last,
            Power::On | Power::Off => {
                self.last = Instant::now();
                self.last
            }
        };
        self.sender.send_if_modified(|report| {
            let new = report.power != power;
            if new {
                *report = Report { power, since };
            }
            new
        });
    }
}

/// However the watching ends, by a panic too: the last word must not stay as if somebody still asked.
impl Drop for Known {
    fn drop(&mut self) {
        self.set(Power::Unknown(Why::Stopped));
    }
}

async fn run(place: Place, keys: Keys, pace: Pace, mut known: Known) {
    let mut pause = None;
    loop {
        let began = Instant::now();
        let why = match connect(place, &keys, &pace).await {
            Ok(session) => follow(session, &pace, &mut known).await,
            Err(why) => why,
        };
        known.set(Power::Unknown(why));
        let next = pace.pause(pause, began.elapsed());
        pause = Some(next);
        sleep(next).await;
    }
}

async fn connect(place: Place, keys: &Keys, pace: &Pace) -> Result<Session<TcpStream>, Why> {
    let stream = place
        .connect(pace.answer)
        .await
        .map_err(|_| Why::Unreachable)?;
    Session::open(stream, keys, pace.answer).await
}

struct Question {
    number: u64,
    /// When we stop waiting for the answer.
    until: tokio::time::Instant,
    /// The TV has changed since we asked, so the answer may be from before.
    old: bool,
}

/// What the TV said by itself, until an answer agrees or it says something else by itself.
struct News {
    power: Power,
    /// How many answers said something else, up to [`ENOUGH`]. The same news once more doesn't change that.
    against: u32,
}

/// So many answers count more than the news.
const ENOUGH: u32 = 3;

/// This long from now. A time that is too far away for the clock would be a panic, so it is in a year at the latest.
pub(crate) fn after(wait: Duration) -> tokio::time::Instant {
    const LONGEST: Duration = Duration::from_hours(365 * 24);
    let now = tokio::time::Instant::now();
    now.checked_add(wait.min(LONGEST)).unwrap_or(now)
}

/// Stays with a connection until it ends, and says why it did.
///
/// What the TV says by itself counts at once. But it doesn't always say something, and a connection can die without
/// anybody noticing. So we also ask, again and again, and without an answer nothing is known any more.
///
/// **When an answer contradicts the news,** the news counts at first. It tells of a change, and the answer may lag behind.
/// We ask again soon, and the third answer that says something else counts more, because by then it is more likely that the
/// news was wrong. Neither mistake is harmless for somebody who counts a child's minutes: with a wrong "on" they run on,
/// and with a wrong "off" they stop while the child watches. So we don't prefer one of them. What helps is that a
/// mistake lasts about half a minute at most, and not until the next question in 5 minutes. "Not known" in between would
/// only make a gap out of every TV that is a little slow.
///
/// When the same news comes again after that, it is only a reason to ask. And news that we don't understand counts less
/// than the first clear answer.
async fn follow<S: AsyncRead + AsyncWrite + Unpin>(
    mut session: Session<S>,
    pace: &Pace,
    known: &mut Known,
) -> Why {
    let mut open: Option<Question> = None;
    let mut news: Option<News> = None;
    let mut due = tokio::time::Instant::now();
    loop {
        let wake = open.as_ref().map_or(due, |question| question.until);
        select! {
            heard = session.hear() => match heard {
                Err(why) => return why,
                Ok(Heard::Nothing) => {}
                Ok(Heard::News(power)) => {
                    let against = match &news {
                        Some(last) if last.power == power => last.against,
                        _ => {
                            if let Some(question) = &mut open {
                                question.old = true;
                            }
                            0
                        }
                    };
                    if against < ENOUGH {
                        known.set(power);
                    }
                    news = Some(News { power, against });
                    due = due.min(after(pace.settle.saturating_mul(1 << against)));
                }
                Ok(Heard::Answer(number, power)) => {
                    let Some(question) = open.take_if(|question| question.number == number) else {
                        continue;
                    };
                    let Some(power) = power else {
                        return Why::Refused;
                    };
                    if question.old {
                        continue;
                    }
                    let mut wait = pace.ask_after(power);
                    if news.as_ref().is_some_and(|news| news.power == power) {
                        news = None;
                    }
                    if let Some(news) = &mut news
                        && news.against < ENOUGH
                    {
                        news.against = match news.power {
                            Power::Unknown(_) => ENOUGH,
                            Power::On | Power::Off => news.against + 1,
                        };
                        if news.against < ENOUGH {
                            due = after(pace.settle.saturating_mul(1 << news.against));
                            continue;
                        }
                        // One of the two is wrong, and it may still be this one. So not for long, even for "off".
                        wait = wait.min(pace.ask_when_on);
                    }
                    known.set(power);
                    due = after(wait);
                }
            },
            () = sleep_until(wake) => {
                if open.is_some() {
                    return Why::Silent;
                }
                let until = after(pace.answer);
                match session.ask().await {
                    Ok(number) => open = Some(Question { number, until, old: false }),
                    Err(why) => return why,
                }
                // Until the answer says otherwise. News in between makes it sooner.
                due = after(pace.answer.saturating_add(pace.ask_when_on));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::DuplexStream;
    use zeroize::Zeroizing;

    use super::*;
    use crate::{
        frames::{End, Link, MESSAGE},
        opack::{Value, decode, encode, map},
    };

    const ASLEEP: u64 = 1;
    const AWAKE: u64 = 3;
    /// There is no such number yet.
    const NEW: u64 = 9;

    /// The TV's end of a connection, where a test writes every word itself.
    struct Tv(Link<DuplexStream>);

    impl Tv {
        /// The number of the next question.
        async fn asked(&mut self) -> u64 {
            let wait = timeout(Duration::from_secs(5), self.0.receive());
            let (_, message) = wait.await.expect("nobody asks").unwrap();
            let message = decode(&message).unwrap();
            assert_eq!(message.text("_i"), Some("FetchAttentionState"));
            message.int("_x").unwrap()
        }

        async fn say(&mut self, name: &str, number: u64, kind: u64, state: u64) {
            let message = map([
                ("_i", Value::Text(name)),
                ("_x", Value::Int(number)),
                ("_t", Value::Int(kind)),
                ("_c", map([("state", Value::Int(state))])),
            ]);
            self.0.send(MESSAGE, &encode(&message)).await.unwrap();
        }

        async fn news(&mut self, state: u64) {
            self.say("TVSystemStatus", 1, 1, state).await;
        }

        async fn answer(&mut self, number: u64, state: u64) {
            self.say("", number, 3, state).await;
        }
    }

    fn known(power: Power) -> (Known, Receiver<Report>) {
        let last = Instant::now();
        let (sender, reports) = watch::channel(Report { power, since: last });
        (Known { sender, last }, reports)
    }

    /// The reason is why the connection ended.
    fn follows(pace: Pace) -> (Tv, JoinHandle<(Why, Known)>, Receiver<Report>) {
        let (ours, theirs) = tokio::io::duplex(4096);
        let mut tv = Link::new(theirs);
        let secret = Zeroizing::new([7; 32]);
        tv.encrypt(&secret, End::Tv).unwrap();
        let session = Session::with(ours, &secret, Duration::from_secs(5));
        let (mut known, reports) = known(Power::Unknown(Why::Starting));
        let task = tokio::spawn(async move {
            let why = follow(session, &pace, &mut known).await;
            (why, known)
        });
        (Tv(tv), task, reports)
    }

    /// The TV falls asleep just after it said "awake", and the older word comes later.
    #[tokio::test]
    async fn an_answer_from_before_the_news_doesnt_count() {
        let (mut tv, task, reports) = follows(Pace {
            settle: Duration::from_millis(10),
            ..Pace::default()
        });
        let number = tv.asked().await;
        tv.news(ASLEEP).await;
        tv.answer(number, AWAKE).await;
        // Three answers against the news would count more. These are only two, so it asks once more.
        for _ in 0..2 {
            let number = tv.asked().await;
            tv.answer(number, AWAKE).await;
        }
        let number = tv.asked().await;
        assert_eq!(reports.borrow().power, Power::Off);
        // Somebody else's answer isn't the third, and after the right one there is nothing more to ask.
        tv.answer(number + 7, AWAKE).await;
        tv.answer(number, ASLEEP).await;
        let more = timeout(Duration::from_millis(200), tv.0.receive()).await;
        assert!(more.is_err());
        drop(tv);
        let (why, _known) = task.await.unwrap();
        assert_eq!(why, Why::Unreachable);
        assert_eq!(reports.borrow().power, Power::Off);
    }

    /// The TV wakes up, and its answers are slow to follow. Or they are right, and the news was wrong.
    #[tokio::test]
    async fn when_the_answer_contradicts_the_news_it_asks_again_soon() {
        // A usual question comes half a second after the last one, or in an hour. The quick ones come in 40 milliseconds.
        let pace = Pace {
            settle: Duration::from_millis(10),
            ask_when_on: Duration::from_millis(500),
            ask_when_off: Duration::from_hours(1),
            ..Pace::default()
        };
        let quick = Duration::from_millis(400);
        for wrong_answers in [1, 2, 3] {
            let (mut tv, _task, reports) = follows(pace);
            let number = tv.asked().await;
            tv.answer(number, ASLEEP).await;
            tv.news(AWAKE).await;
            for answer in 0..wrong_answers {
                let began = Instant::now();
                let number = tv.asked().await;
                assert!(began.elapsed() < quick);
                assert_eq!(reports.borrow().power, Power::On, "answer {answer}");
                tv.answer(number, ASLEEP).await;
            }
            // After the third the answer counts. The next question is a usual one, but not in an hour.
            let began = Instant::now();
            let number = tv.asked().await;
            let (soon, power) = match wrong_answers {
                3 => (false, Power::Off),
                _ => (true, Power::On),
            };
            assert_eq!(began.elapsed() < quick, soon);
            assert_eq!(reports.borrow().power, power);
            // They agree, so the next one is a usual one too.
            tv.answer(number, AWAKE).await;
            let began = Instant::now();
            tv.asked().await;
            assert!(began.elapsed() > quick);
            assert_eq!(reports.borrow().power, Power::On);
        }
    }

    /// Such a TV must not keep the minutes running.
    #[tokio::test]
    async fn the_same_wrong_news_again_and_again_counts_only_once() {
        let (mut tv, _task, reports) = follows(Pace {
            settle: Duration::from_millis(10),
            ask_when_on: Duration::from_millis(100),
            ask_when_off: Duration::from_hours(1),
            ..Pace::default()
        });
        let number = tv.asked().await;
        tv.answer(number, ASLEEP).await;
        tv.news(AWAKE).await;
        for _ in 0..3 {
            let number = tv.asked().await;
            assert_eq!(reports.borrow().power, Power::On);
            // While the question is open, too: it isn't a change, so the answer isn't from before one.
            tv.news(AWAKE).await;
            tv.answer(number, ASLEEP).await;
        }
        let number = tv.asked().await;
        assert_eq!(reports.borrow().power, Power::Off);
        tv.answer(number, ASLEEP).await;
        // Now it is left alone as usual, until it says something.
        let more = timeout(Duration::from_millis(250), tv.0.receive()).await;
        assert!(more.is_err());
        for _ in 0..3 {
            tv.news(AWAKE).await;
            let number = tv.asked().await;
            assert_eq!(reports.borrow().power, Power::Off);
            tv.answer(number, ASLEEP).await;
        }
        // And then it really wakes up.
        tv.news(AWAKE).await;
        let number = tv.asked().await;
        tv.answer(number, AWAKE).await;
        tv.asked().await;
        assert_eq!(reports.borrow().power, Power::On);
    }

    #[tokio::test]
    async fn a_clear_answer_counts_more_than_news_that_we_dont_understand() {
        let (mut tv, _task, mut reports) = follows(Pace {
            settle: Duration::from_millis(10),
            ..Pace::default()
        });
        let number = tv.asked().await;
        tv.answer(number, AWAKE).await;
        tv.news(NEW).await;
        let number = tv.asked().await;
        assert_eq!(reports.borrow().power, Power::Unknown(Why::Odd));
        tv.answer(number, AWAKE).await;
        // Nobody answers a second question here, so the first answer has to be enough.
        let on = reports.wait_for(|report| report.power == Power::On);
        assert!(timeout(Duration::from_secs(2), on).await.is_ok());
        // The same again doesn't make it unknown again.
        tv.news(NEW).await;
        tv.asked().await;
        assert_eq!(reports.borrow().power, Power::On);
    }

    /// The task is stopped, or it has a mistake.
    #[tokio::test]
    async fn when_the_watching_ends_nothing_is_known() {
        for panics in [false, true] {
            let (known, reports) = known(Power::On);
            let began = known.last;
            let task = tokio::spawn(async move {
                let _known = known;
                sleep(Duration::from_millis(10)).await;
                assert!(!panics, "this panic is part of the test");
            });
            let mut watch = Watch { reports, task };
            assert_eq!(watch.now().power, Power::On);
            let ended = Report {
                power: Power::Unknown(Why::Stopped),
                since: began,
            };
            let within = Duration::from_secs(5);
            assert_eq!(timeout(within, watch.changed()).await, Ok(Some(ended)));
            assert_eq!(watch.now(), ended);
            assert_eq!(timeout(within, watch.changed()).await, Ok(None));
        }
    }

    #[test]
    fn a_tv_that_keeps_hanging_up_is_left_alone_more_and_more() {
        let pace = Pace::default();
        // It takes the connection, and ends it after some seconds or some minutes.
        for lasted in [15, 125, 29 * 60] {
            let mut pauses = Vec::new();
            for _ in 0..9 {
                let pause = pace.pause(pauses.last().copied(), Duration::from_secs(lasted));
                pauses.push(pause);
            }
            let seconds: Vec<u64> = pauses.iter().map(Duration::as_secs).collect();
            assert_eq!(seconds, [5, 10, 20, 40, 80, 160, 300, 300, 300]);
        }
        let good = pace.pause(Some(pace.longest_pause), Duration::from_mins(31));
        assert_eq!(good, pace.first_pause);
    }
}
