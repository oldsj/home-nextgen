//! What is known about each light, and what is said next, to the radio and to our service.
//!
//! A light is known when it answered a question, and an order is done when it did so after the order. What the
//! radio program says by itself is only a reason to ask.
//!
//! It reads no clock and no network, so the tests can play a day through in no time.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use zwave_lights::words::{Came, FromHouse, FromLights, Kind, State};

use crate::guard::{self, Chosen, Command, NOT_READY, Target};
use crate::heard::{Event, Message, Node, Thing, World};
use crate::{Problem, log};

/// So much is open at the radio at a time.
const OPEN: usize = 2;

/// No order waits longer, whatever our service says.
const LEAVE_WITHIN: Duration = Duration::from_secs(5);
/// How long a light has to say that an order is done. It may fade.
const CONFIRM_WITHIN: Duration = Duration::from_secs(8);
/// The last question about an order comes this long before that.
const LAST: Duration = Duration::from_millis(700);
/// When to ask after an order, and once more after a change. The pause doubles each time until the light is
/// calm, up to the next one here.
const SOON: Duration = Duration::from_millis(300);
/// When to ask again a light that didn't answer. Whoever isn't there holds up everybody else for seconds, a lock
/// too. So until then nothing is a reason to ask it, and from the second time on not for a minute.
const AFTER_FAILURE: Duration = Duration::from_secs(10);
const A_MINUTE: Duration = Duration::from_secs(60);
/// How often to ask a light that says nothing new.
const EVERY: Duration = Duration::from_secs(10 * 60);
/// The radio program's own word about an answer comes with it, or right after.
const ITS_OWN_WORD: Duration = Duration::from_secs(1);
/// When something isn't answered for this long, the radio is stuck. Nothing new goes there until it is
/// answered, so nothing piles up. After the longer time there won't be an answer.
const STUCK: Duration = Duration::from_secs(15);
const NEVER: Duration = Duration::from_secs(5 * 60);
/// Our service reads nothing any more when so many words wait for it.
const UNREAD: usize = 1000;

const NO_NODE: &str = "there is no node with this number";

pub struct Lights {
    lights: Vec<Light>,
    started: Instant,
    /// The radio program is there, and says that its stick works.
    stick: bool,
    stuck: bool,
    /// While it is stuck, the light that all the others wait for.
    slow: Option<usize>,
    words: Words,
    open: Vec<Open>,
    last_id: u64,
}

/// What our service doesn't know yet. `None` when it isn't there.
type Words = Option<VecDeque<FromLights>>;

fn say(words: &mut Words, word: FromLights) {
    if let Some(words) = words {
        words.push_back(word);
    }
}

/// Something that the radio program hasn't answered yet. There is only ever one for each light, so an answer is
/// never from before the last order.
struct Open {
    id: u64,
    /// `None` when its node was looked at anew since then, or the radio didn't work for a while. What comes
    /// back then doesn't count.
    light: Option<usize>,
    since: Instant,
    /// `None` for an order.
    question: Option<Question>,
}

#[derive(Clone, Copy, Default)]
struct Question {
    /// What the radio program said about this light since then.
    meanwhile: Option<Option<State>>,
    /// When it was answered with "off", as long as that needs another word.
    off: Option<Instant>,
}

struct Light {
    chosen: Chosen,
    /// `None` until its node was looked at, and when it was refused.
    target: Option<Target>,
    refused: Option<String>,
    state: Option<State>,
    /// What it answered the last time. When it says the same twice, it isn't on its way any more.
    answered: Option<State>,
    /// The newest order, while it waits.
    waiting: Option<Order>,
    /// The order that left last, until the light says that it is done, and whether that said anything since.
    left: Option<Order>,
    heard: bool,
    /// When to ask it next, how long to wait after that, and when it was asked last.
    due: Instant,
    pause: Duration,
    asked: Option<Instant>,
    /// It didn't answer the last time, and until then it isn't asked.
    failed: bool,
    rests: Instant,
    /// What the radio program said about it by itself, until the light says the same. And when to ask once more
    /// because of that.
    said: Option<State>,
    doubt: Duration,
    /// Our service asked about it.
    wanted: bool,
}

struct Order {
    id: u64,
    to: State,
    /// When it has to have left, and after that, when the light has to have said that it is done.
    by: Instant,
}

/// Some dimmers round, and say one more or less than they were told.
const fn agrees(wanted: State, is: State) -> bool {
    match (wanted, is) {
        (State::Level(wanted), State::Level(is)) => wanted.get().abs_diff(is.get()) <= 1,
        (State::Off, State::Off) | (State::On, State::On) => true,
        _ => false,
    }
}

