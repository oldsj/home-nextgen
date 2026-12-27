//! One light or plug: asks it how it is, and takes its orders. Each has a task of its own, so a slow
//! one doesn't hold up the others.

use std::time::Duration;

use jiff::Timestamp;
use rules::{Kind, Level, Light, Setting, State};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout_at};

use super::heard::{CLOCKS_DIFFER, Heard, Session, near};
use super::zigbee::Question;
use super::{Outgoing, Pace, Topics, zigbee, zwave};
use crate::asked::Asked;
use crate::hub::{Job, Link, Order, SendError};
use crate::settings::Speech;

/// What an order wants. `on` is `None` for a brightness alone, which never turns a light on.
#[derive(Clone, Copy)]
struct Wish {
    on: Option<bool>,
    brightness: Option<Level>,
}

/// Right after an order, Zigbee2MQTT can say this many times how the device is without having asked it:
/// how it was, and how it should be now.
const ECHOES: u64 = 2;

/// How it was right before an order.
struct Before {
    /// When the device was last heard. What was known then is no sign that the order worked.
    stamp: Option<Timestamp>,
    /// How many messages there had been.
    messages: u64,
    /// It was known to be as the order wants it. Then nothing shows whether a message is an answer.
    agrees: bool,
}

impl Before {
    fn new(heard: &Heard, wish: Wish) -> Self {
        Self {
            stamp: heard.stamp(),
            messages: heard.messages,
            agrees: Lamp::agrees(wish, heard),
        }
    }
}

/// What came of a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Agrees,
    Differs,
    Silent,
    /// The connection is over, or nothing is known about the device any more.
    Gone,
}

pub(super) struct Lamp {
    link: Link,
    kind: Kind,
    dimmable: bool,
    speech: Speech,
    topics: Topics,
    /// When it said nothing for this long, it isn't there.
    max_age: Duration,
    jobs: mpsc::Receiver<Job>,
    heard: watch::Receiver<Heard>,
    out: mpsc::Sender<Outgoing>,
    pace: Pace,
    /// How often to ask, once it answers.
    look_every: Duration,
    asked: Asked,
    /// How bright it was when it was on the last time.
    last_on: Option<Level>,
    session: Option<Session>,
    starts: u64,
    /// What it was the last time. Something new may be only what the radio program assumes.
    was: Option<(bool, Option<Level>)>,
    /// When the hub last heard that nothing is known. What was true before that doesn't count.
    lost: Instant,
    /// When to ask again, and how long to wait after that.
    due: Instant,
    pause: Duration,
    /// Waits this much longer than it has to, so that not everybody asks at once.
    pub turn: Duration,
}

impl Lamp {
    pub fn new(
        link: Link,
        (kind, dimmable): (Kind, bool),
        jobs: mpsc::Receiver<Job>,
        (speech, topics): (Speech, Topics),
        max_age: Duration,
        pace: Pace,
        (heard, out): (watch::Receiver<Heard>, mpsc::Sender<Outgoing>),
    ) -> Self {
        let now = Instant::now();
        Self {
            link,
            kind,
            dimmable: dimmable && kind == Kind::Light,
            speech,
            topics,
            max_age,
            jobs,
            heard,
            out,
            pace,
            look_every: pace.look_every.min(max_age / 4),
            asked: Asked::default(),
            last_on: None,
            session: None,
            starts: 0,
            was: None,
            lost: now,
            due: now,
            pause: pace.first_look,
            turn: Duration::ZERO,
        }
    }

    /// It never returns.
    pub async fn run(mut self) {
        loop {
            tokio::select! {
                biased;
                Some(job) = self.jobs.recv() => self.work(job).await,
                Ok(()) = self.heard.changed() => self.pass_on(),
                () = sleep_until(self.due), if self.session.is_some() && self.can_be_asked() => {
                    self.look();
                }
            }
        }
    }

    /// If not, the radio program does that by itself.
    const fn can_be_asked(&self) -> bool {
        self.topics.ask.is_some()
    }

    /// Asks how it is. The answer comes whenever it comes.
    fn look(&mut self) {
        self.ask(if self.dimmable {
            Question::Both
        } else {
            Question::On
        });
        self.due = Instant::now() + self.pause;
        self.pause = (self.pause * 3).min(self.look_every);
    }

    fn look_soon(&mut self) {
        self.pause = self.pace.first_look;
        self.due = Instant::now() + self.pause + self.turn;
    }

    fn lose(&mut self) {
        self.link.lost();
        self.lost = Instant::now();
        self.was = None;
        self.look_soon();
    }