/// How a light says it is. What makes no sense for its kind is unknown.
fn state(kind: Kind, said: Thing) -> Option<State> {
    match (kind, said) {
        (Kind::Dimmer, Thing::Number(0)) | (Kind::Switch, Thing::Bool(false)) => Some(State::Off),
        (Kind::Switch, Thing::Bool(true)) => Some(State::On),
        (Kind::Dimmer, Thing::Number(level)) => {
            let level = u8::try_from(level).ok()?.try_into().ok()?;
            Some(State::Level(level))
        }
        _ => None,
    }
}

/// The light with this name. That is all that our service can say about which one it means.
fn named<'a>(lights: &'a mut [Light], name: &str) -> Option<&'a mut Light> {
    lights.iter_mut().find(|light| light.chosen.name() == name)
}

impl Light {
    fn tell(&self, words: &mut Words) {
        let light = FromLights::Light {
            light: self.chosen.name().into(),
            kind: self.chosen.kind(),
            state: self.state,
        };
        say(words, light);
    }

    /// Nothing is known any more, so nothing that waits may leave.
    fn lose(&mut self, words: &mut Words) {
        (self.answered, self.wanted) = (None, false);
        if self.state.take().is_some() {
            self.tell(words);
        }
        self.end_waiting(Came::NotSent, words);
    }

    fn end_waiting(&mut self, came: Came, words: &mut Words) {
        if let Some(Order { id, .. }) = self.waiting.take() {
            say(words, FromLights::Order { id, came });
        }
    }

    fn end_left(&mut self, came: Came, words: &mut Words) {
        if let Some(Order { id, .. }) = self.left.take() {
            say(words, FromLights::Order { id, came });
        }
    }

    /// Looks at its node, and then starts from nothing.
    fn look(&mut self, node: Result<&Node, &str>, now: Instant, words: &mut Words) {
        self.lose(words);
        self.end_left(Came::NotConfirmed, words);
        let looked = (node.map_err(Into::into)).and_then(|node| guard::check(&self.chosen, node));
        self.target = looked.as_ref().ok().copied();
        let refused = looked.err();
        if let Some(why) = refused.as_ref().filter(|_| refused != self.refused) {
            log(format_args!("{}: {why}", self.chosen.name()));
        }
        self.refused = refused;
        self.pause = SOON;
        self.ask_at(now);
    }

    fn ask_at(&mut self, at: Instant) {
        self.due = at.max(self.rests);
    }

    /// The radio program says something new about it. It does so when the light spoke, and also when it only
    /// assumes that an order worked, and both look the same. So that is no more than a reason to ask, at once
    /// or after the pause of a light that never sits still.
    fn changed(&mut self, is: Option<State>, now: Instant) {
        // What became of an order is asked anyway. But it may be done now.
        let ordered = self.left.as_ref().map(|left| left.to);
        if self.state == is || ordered.is_some_and(|to| is.is_none_or(|is| !agrees(to, is))) {
            return;
        }
        let pause = ordered.map_or(self.pause, |_| SOON);
        let soon = self.asked.map_or(now, |asked| now.max(asked + pause));
        self.ask_at(self.due.min(soon));
    }

    /// The light itself answered.
    fn answer(&mut self, is: State, now: Instant, words: &mut Words) {
        (self.state, self.failed) = (Some(is), false);
        self.tell(words);
        // A switch doesn't fade.
        let calm = self.chosen.kind() == Kind::Switch || self.answered == Some(is);
        self.answered = Some(is);
        self.heard = true;
        if self.left.as_ref().is_some_and(|left| agrees(left.to, is)) {
            self.end_left(Came::Done, words);
            self.pause = SOON;
        }
        if !calm || self.left.is_some() {
            return self.ask_later(now);
        }
        self.pause = SOON;
        // Somebody may just have used it, and it only begins to change. But nobody asks for ever.
        if self.said.is_some_and(|said| !agrees(said, is)) && self.doubt < AFTER_FAILURE {
            self.due = now + self.doubt;
            self.doubt *= 2;
        } else {
            (self.said, self.doubt) = (None, SOON);
            self.due = now + EVERY;
        }
    }

    fn ask_later(&mut self, now: Instant) {
        let last = self.left.as_ref().map(|order| order.by - LAST);
        let last = last.filter(|last| now < *last);
        self.due = last.map_or(now + self.pause, |last| last.min(now + self.pause));
        self.pause = (self.pause * 2).min(AFTER_FAILURE);
    }

    fn no_answer(&mut self, now: Instant, words: &mut Words) {
        self.state = None;
        self.lose(words);
        // Our service may wait for it, so it hears this every time.
        self.tell(words);
        self.end_left(Came::NotConfirmed, words);
        self.pause = SOON;
        let (rest, due) = if self.failed {
            (A_MINUTE, EVERY)
        } else {
            (AFTER_FAILURE, AFTER_FAILURE)
        };
        (self.failed, self.rests, self.due) = (true, now + rest, now + due);
    }
}

impl Lights {
    pub fn new(chosen: Vec<Chosen>, now: Instant) -> Self {
        let light = |chosen| Light {
            chosen,
            target: None,
            refused: None,
            state: None,
            answered: None,
            waiting: None,
            left: None,
            heard: false,
            due: now,
            pause: SOON,
            asked: None,
            failed: false,
            rests: now,
            said: None,
            doubt: SOON,
            wanted: false,
        };
        Self {
            lights: chosen.into_iter().map(light).collect(),
            started: now,
            stick: false,
            stuck: false,
            slow: None,
            words: None,
            open: Vec::new(),
            last_id: 0,
        }
    }

    /// A number for a command that no other command has.
    pub const fn new_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    // The radio program.

    /// The first answer of the radio program. It says which nodes there are. How they were says nothing.
    pub fn start(&mut self, world: &World, now: Instant) {
        for light in &mut self.lights {
            let number = light.chosen.node();
            let node = world.nodes.iter().find(|node| node.node_id == number);
            light.look(node.ok_or(NO_NODE), now, &mut self.words);
        }
        self.stick = true;
        self.set_stick(world.controller.status, now);
    }

    /// Nothing can be asked any more, so nothing is known.
    pub fn radio_gone(&mut self) {
        (self.stick, self.stuck, self.slow) = (false, false, None);
        self.open.clear();
        for light in &mut self.lights {
            light.target = None;
            light.lose(&mut self.words);
            light.end_left(Came::NotConfirmed, &mut self.words);
        }
    }

    fn set_stick(&mut self, status: Thing, now: Instant) {
        let works = status == Thing::Number(0);
        if works != self.stick {
            self.stick = works;
            self.all(works, "the stick", now);
        }
    }

    /// The whole radio works again, or doesn't any more. Then no answer is believed until all are asked anew.
    fn all(&mut self, works: bool, what: &str, now: Instant) {
        let how = if works {
            "works again"
        } else {
            "doesn't work now"
        };
        log(format_args!("{what} {how}"));
        for light in &mut self.lights {
            if works {
                light.ask_at(now);
            } else {
                light.lose(&mut self.words);
            }
        }
        if !works {
            self.open.iter_mut().for_each(|open| open.light = None);
        }
    }