    /// Tells the hub what is known now.
    fn pass_on(&mut self) {
        let heard = self.heard.borrow_and_update().clone();
        if heard.session != self.session {
            self.session = heard.session;
            self.lose();
        }
        if heard.starts != self.starts {
            self.starts = heard.starts;
            self.look_soon();
        }
        let mut brightness = heard.brightness.filter(|_| self.dimmable);
        if self.dimmable && self.speech == Speech::ZWave && heard.on == Some(false) {
            brightness = Some(self.next_brightness());
        }
        let (Some(on), Some(at)) = (heard.on, heard.at()) else {
            if self.was.is_some() {
                self.lose();
            }
            return;
        };
        if self.dimmable && brightness.is_none() {
            // The rest comes with the next answer.
            return;
        }
        let is = (on, brightness);
        let state = if self.kind == Kind::Light {
            let shown =
                brightness.map(|real| (self.asked).shown(on, real, |level| near(level, real)));
            if on {
                self.last_on = shown.or(self.last_on);
            }
            State::Light(Some(Light {
                on,
                brightness: shown,
            }))
        } else {
            State::Plug(Some(on))
        };
        self.link.report_at(state, Some(at));
        if at < self.lost {
            // Too old for the hub, so keep asking.
            return;
        }
        if self.was.is_none() {
            self.pause = self.look_every;
            self.due = Instant::now() + self.pause;
        } else if self.was != Some(is) {
            // Somebody else changed it. The radio program may only assume that it worked.
            let soon = Instant::now() + self.pace.first_look;
            self.due = self.due.min(soon);
        }
        self.was = Some(is);
    }

    /// How bright a Z-Wave dimmer that is off comes on from here. It doesn't tell how bright it was, and
    /// an order has to say something. A light that wasn't on yet since we started comes on fully.
    fn next_brightness(&self) -> Level {
        const FULL: Level = Level::new(100).unwrap();
        self.asked.waiting().or(self.last_on).unwrap_or(FULL)
    }

    async fn work(&mut self, job: Job) {
        let Job::Set(job) = job else { return };
        let Some(Order {
            setting,
            times,
            answer,
        }) = job.take(&self.link)
        else {
            return;
        };
        let result = match (self.kind, setting) {
            (Kind::Plug, Setting::Plug { on }) => {
                let wish = Wish {
                    on: Some(on),
                    brightness: None,
                };
                self.set(wish, times.leave_by, times.until).await
            }
            (Kind::Light, Setting::Light { on, brightness }) => {
                let wish = Wish { on, brightness };
                self.set(wish, times.leave_by, times.until).await
            }
            _ => Err(SendError::WrongKind),
        };
        if result.is_err() {
            // How it is now is worth knowing.
            self.look_soon();
        } else {
            let heard = self.heard.borrow();
            let is = heard.on.map(|on| (on, heard.brightness));
            // This was asked just now.
            self.was = self.was.and(is);
        }
        // The new state is known before anybody hears that it worked.
        self.pass_on();
        // An error only means that nobody waits any more.
        let _ = answer.send(result);
    }

    async fn set(
        &mut self,
        mut wish: Wish,
        leave_by: Instant,
        until: Instant,
    ) -> Result<(), SendError> {
        // A device that didn't say whether it is on isn't there, or isn't a light or a plug. A wrong
        // name in the settings could be anything.
        let heard = self.heard.borrow_and_update().clone();
        let is_there = heard.on.is_some() && heard.is_there(self.max_age);
        if !is_there || heard.session != self.session {
            return Err(SendError::Offline);
        }
        match wish.on {
            None if wish.brightness.is_none() => return Ok(()),
            // Asked last, because somebody may just have turned it off.
            None if !self.is_on(leave_by).await? => {
                self.asked.wait(wish.brightness);
                return Ok(());
            }
            Some(true) if self.dimmable && self.speech == Speech::ZWave => {
                let level = wish.brightness.unwrap_or_else(|| self.next_brightness());
                wish.brightness = Some(level);
            }
            Some(true) => wish.brightness = wish.brightness.or(self.asked.waiting()),
            _ => {}
        }
        // Off is off, whatever the brightness.
        let sent = wish.brightness.filter(|_| wish.on != Some(false));
        let order = match self.speech {
            Speech::Zigbee => zigbee::order(wish.on, sent),
            Speech::ZWave => zwave::order(self.dimmable, wish.on.unwrap_or(true), sent),
        };
        let level = wish.brightness;
        let wish = Wish {
            on: wish.on,
            brightness: sent,
        };
        let before = Before::new(&self.heard.borrow(), wish);
        self.send(order, leave_by).await?;
        match (sent, level) {
            (Some(level), _) => self.asked.done(level),
            (None, level) => self.asked.wait(level),
        }
        let until = until.min(Instant::now() + self.pace.confirm_within);
        if self.can_be_asked() {
            self.confirm(wish, before, until).await
        } else {
            self.wait_for(wish, before.stamp, until).await
        }
    }

    /// Sends an order, once. Without an error it has left.
    async fn send(&self, payload: String, by: Instant) -> Result<(), SendError> {
        let (sent, answer) = oneshot::channel();
        let order = Outgoing {
            session: self.session,
            topic: self.topics.set.clone(),
            payload,
            by,
            sent: Some(sent),
        };
        self.out.try_send(order).map_err(|_| SendError::Offline)?;
        answer.await.unwrap_or(Err(SendError::NotConfirmed))
    }

    fn ask(&self, question: Question) {
        let Some(topic) = self.topics.ask.clone() else {
            return;
        };
        // Not worth more than a try: it asks again.
        let _ = self.out.try_send(Outgoing {
            session: self.session,
            topic,
            payload: zigbee::ask(question),
            by: Instant::now() + self.pace.first_look,
            sent: None,
        });
    }