    /// Takes in what the radio program said.
    ///
    /// # Errors
    /// When everything has to start anew.
    pub fn heard(&mut self, message: &Message<'_>, now: Instant) -> Result<(), Problem> {
        match message.r#type {
            Thing::Word("result") => self.result(message, now),
            Thing::Word("event") => return self.event(&message.event, now),
            _ => {}
        }
        Ok(())
    }

    fn result(&mut self, message: &Message<'_>, now: Instant) {
        let id = message.message_id.and_then(|id| id.parse().ok());
        let Some(at) = self.open.iter().position(|open| Some(open.id) == id) else {
            return;
        };
        let open = self.open.swap_remove(at);
        let light = open.light.and_then(|index| self.lights.get_mut(index));
        let (Some(light), words) = (light, &mut self.words) else {
            return;
        };
        let worked = message.success == Thing::Bool(true);
        let Some(mut question) = open.question else {
            light.pause = SOON;
            match message.result.result.status {
                _ if !worked => {
                    // It may have got there all the same.
                    return light.no_answer(now, words);
                }
                // Not possible, failed, no such endpoint, not built, no such value.
                Thing::Number(0 | 2..=5) => light.end_left(Came::Refused, words),
                // The light has it, or at least nobody said no.
                _ => {}
            }
            return light.ask_later(now);
        };
        let is = state(light.chosen.kind(), message.result.value).filter(|_| worked);
        // For a switch that says it doesn't know, the radio program answers "off". Only what it says beside the
        // answer tells them apart. "On" can't be that, so somebody used it meanwhile.
        let is = match (light.chosen.kind(), is, question.meanwhile) {
            (Kind::Switch, Some(State::Off), None | Some(Some(State::On))) => {
                question.off = Some(now);
                return self.open.push(Open {
                    question: Some(question),
                    ..open
                });
            }
            (Kind::Switch, Some(State::Off), Some(None)) => None,
            _ => is,
        };
        if let Some(by_itself) = question.meanwhile.filter(|it| *it != is) {
            light.said = by_itself;
        }
        match is {
            Some(is) => light.answer(is, now, words),
            None => light.no_answer(now, words),
        }
    }

    fn event(&mut self, event: &Event, now: Instant) -> Result<(), Problem> {
        let Thing::Word(what) = event.event else {
            return Ok(());
        };
        let node = match event.source {
            Thing::Word("driver") if what == "driver ready" => return Err(Problem::Anew),
            Thing::Word("controller") if what == "status changed" => {
                self.set_stick(event.status, now);
                return Ok(());
            }
            Thing::Word("controller") => event.node.as_ref().map(|node| node.node_id),
            Thing::Word("node") => Some(event.node_id),
            _ => None,
        };
        let found = (self.lights.iter_mut().enumerate())
            .find(|(_, light)| node == Some(light.chosen.node()));
        let (Some((index, light)), words) = (found, &mut self.words) else {
            return Ok(());
        };
        let (kind, target) = (light.chosen.kind(), light.target);
        let open = self.open.iter().position(|open| open.light == Some(index));
        let about = target.is_some_and(|it| event.args.is(it.value(), "currentValue"));
        // A value of a lock can also turn up later.
        let never = target.and_then(|_| guard::never(event.args.command_class));
        let node = match (what, &never) {
            (_, Some(why)) => Some(Err(why.as_str())),
            ("node added", _) => Some(event.node.as_ref().ok_or(NOT_READY)),
            ("ready", _) => Some(event.node_state.as_ref().ok_or(NOT_READY)),
            ("node removed", _) => Some(Err(NO_NODE)),
            ("interview started", _) => Some(Err(NOT_READY)),
            _ => None,
        };
        if let Some(node) = node {
            light.look(node, now, words);
            if let Some(open) = open.and_then(|at| self.open.get_mut(at)) {
                open.light = None;
            }
            return Ok(());
        }
        match what {
            "dead" => light.lose(words),
            "value removed" if about => light.lose(words),
            "alive" => light.ask_at(now),
            "value added" | "value updated" if about => {
                let is = state(kind, event.args.new_value);
                light.changed(is, now);
                let question = open.and_then(|at| self.open.get_mut(at)?.question.as_mut());
                let (Some(at), Some(question)) = (open, question) else {
                    // Right after an answer comes what only repeats it.
                    if is != light.answered {
                        light.said = is;
                    }
                    return Ok(());
                };
                // The last word before an answer only repeats it. The light said by itself what came before.
                if let Some(by_itself) = question.meanwhile.replace(is) {
                    light.said = by_itself;
                }
                if question.off.is_some() {
                    self.open.swap_remove(at);
                    match is {
                        Some(State::Off) => light.answer(State::Off, now, words),
                        _ => light.no_answer(now, words),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Ends what has waited for too long.
    ///
    /// # Errors
    /// When the radio program won't answer any more.
    pub fn tick(&mut self, now: Instant) -> Result<(), Problem> {
        let (lights, words) = (&mut self.lights, &mut self.words);
        for light in &mut *lights {
            if (light.waiting.as_ref()).is_some_and(|order| order.by <= now) {
                light.end_waiting(Came::NotSent, words);
            }
            if (light.left.as_ref()).is_some_and(|order| order.by <= now) {
                // It may have worked or not, so what was known before isn't any more.
                if !light.heard {
                    light.lose(words);
                }
                light.end_left(Came::NotConfirmed, words);
            }
        }
        self.open.retain(|open| {
            let Some(off) = open.question.and_then(|question| question.off) else {
                return true;
            };
            let waits = now < off + ITS_OWN_WORD;
            if !waits && let Some(light) = open.light.and_then(|index| lights.get_mut(index)) {
                light.no_answer(now, words);
            }
            waits
        });
        let oldest = self.open.iter().min_by_key(|open| open.since);
        let (light, waits) = oldest.map_or((None, Duration::ZERO), |open| {
            (open.light, now.saturating_duration_since(open.since))
        });
        if waits >= NEVER {
            return Err(Problem::Silent);
        }
        if (waits >= STUCK) != self.stuck {
            self.stuck = !self.stuck;
            self.all(!self.stuck, "the radio", now);
            // Whoever took that long didn't answer, or the same would begin anew at once.
            let slow = std::mem::replace(&mut self.slow, light.filter(|_| self.stuck));
            if let Some(light) = slow.and_then(|index| self.lights.get_mut(index)) {
                light.no_answer(now, &mut self.words);
            }
        }
        Ok(())
    }

    /// Which light is next. An order comes first, then what came of one, and then everything else, one at a
    /// time, and only when there is enough to spare.
    fn pick(&self, now: Instant, spare: bool) -> Option<usize> {
        if !self.stick || self.stuck || self.open.len() >= OPEN {
            return None;
        }
        let asking = self.open.iter().any(|open| open.question.is_some());
        let next = self.lights.iter().enumerate().filter_map(|(index, light)| {
            light.target?;
            if self.open.iter().any(|open| open.light == Some(index)) {
                return None;
            }
            let order = (light.waiting.as_ref()).filter(|it| light.state.is_some() && now < it.by);
            let urgent = light.wanted || light.left.is_some();
            Some(match order {
                Some(order) => (0, order.by, index),
                None if light.wanted || urgent && light.due <= now => (1, light.due, index),
                None if light.due <= now && !asking && spare => (2, light.due, index),
                None => return None,
            })
        });
        next.min().map(|(.., index)| index)
    }

    pub fn ready(&self, now: Instant, spare: bool) -> bool {
        self.pick(now, spare).is_some()
    }

    /// The next thing to say to the radio program. Call it right before that leaves, and not before it is
    /// clear that the radio program is awake: what it has can't be taken back.
    pub fn next(&mut self, now: Instant, spare: bool) -> Option<(u64, Command)> {
        let index = self.pick(now, spare)?;
        let (light, words) = (self.lights.get_mut(index)?, &mut self.words);
        let target = light.target?;
        let order = light.waiting.take();
        let question = order.is_none().then(Question::default);
        let command = match order {
            Some(Order { id, to, .. }) => {
                light.end_left(Came::Replaced, words);
                let by = now + CONFIRM_WITHIN;
                light.left = Some(Order { id, to, by });
                (light.answered, light.heard, light.said) = (None, false, None);
                target.set(to)?
            }
            None => {
                light.wanted = false;
                light.asked = Some(now);
                target.ask()
            }
        };
        let id = self.new_id();
        self.open.push(Open {
            id,
            light: Some(index),
            since: now,
            question,
        });
        Some((id, command))
    }

    // Our service.

    /// What our clock says.
    pub fn clock(&self, now: Instant) -> u64 {
        let clock = now.saturating_duration_since(self.started).as_millis();
        u64::try_from(clock).unwrap_or(u64::MAX)
    }

    /// Our service is there, and hears about every light.
    pub fn house_came(&mut self) {
        self.words = Some(VecDeque::new());
        for light in &self.lights {
            light.tell(&mut self.words);
        }
    }

    /// Our service is gone, and so is every order that it gave. The next connection counts its orders
    /// from the start, so it mustn't hear what came of an old one.
    pub fn house_gone(&mut self) {
        self.words = None;
        for light in &mut self.lights {
            light.waiting = None;
            light.left = None;
            light.wanted = false;
        }
    }

    /// The next word for our service.
    pub fn word(&mut self) -> Option<FromLights> {
        self.words.as_mut()?.pop_front()
    }

    /// Whether our service asks for more than it reads.
    pub fn swamped(&self) -> bool {
        self.words.iter().any(|words| words.len() > UNREAD)
    }

    pub fn house_said(&mut self, word: FromHouse, now: Instant) {
        let (lights, words) = (&mut self.lights, &mut self.words);
        match word {
            FromHouse::Here => {}
            FromHouse::Ask { light } => match named(lights, &light) {
                Some(light) if light.state.is_some() => light.wanted = true,
                Some(light) => light.tell(words),
                None => {}
            },
            FromHouse::Set {
                id,
                light,
                to,
                leave_by,
            } => {
                let leave_by = (self.started)
                    .checked_add(Duration::from_millis(leave_by))
                    .filter(|by| now < *by && *by <= now + LEAVE_WITHIN);
                let light = named(lights, &light).filter(|light| light.state.is_some());
                let target = light.as_ref().and_then(|light| light.target);
                let came = match (light, target, leave_by) {
                    (Some(light), Some(target), Some(by)) => {
                        if target.set(to).is_some() {
                            light.end_waiting(Came::Replaced, words);
                            light.waiting = Some(Order { id, to, by });
                            return;
                        }
                        Came::Refused
                    }
                    _ => Came::NotSent,
                };
                say(words, FromLights::Order { id, came });
            }
        }
    }
}

#[cfg(test)]
mod tests;