    /// Waits for something that the device said after `stamp`, and that `wanted` agrees with.
    async fn answer(
        &mut self,
        stamp: Option<Timestamp>,
        until: Instant,
        wanted: impl Fn(&Heard) -> bool,
    ) -> Answer {
        let mut answer = Answer::Silent;
        loop {
            {
                let heard = self.heard.borrow_and_update();
                if heard.session != self.session || heard.stamp() < stamp {
                    return Answer::Gone;
                }
                if heard.stamp() > stamp {
                    if wanted(&heard) {
                        return Answer::Agrees;
                    }
                    answer = Answer::Differs;
                }
            }
            match timeout_at(until, self.heard.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Answer::Gone,
                Err(_) => return answer,
            }
        }
    }

    /// Asks whether the light is on, before an order that depends on it. One that can't be asked was
    /// heard not long ago.
    async fn is_on(&mut self, leave_by: Instant) -> Result<bool, SendError> {
        if !self.can_be_asked() {
            return self.heard.borrow().on.ok_or(SendError::Offline);
        }
        let mut pause = self.pace.ask_again;
        loop {
            let stamp = self.heard.borrow().stamp();
            self.ask(Question::On);
            let until = leave_by.min(Instant::now() + pause);
            match self.answer(stamp, until, |heard| heard.on.is_some()).await {
                Answer::Agrees => {
                    return self.heard.borrow().on.ok_or(SendError::Offline);
                }
                Answer::Gone => return Err(SendError::Offline),
                _ if Instant::now() >= leave_by => return Err(SendError::Offline),
                _ => pause *= 2,
            }
        }
    }

    /// Whether what is known is what an order wanted.
    fn agrees(wish: Wish, heard: &Heard) -> bool {
        let on = heard.on == Some(wish.on.unwrap_or(true));
        on && (wish.brightness)
            .is_none_or(|level| heard.brightness.is_some_and(|is| near(level, is)))
    }

    /// Waits until the device says that an order is done, when nobody can ask it. The radio program does
    /// that after an order. It says how bright the light is on its way, or only the end.
    async fn wait_for(
        &mut self,
        wish: Wish,
        stamp: Option<Timestamp>,
        until: Instant,
    ) -> Result<(), SendError> {
        // What was collected before the order says nothing about it, even when it comes after it.
        let since = Instant::now().checked_sub(CLOCKS_DIFFER);
        let wanted = |heard: &Heard| heard.at() >= since && Self::agrees(wish, heard);
        match self.answer(stamp, until, wanted).await {
            Answer::Agrees => return Ok(()),
            Answer::Differs if self.heard.borrow().at() >= since => {}
            // It may have worked, so what was known before isn't any more.
            _ => self.lose(),
        }
        Err(SendError::NotConfirmed)
    }

    /// Asks the device what came of an order.
    ///
    /// The radio program may say what an order should have done, without having heard it from the
    /// device. That looks like everything else that it says. So the first message that agrees is
    /// only the sign to ask, and what the device says after that question counts.
    async fn confirm(
        &mut self,
        wish: Wish,
        before: Before,
        until: Instant,
    ) -> Result<(), SendError> {
        let wanted = |heard: &Heard| Self::agrees(wish, heard);
        let mut pause = self.pace.ask_again;
        let soon = until.min(Instant::now() + pause);
        let mut agreed = self.answer(before.stamp, soon, wanted).await == Answer::Agrees;
        // Up to this many messages can be something else than an answer.
        let mut others = self.heard.borrow().messages;
        if before.agrees {
            others = others.max(before.messages + ECHOES);
        }
        // One at a time: the answer to the first still holds what is assumed about the second.
        let questions = if wish.brightness.is_some() {
            &[Question::On, Question::Brightness][..]
        } else {
            &[Question::On]
        };
        let mut asked = 0;
        for &question in questions {
            if asked > 0 {
                // The echoes, and all answers to the last question but the one that settled it, can still
                // come. They say nothing about this one.
                let open = self.heard.borrow().messages + asked - 1;
                others = open.max(before.messages + ECHOES + asked);
                asked = 0;
            }
            let wanted = |heard: &Heard| heard.messages > others && wanted(heard);
            loop {
                let stamp = self.heard.borrow().stamp();
                self.ask(question);
                asked += 1;
                let soon = until.min(Instant::now() + pause);
                let answer = self.answer(stamp, soon, wanted).await;
                match answer {
                    Answer::Agrees if agreed => break,
                    Answer::Agrees => agreed = true,
                    Answer::Gone => return Err(SendError::NotConfirmed),
                    Answer::Differs | Answer::Silent if Instant::now() >= until => {
                        if answer == Answer::Silent || self.heard.borrow().messages <= others {
                            // What was said last may be only assumed.
                            self.lose();
                        }
                        return Err(SendError::NotConfirmed);
                    }
                    // It may still be on its way, or fade.
                    Answer::Differs | Answer::Silent => pause *= 2,
                }
            }
        }
        Ok(())
    }
}
