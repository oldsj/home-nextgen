//! Why the keeper keeps the promises. Nobody has to read this to trust them: the prover does. Nothing here is in the program.
//!
//! First every step of the code again, as one plain expression. Then what the keeper's memory says about its history
//! (`agrees`), and why a step keeps that so.
use vstd::prelude::*;

use crate::history::{
    History, Moment, Order, about_bolt, about_door, fails_to_lock, goal, has_rule_order,
    is_person_order, is_rule_order, larger,
};
use crate::keeper::{Memory, Sent};
use crate::latest::{Latest, Report};
use crate::words::{Act, Alert, Bolt, Door, Event, Outcome, Turn};

verus! {

// ---------------------------------------------------------------------------------------------------------------------------
// The code again, each step as one expression
// ---------------------------------------------------------------------------------------------------------------------------
pub(crate) open spec fn passed(from: u64, now: u64) -> int {
    if from <= now {
        now - from
    } else {
        0
    }
}

/// A sum that stays at the largest number instead of getting larger.
pub(crate) open spec fn added(time: u64, more: int) -> u64 {
    capped(time + more)
}

pub(crate) open spec fn capped(time: int) -> u64 {
    if time <= u64::MAX {
        time as u64
    } else {
        u64::MAX
    }
}

impl Memory {
    pub(crate) open spec fn known_door(self) -> Option<Door> {
        self.door.says(self.now as int)
    }

    pub(crate) open spec fn known_locked(self) -> bool {
        self.known_door() == Some(Door::Closed) && self.known_bolt() == Some(Bolt::Locked) && !self.may_be_in() && !self.may_lean
    }

    pub(crate) open spec fn may_be_in(self) -> bool {
        self.unlock_taken matches Some(taken) && self.bolt.at <= taken
    }

    pub(crate) open spec fn known_bolt(self) -> Option<Bolt> {
        self.bolt.says(self.now as int)
    }

    /// Nothing failed in this step yet.
    pub(crate) open spec fn fresh(self) -> Self {
        Memory { failed: false, ..self }
    }

    pub(crate) open spec fn starts(self, now: u64) -> (Self, Seq<Act>) {
        let (keeper, acts) = if now < self.now {
            let (keeper, acts) = self.fresh().forgets(now, seq![]);
            (Memory { unlock_taken: None, ..keeper }, acts)
        } else {
            (self.fresh(), seq![])
        };
        (Memory { now, ..keeper }, acts)
    }

    /// Up to the event.
    pub(crate) open spec fn just_before(self, now: u64) -> (Self, Seq<Act>) {
        let (keeper, acts) = self.starts(now);
        keeper.waits().looks_after_order(acts)
    }

    /// After the event, up to the tries.
    pub(crate) open spec fn just_after(self, now: u64, event: Event) -> (Self, Seq<Act>) {
        let (keeper, acts) = self.just_before(now);
        let (keeper, acts) = keeper.hears(now, event, acts);
        keeper.waits().looks_after_order(acts)
    }

    pub(crate) open spec fn steps(self, now: u64, event: Event) -> (Self, Seq<Act>) {
        let (keeper, acts) = self.just_after(now, event);
        let (keeper, acts) = keeper.counts_tries().locks(acts);
        (keeper.counts_time(passed(self.now, now), self.starts(now).0.known_locked()), acts)
    }

    pub(crate) open spec fn hears(self, now: u64, event: Event, acts: Seq<Act>) -> (Self, Seq<Act>) {
        match event {
            Event::Tick => (self, acts),
            Event::Door(report) => {
                let (keeper, acts) = if report.value is Closed {
                    (self, acts)
                } else if self.sent matches Some(sent) && sent.by_rule {
                    Memory { waiting_since: None, ..self }.ends(Outcome::DoorNotClosed, acts)
                } else {
                    (Memory { waiting_since: None, ..self }, acts)
                };
                (Memory { door: keeper.door.with(now, report), ..keeper }, acts)
            },
            Event::Bolt(report) => {
                let waiting_since = if report.value is Unlocked {
                    self.waiting_since
                } else {
                    None
                };
                let keeper = Memory { waiting_since, bolt: self.bolt.with(now, report), ..self };
                if report.value is Jammed && report.at >= self.good_at {
                    (keeper.jams(), acts)
                } else {
                    (keeper, acts)
                }
            },
            Event::Person(turn) => self.person_asks(turn, acts),
            Event::Taken => (self.takes(now), acts),
            Event::Forget => self.forgets(now, acts),
        }
    }

    pub(crate) open spec fn takes(self, now: u64) -> Self {
        let unlock_taken = if self.sent matches Some(sent) && sent.turn is Unlock {
            Some(now)
        } else {
            self.unlock_taken
        };
        let sent = match self.sent {
            Some(sent) if sent.taken is None => Some(Sent { taken: Some(now), ..sent }),
            _ => self.sent,
        };
        Memory { unlock_taken, sent, ..self }
    }

    pub(crate) open spec fn person_asks(self, turn: Turn, acts: Seq<Act>) -> (Self, Seq<Act>) {
        if turn is Lock && self.known_door() == Some(Door::Open) {
            (self, acts.push(Act::Refuse))
        } else {
            let (keeper, acts) = self.ends(Outcome::Replaced, acts);
            let sent = Sent { turn, by_rule: false, at: self.now, taken: None };
            (Memory { waiting_since: None, sent: Some(sent), ..keeper }, acts.push(Act::Move(turn)))
        }
    }

    pub(crate) open spec fn forgets(self, now: u64, acts: Seq<Act>) -> (Self, Seq<Act>) {
        let (keeper, acts) = self.ends(Outcome::Forgotten, acts);
        let good_at = if now < self.good_at {
            now
        } else {
            self.good_at
        };
        (Memory { door: self.door.without(now), bolt: self.bolt.without(now), good_at, ..keeper }, acts)
    }

    pub(crate) open spec fn ends(self, outcome: Outcome, acts: Seq<Act>) -> (Self, Seq<Act>) {
        if self.sent is Some {
            let failed = self.failed || self.sent->0.fails(outcome);
            (Memory { sent: None, failed, ..self }, acts.push(Act::End(outcome)))
        } else {
            (self, acts)
        }
    }

    pub(crate) open spec fn leans(self) -> Self {
        let is_out_in_open_door = self.known_door() == Some(Door::Open) && self.known_bolt() == Some(Bolt::Locked);
        Memory { may_lean: self.known_bolt() != Some(Bolt::Unlocked) && (self.may_lean || is_out_in_open_door), ..self }
    }

    pub(crate) open spec fn counts_time(self, passed: int, was_locked: bool) -> Self {
        let keeper = self.leans();
        let locked_for = if was_locked && keeper.known_locked() && !self.failed {
            added(self.locked_for, passed)
        } else {
            0
        };
        let surely = keeper.known_locked() && locked_for >= self.limits.believe_after;
        let not_locked_for = if surely {
            0
        } else {
            added(self.not_locked_for, passed)
        };
        Memory { locked_for, not_locked_for, in_vain: self.failed || self.in_vain && !surely, ..keeper }
    }

    pub(crate) open spec fn waits(self) -> Self {
        let waiting_since = if self.known_door() == Some(Door::Closed) && self.known_bolt() == Some(Bolt::Unlocked) {
            match self.waiting_since {
                Some(since) => Some(since),
                None => Some(self.now),
            }
        } else {
            None
        };
        Memory { waiting_since, ..self }
    }

    /// What the lock says about this order.
    pub(crate) open spec fn answer(self, sent: Sent) -> Option<Bolt> {
        if sent.by_rule || (sent.taken matches Some(taken) && self.bolt.at > taken) {
            self.known_bolt()
        } else {
            None
        }
    }

    pub(crate) open spec fn is_over(self, sent: Sent) -> Option<Outcome> {
        let answer = self.answer(sent);
        let door = self.known_door();
        if answer == Some(goal(sent.turn)) {
            Some(Outcome::Done)
        } else if answer == Some(Bolt::Jammed) {
            Some(Outcome::Jammed)
        } else if sent.turn is Lock && door == Some(Door::Open) {
            Some(Outcome::DoorNotClosed)
        } else if sent.turn is Lock && sent.by_rule && door != Some(Door::Closed) {
            Some(Outcome::DoorNotClosed)
        } else if passed(sent.at, self.now) >= self.limits.confirm_within {
            Some(Outcome::NotConfirmed)
        } else {
            None
        }
    }

    pub(crate) open spec fn looks_after_order(self, acts: Seq<Act>) -> (Self, Seq<Act>) {
        if self.sent is Some && self.is_over(self.sent->0) is Some {
            self.ends(self.is_over(self.sent->0)->0, acts)
        } else {
            (self, acts)
        }
    }

    pub(crate) open spec fn counts_tries(self) -> Self {
        let keeper = if self.known_bolt() == Some(Bolt::Locked) {
            self.is_good(self.bolt.at)
        } else {
            self
        };
        let keeper = if self.known_door() == Some(Door::Open) {
            keeper.is_good(self.door.at)
        } else {
            keeper
        };
        let keeper = if self.known_bolt() == Some(Bolt::Jammed) {
            keeper.jams()
        } else {
            keeper
        };
        if keeper.sent is None && keeper.tries >= keeper.limits.tries && keeper.alert is None {
            Memory { alert: Some(Alert::NotLocking), ..keeper }
        } else {
            keeper
        }
    }

    pub(crate) open spec fn is_good(self, at: u64) -> Self {
        let good_at = if at > self.good_at {
            at
        } else {
            self.good_at
        };
        Memory { tries: 0, alert: None, good_at, ..self }
    }

    pub(crate) open spec fn jams(self) -> Self {
        Memory { tries: self.limits.tries, alert: Some(Alert::Jammed), ..self }
    }

    pub(crate) open spec fn may_lock(self) -> bool {
        &&& self.limits.delay matches Some(delay) && self.waiting_since matches Some(since) && passed(since, self.now) >= delay
        &&& self.sent is None && self.tries < self.limits.tries
    }

    pub(crate) open spec fn locks(self, acts: Seq<Act>) -> (Self, Seq<Act>) {
        if self.may_lock() {
            let sent = Sent { turn: Turn::Lock, by_rule: true, at: self.now, taken: None };
            (Memory { tries: (self.tries + 1) as u8, sent: Some(sent), ..self }, acts.push(Act::Move(Turn::Lock)))
        } else {
            (self, acts)
        }
    }
}

impl Sent {
    pub(crate) open spec fn fails(self, outcome: Outcome) -> bool {
        self.turn is Lock && !self.by_rule && !(outcome is Done) && !(outcome is Replaced)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// What is remembered agrees with the history
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    pub(crate) open spec fn plus(self, moment: Moment) -> History {
        History { limits: self.limits, moments: self.moments.push(moment) }
    }

    /// All that auto-lock waits for, but the time.
    pub(crate) open spec fn is_calm_since(self, s: int) -> bool {
        &&& 0 <= s <= self.end()
        &&& self.closed_since(s) && self.unlocked_since(s) && self.no_person_since(s)
        &&& self.no_word_against_closed(s) && self.no_word_against_unlocked(s)
    }
}

impl<T: Copy> Latest<T> {
    pub(crate) open spec fn agrees(self, report: spec_fn(Event) -> Option<Report<T>>, history: History) -> bool {
        &&& exists|i: int| #[trigger]
            history.newest(report, i) && history.news(report, i) == Some(Report { value: self.value, at: self.at })
        &&& self.at <= history.now()
    }

    /// The same after one more moment.
    pub(crate) open spec fn next(self, report: spec_fn(Event) -> Option<Report<T>>, before: int, now: u64, event: Event) -> Self {
        let latest = if now < before || event is Forget {
            self.without(now)
        } else {
            self
        };
        match report(event) {
            Some(report) => latest.with(now, report),
            None => latest,
        }
    }
}

impl Memory {
    pub(crate) open spec fn agrees(self) -> bool {
        let history = self.history@;
        &&& history.moments.len() > 0 && history.limits == self.limits && history.now() == self.now
        &&& self.sensors_agree(history)
        &&& self.order_agrees(history)
        &&& self.taken_agrees(history) && self.order_is_open()
        &&& self.waiting_agrees(history)
        &&& self.tries_agree(history)
        &&& self.time_agrees(history)
    }

    pub(crate) open spec fn order_agrees(self, history: History) -> bool {
        &&& self.sent_agrees(history)
        &&& self.sent is Some && self.sent->0.by_rule ==> {
            &&& self.sent->0.turn is Lock && history.closed_since(history.on_its_way()->0.given)
            &&& history.no_word_against_closed(history.on_its_way()->0.given)
        }
    }

    /// The order on its way, when it was given, and when its driver took it.
    pub(crate) open spec fn sent_agrees(self, history: History) -> bool {
        let order = history.on_its_way()->0;
        &&& self.sent is Some <==> history.on_its_way() is Some
        &&& self.sent matches Some(sent) ==> {
            &&& sent.turn == order.turn && sent.by_rule == order.by_rule
            &&& 0 <= order.given <= history.end() && history.moments[order.given].now == sent.at
            &&& sent.taken matches Some(taken) ==> exists|t: int| #[trigger]
                history.was_taken(order, t) && history.moments[t].now == taken
        }
    }

    /// It remembers the first time that the driver took it.
    pub(crate) open spec fn taken_agrees(self, history: History) -> bool {
        self.sent matches Some(sent) ==> forall|t: int| #[trigger]
            history.was_taken(history.on_its_way()->0, t) ==> (sent.taken matches Some(taken) && taken <= history.moments[t].now)
    }

    /// Nothing has ended it yet: no answer, and no open door for one that locks.
    pub(crate) open spec fn order_is_open(self) -> bool {
        self.sent matches Some(sent) ==> {
            &&& sent.at <= self.now && (sent.taken matches Some(taken) ==> taken <= self.now)
            &&& self.answer(sent) != Some(goal(sent.turn)) && self.answer(sent) != Some(Bolt::Jammed)
            &&& sent.turn is Lock ==> self.known_door() != Some(Door::Open)
        }
    }

    pub(crate) open spec fn waiting_agrees(self, history: History) -> bool {
        &&& self.waiting_since matches Some(since) ==> since <= self.now && exists|s: int| #[trigger]
            history.is_calm_since(s) && history.moments[s].now == since
        &&& forall|s: int| #[trigger]
            history.is_calm_since(s) ==> (self.waiting_since matches Some(since) && since <= history.moments[s].now)
    }

    pub(crate) open spec fn tries_agree(self, history: History) -> bool {
        &&& self.good_at == history.good_at() && self.good_at <= self.now
        &&& self.alert == history.alert()
        &&& self.tries == if history.jammed() {
            self.limits.tries as int
        } else {
            history.rule_orders()
        }
        &&& 0 <= history.rule_orders() <= self.limits.tries
    }

    pub(crate) open spec fn time_agrees(self, history: History) -> bool {
        &&& self.failed == history.a_lock_failed() && self.in_vain == history.was_asked_in_vain()
        &&& self.may_lean == history.may_lean_on_bolt() && self.unlock_taken == history.unlock_taken()
        &&& 0 <= history.locked_for() && self.locked_for == capped(history.locked_for())
        &&& 0 <= history.not_locked_for() && self.not_locked_for == capped(history.not_locked_for())
    }

    pub(crate) open spec fn sensors_agree(self, history: History) -> bool {
        &&& self.door.max_age == self.limits.door_max_age && self.door.agrees(about_door(), history)
        &&& self.bolt.max_age == self.limits.bolt_max_age && self.bolt.agrees(about_bolt(), history)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// One more moment
// ---------------------------------------------------------------------------------------------------------------------------
proof fn earlier_moments_stay(history: History, moment: Moment)
    requires
        history.moments.len() > 0,
    ensures
        forall|n: int| 0 <= n <= history.end() ==> #[trigger] history.plus(moment).until(n) == history.until(n),
        history.until(history.end()) == history,
        history.plus(moment).until(history.end() + 1) == history.plus(moment),
        history.plus(moment).before() == history,
{
    let next = history.plus(moment);
    assert forall|n: int| 0 <= n <= history.end() implies #[trigger] next.until(n) == history.until(n) by {
        assert(next.moments.take(n + 1) =~= history.moments.take(n + 1));
    }
    assert(history.moments.take(history.end() + 1) =~= history.moments);
    assert(next.moments.take(next.end() + 1) =~= next.moments);
}

proof fn only_one_is_newest<T>(history: History, report: spec_fn(Event) -> Option<Report<T>>, i: int, j: int)
    requires
        history.newest(report, i),
        history.newest(report, j),
    ensures
        i == j,
{
    assert(history.one_clock(i) && history.one_clock(j));
}

/// What `known` says, in terms of what is remembered.
proof fn known_is_remembered<T: Copy>(latest: Latest<T>, report: spec_fn(Event) -> Option<Report<T>>, history: History)
    requires
        latest.agrees(report, history),
    ensures
        forall|time: int, state: T| #[trigger]
            history.known(report, latest.max_age, time, state) <==> latest.says(time) == Some(state),
        history.newest_at(report) == latest.at,
{
    let i = choose|i: int| #[trigger]
        history.newest(report, i) && history.news(report, i) == Some(Report { value: latest.value, at: latest.at });
    assert forall|j: int| #[trigger] history.newest(report, j) implies j == i by {
        only_one_is_newest(history, report, i, j);
    }
}

proof fn sensor_agrees_next<T: Copy>(
    latest: Latest<T>,
    report: spec_fn(Event) -> Option<Report<T>>,
    history: History,
    moment: Moment,
)
    requires
        history.moments.len() > 0,
        latest.agrees(report, history),
        moment.event is Forget ==> report(moment.event) is None,
    ensures
        latest.next(report, history.now(), moment.now, moment.event).agrees(report, history.plus(moment)),
{
    let i = choose|i: int| #[trigger]
        history.newest(report, i) && history.news(report, i) == Some(Report { value: latest.value, at: latest.at });
    let next = history.plus(moment);
    let last = next.end();
    let new = latest.next(report, history.now(), moment.now, moment.event);
    assert forall|j: int| 0 <= j < last implies #[trigger] next.went_back(j) == history.went_back(j) by {}
    assert forall|j: int| 0 <= j < last implies #[trigger] next.news(report, j) == history.news(report, j) by {
        assert(next.went_back(j) == history.went_back(j));
    }
    assert(next.went_back(last) == (moment.now < history.now()));
    if !next.went_back(last) {
        assert forall|j: int| 0 <= j < last && next.one_clock(j) implies history.one_clock(j) by {
            assert forall|c: int| j < c <= history.end() implies !#[trigger] history.went_back(c) by {
                assert(!next.went_back(c));
            }
        }
    }
    assert forall|j: int| 0 <= j < last && next.one_clock(j) implies !next.went_back(last) by {}
    match next.news(report, last) {
        Some(news) if next.went_back(last) || news.at >= latest.at => {
            assert(next.newest(report, last));
            assert(news == (Report { value: new.value, at: new.at }));
        },
        _ => {
            assert(next.newest(report, i));
        },
    }
}

impl Memory {
    pub(crate) proof fn starts_sound(self)
        requires
            self.history@ == (History {
                limits: self.limits,
                moments: seq![Moment { now: self.now, event: Event::Forget, acts: seq![] }],
            }),
            self.door == (Latest { value: None::<Door>, at: self.now, max_age: self.limits.door_max_age }),
            self.bolt == (Latest { value: None::<Bolt>, at: self.now, max_age: self.limits.bolt_max_age }),
            self.waiting_since is None && self.sent is None && self.tries == 0 && self.alert is None && self.good_at == self.now,
            self.locked_for == 0 && self.not_locked_for == 0 && !self.failed && !self.in_vain && !self.may_lean,
            self.unlock_taken is None,
        ensures
            self.agrees(),
            self.history@.keeps_every_promise(),
    {
        let history = self.history@;
        assert(history.newest(about_door(), 0));
        assert(history.newest(about_bolt(), 0));
        assert(history.news(about_door(), 0) == Some(Report { value: self.door.value, at: self.door.at }));
        assert(history.news(about_bolt(), 0) == Some(Report { value: self.bolt.value, at: self.bolt.at }));
        assert(self.sensors_agree(history));
        known_is_remembered(self.door, about_door(), history);
        known_is_remembered(self.bolt, about_bolt(), history);
        assert(history.moments.take(1) =~= history.moments);
        assert(history.before().order_after(history.before().last().acts.len() as int) is None);
        assert(history.on_its_way() is None);
        known_since_now(about_door(), self.door.max_age, history, Door::Closed);
        assert(forall|s: int| !#[trigger] history.is_calm_since(s));
        assert(history.until(0) == history);
        assert(forall|j: int| !#[trigger] history.jammed_at(j));
        assert(forall|j: int| !#[trigger] history.gave_up_at(j));
        assert(history.before().rule_orders() == 0);
        assert(!has_rule_order(history.last()));
        assert(self.tries_agree(history));
        assert forall|s: int| !#[trigger] history.waited(s) by {
            assert(!history.is_calm_since(s));
        }
        assert(!history.a_lock_failed());
        assert(!history.bolt_known(history.now(), Bolt::Locked) && !history.before().may_lean_on_bolt());
        assert(!history.may_lean_on_bolt() && !history.is_locked(history.now()));
        assert(history.before().unlock_taken() is None);
        assert(history.before().not_locked_for() == 0 && !history.before().was_asked_in_vain());
        assert(history.not_locked_for() == 0 && !history.was_asked_in_vain());
        assert(self.time_agrees(history));
        history.follows_11();
    }

    pub(crate) proof fn knows_the_door(self)
        ensures
            self.agrees() ==> forall|time: int, state: Door| #[trigger]
                self.history@.door_known(time, state) <==> self.door.says(time) == Some(state),
    {
        if self.agrees() {
            known_is_remembered(self.door, about_door(), self.history@);
        }
    }

    pub(crate) proof fn knows_the_bolt(self)
        ensures
            self.agrees() ==> forall|time: int, state: Bolt| #[trigger]
                self.history@.bolt_known(time, state) <==> self.bolt.says(time) == Some(state),
            self.agrees() ==> self.history@.newest_at(about_bolt()) == self.bolt.at,
    {
        if self.agrees() {
            known_is_remembered(self.bolt, about_bolt(), self.history@);
        }
    }

    /// A step, with the history that belongs to it.
    pub(crate) open spec fn after(self, now: u64, event: Event) -> Self {
        let (keeper, acts) = self.steps(now, event);
        Memory { history: Ghost(self.history@.plus(Moment { now, event, acts })), ..keeper }
    }

    pub(crate) proof fn stays_sound(self, now: u64, event: Event)
        ensures
            self.agrees() ==> self.after(now, event).agrees() && self.after(now, event).history@.keeps_every_promise(),
    {
        if self.agrees() {
            self.stays(now, event);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The order on its way
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// The acts so far in the last moment were right: promises 1, 4, 5 and 9.
    pub(crate) open spec fn act_is_right(self, k: int, seen: Seen) -> bool {
        match self.last().acts[k] {
            Act::Move(turn) => {
                &&& self.order_after(k) is None
                &&& turn is Unlock ==> self.last().event == Event::Person(Turn::Unlock) && !is_rule_order(self.last(), k)
            },
            Act::End(outcome) => self.order_after(k) matches Some(order) && self.is_true(order, outcome, seen),
            Act::Refuse => true,
        }
    }

    /// There is a reason to end this order now, and it is this one.
    pub(crate) open spec fn is_true(self, order: Order, outcome: Outcome, seen: Seen) -> bool {
        match outcome {
            Outcome::Done => self.is_said(order, goal(order.turn), seen),
            Outcome::Jammed => self.is_said(order, Bolt::Jammed, seen),
            Outcome::NotConfirmed => self.now() - self.moments[order.given].now >= self.limits.confirm_within,
            Outcome::DoorNotClosed => order.turn is Lock && if order.by_rule {
                seen.door_was_not_closed && order.given < self.end() && !self.went_back(self.end())
            } else {
                seen.door == Some(Door::Open)
            },
            Outcome::Replaced => self.last().event is Person,
            Outcome::Forgotten => self.starts_over() && order.given < self.end(),
        }
    }

    pub(crate) open spec fn is_said(self, order: Order, state: Bolt, seen: Seen) -> bool {
        &&& seen.bolt == Some(state)
        &&& order.by_rule || exists|t: int| #[trigger] self.was_taken(order, t) && self.moments[t].now < seen.bolt_at
    }

    pub(crate) open spec fn acts_are_right(self, seen: Seen) -> bool {
        forall|k: int| 0 <= k < self.last().acts.len() ==> #[trigger] self.act_is_right(k, seen)
    }
}

/// What is known after the event.
pub(crate) ghost struct Seen {
    pub(crate) door: Option<Door>,
    pub(crate) bolt: Option<Bolt>,
    pub(crate) bolt_at: u64,
    /// It wasn't known to be closed just before the event or after it, or the event says otherwise.
    pub(crate) door_was_not_closed: bool,
}

impl Memory {
    pub(crate) open spec fn seen(self, now: u64, event: Event) -> Seen {
        let door = self.door.next(about_door(), self.now as int, now, event);
        let bolt = self.bolt.next(about_bolt(), self.now as int, now, event);
        Seen {
            door: door.says(now as int),
            bolt: bolt.says(now as int),
            bolt_at: bolt.at,
            door_was_not_closed: self.door.says(now as int) != Some(Door::Closed) || door.says(now as int) != Some(
                Door::Closed,
            ) || (event matches Event::Door(report) && !(report.value is Closed)),
        }
    }
}

/// One more act changes nothing about the ones before.
proof fn one_more_act(before: History, now: u64, event: Event, acts: Seq<Act>, act: Act, seen: Seen)
    requires
        before.moments.len() > 0,
    ensures
        ({
            let old = before.plus(Moment { now, event, acts });
            let new = before.plus(Moment { now, event, acts: acts.push(act) });
            &&& forall|k: int| k <= acts.len() ==> #[trigger] new.order_after(k) == old.order_after(k)
            &&& forall|k: int| k < acts.len() ==> #[trigger] is_rule_order(new.last(), k) == is_rule_order(old.last(), k)
            &&& new.on_its_way() == match act {
                Act::Move(turn) => Some(
                    Order { turn, by_rule: is_rule_order(new.last(), acts.len() as int), given: new.end() },
                ),
                Act::End(_) => None,
                Act::Refuse => old.on_its_way(),
            }
            &&& old.acts_are_right(seen) ==> forall|k: int| 0 <= k < acts.len() ==> #[trigger] new.act_is_right(k, seen)
        }),
{
    let old = before.plus(Moment { now, event, acts });
    let new = before.plus(Moment { now, event, acts: acts.push(act) });
    earlier_moments_stay(before, old.last());
    earlier_moments_stay(before, new.last());
    assert forall|k: int| k < acts.len() implies #[trigger] is_rule_order(new.last(), k) == is_rule_order(old.last(), k) by {
        same_rule_order(old.last(), new.last(), k);
    }
    assert forall|k: int| k <= acts.len() implies #[trigger] new.order_after(k) == old.order_after(k) by {
        same_order(old, new, k);
    }
    let last = acts.len() as int;
    last_act_counts(new, last + 1);
    assert(new.last().acts[last] == act);
    assert(new.order_after(last) == old.order_after(last));
    if old.acts_are_right(seen) {
        assert forall|k: int| 0 <= k < acts.len() implies #[trigger] new.act_is_right(k, seen) by {
            assert(old.act_is_right(k, seen));
            assert(new.last().acts[k] == old.last().acts[k]);
            if let Act::End(outcome) = old.last().acts[k] {
                order_was_given(old, k);
                still_true(old, new, old.order_after(k)->0, outcome, seen);
            }
        }
    }
}

proof fn last_act_counts(history: History, k: int)
    requires
        history.moments.len() > 0 && k > 0,
    ensures
        history.order_after(k) == match history.last().acts[k - 1] {
            Act::Move(turn) => Some(
                Order { turn, by_rule: is_rule_order(history.last(), k - 1), given: history.end() },
            ),
            Act::End(_) => None,
            Act::Refuse => history.order_after(k - 1),
        },
{
}

proof fn same_rule_order(old: Moment, new: Moment, k: int)
    requires
        k < old.acts.len() && k < new.acts.len(),
        forall|l: int| 0 <= l <= k ==> #[trigger] new.acts[l] == old.acts[l],
        old.event == new.event,
    ensures
        is_rule_order(new, k) == is_rule_order(old, k),
        is_person_order(new, k) == is_person_order(old, k),
{
    if 0 <= k {
        assert(new.acts[k] == old.acts[k]);
    }
    assert forall|l: int| 0 <= l < k implies (#[trigger] old.acts[l] is Move) == (new.acts[l] is Move) by {
        assert(new.acts[l] == old.acts[l]);
    }
    if is_person_order(old, k) {
        assert forall|l: int| 0 <= l < k implies !(#[trigger] new.acts[l] is Move) by {
            assert(!(old.acts[l] is Move));
        }
    }
}

proof fn same_order(old: History, new: History, k: int)
    requires
        old.moments.len() > 0 && new.moments.len() == old.moments.len() && old.before() == new.before(),
        k <= old.last().acts.len() <= new.last().acts.len(),
        forall|l: int| 0 <= l < k ==> #[trigger] new.last().acts[l] == old.last().acts[l],
        old.last().event == new.last().event,
    ensures
        new.order_after(k) == old.order_after(k),
    decreases k,
{
    if k > 0 {
        same_order(old, new, k - 1);
        same_rule_order(old.last(), new.last(), k - 1);
    }
}

/// A reason stays true, whatever else is done in that moment.
proof fn still_true(old: History, new: History, order: Order, outcome: Outcome, seen: Seen)
    requires
        old.is_true(order, outcome, seen),
        0 <= order.given <= old.end(),
        same_events(old, new),
    ensures
        new.is_true(order, outcome, seen),
{
    assert(new.moments[order.given].now == old.moments[order.given].now);
    assert(new.moments[new.end()].now == old.moments[old.end()].now);
    assert(new.went_back(new.end()) == old.went_back(old.end())) by {
        if old.end() > 0 {
            assert(new.moments[old.end() - 1].now == old.moments[old.end() - 1].now);
        }
    }
    assert forall|t: int| #[trigger] old.was_taken(order, t) implies new.was_taken(order, t) && new.moments[t].now
        == old.moments[t].now by {
        assert(new.moments[t].event == old.moments[t].event);
    }
}

/// Only the acts of the last moment differ.
pub(crate) open spec fn same_events(old: History, new: History) -> bool {
    &&& old.limits == new.limits && old.moments.len() == new.moments.len() && old.moments.len() > 0
    &&& forall|j: int| 0 <= j <= old.end() ==> {
        &&& (#[trigger] new.moments[j]).now == old.moments[j].now
        &&& new.moments[j].event == old.moments[j].event
    }
}

proof fn sent_still_agrees(keeper: Memory, old: History, new: History)
    requires
        old.moments.len() > 0,
        keeper.sent_agrees(old),
        old.moments.len() <= new.moments.len(),
        new.on_its_way() == old.on_its_way(),
        forall|j: int| 0 <= j <= old.end() ==> {
            &&& (#[trigger] new.moments[j]).now == old.moments[j].now
            &&& new.moments[j].event == old.moments[j].event
        },
    ensures
        keeper.sent_agrees(new),
{
    if keeper.sent is Some {
        let order = old.on_its_way()->0;
        assert(new.moments[order.given].now == old.moments[order.given].now);
        assert forall|t: int| #[trigger] old.was_taken(order, t) implies new.was_taken(order, t) && new.moments[t].now
            == old.moments[t].now by {
            assert(new.moments[t].event == old.moments[t].event);
        }
    }
}

/// An end is one more act, and only a person's order to lock can fail by it.
proof fn fails_next(before: History, now: u64, event: Event, acts: Seq<Act>, act: Act, seen: Seen)
    requires
        before.moments.len() > 0,
    ensures
        ({
            let old = before.plus(Moment { now, event, acts });
            let new = before.plus(Moment { now, event, acts: acts.push(act) });
            new.a_lock_failed() <==> old.a_lock_failed() || (act matches Act::End(outcome) && old.on_its_way() matches Some(order)
                && fails_to_lock(order, outcome))
        }),
{
    let old = before.plus(Moment { now, event, acts });
    let new = before.plus(Moment { now, event, acts: acts.push(act) });
    let last = acts.len() as int;
    one_more_act(before, now, event, acts, act, seen);
    assert(new.last().acts[last] == act && new.order_after(last) == old.on_its_way());
    assert forall|k: int, order: Order, outcome: Outcome| k < last implies #[trigger] new.ends(k, order, outcome) == old.ends(
        k,
        order,
        outcome,
    ) by {
        if 0 <= k {
            assert(new.last().acts[k] == old.last().acts[k]);
            assert(new.order_after(k) == old.order_after(k));
        }
    }
    if old.a_lock_failed() {
        let (k, order, outcome) = choose|k: int, order: Order, outcome: Outcome| #[trigger]
            old.ends(k, order, outcome) && fails_to_lock(order, outcome);
        assert(new.ends(k, order, outcome));
    }
    if act matches Act::End(outcome) && old.on_its_way() matches Some(order) && fails_to_lock(order, outcome) {
        assert(new.ends(last, old.on_its_way()->0, act->End_0));
    }
    if new.a_lock_failed() {
        let (k, order, outcome) = choose|k: int, order: Order, outcome: Outcome| #[trigger]
            new.ends(k, order, outcome) && fails_to_lock(order, outcome);
        if k < last {
            assert(old.ends(k, order, outcome));
        }
    }
}

impl Memory {
    /// When the order is over, there is a reason, and it is that one.
    proof fn reasons_are_true(self, history: History, seen: Seen)
        requires
            history.moments.len() > 0 && history.now() == self.now && history.limits == self.limits,
            self.sent_agrees(history),
            self.sent is Some && self.sent->0.at <= self.now,
            self.sees(history, seen),
        ensures
            self.is_over(self.sent->0) matches Some(outcome) ==> history.is_true(history.on_its_way()->0, outcome, seen),
    {
        let sent = self.sent->0;
        let order = history.on_its_way()->0;
        if self.answer(sent) is Some && !sent.by_rule {
            let t = choose|t: int| #[trigger] history.was_taken(order, t) && history.moments[t].now == sent.taken->0;
            assert(history.was_taken(order, t) && history.moments[t].now < self.bolt.at);
        }
    }

    /// What is seen after the event is what is remembered then.
    pub(crate) open spec fn sees(self, history: History, seen: Seen) -> bool {
        &&& seen.door == self.known_door() && seen.bolt == self.known_bolt() && seen.bolt_at == self.bolt.at
        &&& self.known_door() != Some(Door::Closed) ==> seen.door_was_not_closed
        &&& self.sent is Some && self.sent->0.by_rule ==> {
            &&& history.on_its_way()->0.given < history.end()
            &&& !history.went_back(history.end())
        }
    }
}

/// In the middle of a step: the order on its way agrees with the acts so far, and those were right.
pub(crate) open spec fn so_far(
    keeper: Memory,
    before: History,
    now: u64,
    event: Event,
    acts: Seq<Act>,
    seen: Seen,
) -> bool {
    let history = before.plus(Moment { now, event, acts });
    &&& keeper.sent_agrees(history)
    &&& history.acts_are_right(seen)
    &&& keeper.failed == history.a_lock_failed()
}

proof fn ends_right(keeper: Memory, before: History, now: u64, event: Event, acts: Seq<Act>, outcome: Outcome, seen: Seen)
    requires
        before.moments.len() > 0,
        so_far(keeper, before, now, event, acts, seen),
        ({
            let history = before.plus(Moment { now, event, acts });
            keeper.sent is Some ==> history.is_true(history.on_its_way()->0, outcome, seen)
        }),
    ensures
        ({
            let (after, now_acts) = keeper.ends(outcome, acts);
            so_far(after, before, now, event, now_acts, seen)
        }),
{
    if keeper.sent is Some {
        let old = before.plus(Moment { now, event, acts });
        let new = before.plus(Moment { now, event, acts: acts.push(Act::End(outcome)) });
        one_more_act(before, now, event, acts, Act::End(outcome), seen);
        fails_next(before, now, event, acts, Act::End(outcome), seen);
        still_true(old, new, old.on_its_way()->0, outcome, seen);
        assert(new.act_is_right(acts.len() as int, seen));
    }
}

proof fn moves_right(keeper: Memory, before: History, now: u64, event: Event, acts: Seq<Act>, sent: Sent, seen: Seen)
    requires
        before.moments.len() > 0,
        so_far(keeper, before, now, event, acts, seen),
        keeper.sent is None && sent.at == now && sent.taken is None,
        sent.by_rule == is_rule_order(Moment { now, event, acts: acts.push(Act::Move(sent.turn)) }, acts.len() as int),
        sent.turn is Unlock ==> event == Event::Person(Turn::Unlock) && !sent.by_rule,
    ensures
        so_far(Memory { sent: Some(sent), ..keeper }, before, now, event, acts.push(Act::Move(sent.turn)), seen),
{
    let new = before.plus(Moment { now, event, acts: acts.push(Act::Move(sent.turn)) });
    one_more_act(before, now, event, acts, Act::Move(sent.turn), seen);
    fails_next(before, now, event, acts, Act::Move(sent.turn), seen);
    assert(new.act_is_right(acts.len() as int, seen));
}

/// Whoever asked got an answer, only somebody who wants to lock an open door gets a no, and an order was replaced by the next.
pub(crate) open spec fn has_answer(moment: Moment, is_open: bool) -> bool {
    &&& moment.event is Person ==> {
        ||| exists|k: int| #[trigger] is_person_order(moment, k)
        ||| exists|k: int| 0 <= k < moment.acts.len() && #[trigger] moment.acts[k] is Refuse
    }
    &&& forall|k: int|
        0 <= k < moment.acts.len() && #[trigger] moment.acts[k] is Refuse ==> moment.event == Event::Person(Turn::Lock) && is_open
    &&& forall|k: int|
        0 <= k < moment.acts.len() && #[trigger] moment.acts[k] == Act::End(Outcome::Replaced) ==> exists|j: int|
            k < j && #[trigger] is_person_order(moment, j)
}

/// One more act of another kind changes nothing about that.
proof fn keeps_answer(now: u64, event: Event, acts: Seq<Act>, act: Act, is_open: bool)
    requires
        has_answer(Moment { now, event, acts }, is_open),
        !(act is Refuse) && act != Act::End(Outcome::Replaced),
    ensures
        has_answer(Moment { now, event, acts: acts.push(act) }, is_open),
{
    let old = Moment { now, event, acts };
    let new = Moment { now, event, acts: acts.push(act) };
    assert forall|k: int| #[trigger] is_person_order(old, k) implies is_person_order(new, k) by {
        same_rule_order(old, new, k);
    }
    if event is Person && !(exists|k: int| #[trigger] is_person_order(old, k)) {
        let k = choose|k: int| 0 <= k < acts.len() && #[trigger] acts[k] is Refuse;
        assert(new.acts[k] is Refuse);
    }
    assert forall|k: int| 0 <= k < new.acts.len() && #[trigger] new.acts[k] is Refuse implies event == Event::Person(
        Turn::Lock,
    ) && is_open by {
        assert(old.acts[k] is Refuse);
    }
    assert forall|k: int| 0 <= k < new.acts.len() && #[trigger] new.acts[k] == Act::End(Outcome::Replaced) implies exists|
        j: int,
    | k < j && #[trigger] is_person_order(new, j) by {
        assert(old.acts[k] == Act::End(Outcome::Replaced));
        let j = choose|j: int| k < j && #[trigger] is_person_order(old, j);
        assert(is_person_order(new, j));
    }
}

pub(crate) open spec fn has_move(acts: Seq<Act>) -> bool {
    exists|l: int| 0 <= l < acts.len() && #[trigger] acts[l] is Move
}

/// Before the event: only what ended for a reason of the time alone.
pub(crate) open spec fn only_ends(acts: Seq<Act>) -> bool {
    forall|k: int| 0 <= k < acts.len() ==> #[trigger] acts[k] is End && acts[k] != Act::End(Outcome::Replaced)
}

impl Memory {
    /// Up to the event.
    proof fn starts_right(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let (keeper, acts) = self.starts(now);
                let (keeper, acts) = keeper.waits().looks_after_order(acts);
                &&& so_far(keeper, self.history@, now, event, acts, self.seen(now, event))
                &&& only_ends(acts)
                &&& keeper.sent is Some ==> {
                    let history = self.history@.plus(Moment { now, event, acts });
                    &&& history.on_its_way()->0.given < history.end() && !history.went_back(history.end())
                    &&& keeper.sent->0.at <= now
                }
            }),
    {
        let before = self.history@;
        let seen = self.seen(now, event);
        let none: Seq<Act> = seq![];
        let empty = before.plus(Moment { now, event, acts: none });
        earlier_moments_stay(before, empty.last());
        assert(empty.on_its_way() == before.on_its_way());
        assert(empty.went_back(empty.end()) == (now < self.now));
        let fresh = self.fresh();
        sent_still_agrees(fresh, before, empty);
        assert(!empty.a_lock_failed());
        assert(so_far(fresh, before, now, event, none, seen));
        let (one, acts) = self.starts(now);
        if now < self.now {
            ends_right(fresh, before, now, event, none, Outcome::Forgotten, seen);
        } else {
            let two = one.waits();
            if two.sent is Some && two.is_over(two.sent->0) is Some {
                let outcome = two.is_over(two.sent->0)->0;
                // What is known just before the event was known after the one before, and then the order went on.
                assert(two.known_bolt() is Some ==> two.known_bolt() == self.known_bolt());
                assert(two.known_door() is Some ==> two.known_door() == self.known_door());
                assert(outcome is DoorNotClosed || outcome is NotConfirmed);
                assert(empty.moments[before.on_its_way()->0.given].now == self.sent->0.at);
                ends_right(two, before, now, event, none, outcome, seen);
            }
        }
    }

    /// The event.
    proof fn hears_right(self, before: History, now: u64, event: Event, acts: Seq<Act>, seen: Seen)
        requires
            before.moments.len() > 0,
            self.now == now,
            so_far(self, before, now, event, acts, seen),
            only_ends(acts),
            event matches Event::Door(report) && !(report.value is Closed) ==> seen.door_was_not_closed,
            self.order_agrees_on_turns(),
            self.sent is Some ==> {
                let history = before.plus(Moment { now, event, acts });
                &&& history.on_its_way()->0.given < history.end() && !history.went_back(history.end())
                &&& self.sent->0.at <= now
            },
        ensures
            ({
                let (keeper, new) = self.hears(now, event, acts);
                let history = before.plus(Moment { now, event, acts: new });
                &&& so_far(keeper, before, now, event, new, seen)
                &&& event is Person ==> has_move(new) || keeper.known_door() == Some(Door::Open)
                &&& forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: new }, k)
                &&& has_answer(Moment { now, event, acts: new }, keeper.known_door() == Some(Door::Open))
                &&& keeper.sent is Some ==> keeper.sent->0.at <= now
                &&& keeper.sent is Some && keeper.sent->0.by_rule ==> {
                    &&& history.on_its_way()->0.given < history.end()
                    &&& !history.went_back(history.end())
                }
            }),
    {
        let old = before.plus(Moment { now, event, acts });
        earlier_moments_stay(before, old.last());
        assert(!has_move(acts));
        match event {
            Event::Person(turn) => {
                if turn is Lock && self.known_door() == Some(Door::Open) {
                    one_more_act(before, now, event, acts, Act::Refuse, seen);
                    fails_next(before, now, event, acts, Act::Refuse, seen);
                    let new = acts.push(Act::Refuse);
                    let history = before.plus(Moment { now, event, acts: new });
                    assert(history.act_is_right(acts.len() as int, seen));
                    sent_still_agrees(self, old, history);
                    assert(forall|l: int| 0 <= l < acts.len() ==> new[l] == acts[l]);
                    assert forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: new }, k) by {}
                    assert(new[acts.len() as int] is Refuse);
                } else {
                    ends_right(self, before, now, event, acts, Outcome::Replaced, seen);
                    let (keeper, ended) = self.ends(Outcome::Replaced, acts);
                    let sent = Sent { turn, by_rule: false, at: now, taken: None };
                    assert(!has_move(ended)) by {
                        assert(forall|l: int| 0 <= l < acts.len() ==> ended[l] == acts[l]);
                    }
                    let new = ended.push(Act::Move(turn));
                    assert forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: new }, k) by {
                        assert(forall|l: int| 0 <= l < ended.len() ==> new[l] == ended[l]);
                    }
                    moves_right(keeper, before, now, event, ended, sent, seen);
                    assert(new[ended.len() as int] is Move);
                    assert(is_person_order(Moment { now, event, acts: new }, ended.len() as int));
                }
            },
            Event::Taken => {
                let keeper = self.hears(now, event, acts).0;
                if self.sent is Some && self.sent->0.taken is None {
                    let order = old.on_its_way()->0;
                    assert(keeper.sent->0.taken == Some(now));
                    assert(old.was_taken(order, old.end()) && old.moments[old.end()].now == now);
                    assert(keeper.sent_agrees(old));
                } else {
                    assert(keeper.sent == self.sent && keeper.failed == self.failed);
                }
                assert(so_far(keeper, before, now, event, acts, seen));
            },
            Event::Forget => {
                ends_right(self, before, now, event, acts, Outcome::Forgotten, seen);
                let (keeper, new) = self.hears(now, event, acts);
                assert(so_far(keeper, before, now, event, new, seen));
            },
            Event::Door(report) => {
                if !(report.value is Closed) && self.sent is Some && self.sent->0.by_rule {
                    ends_right(self, before, now, event, acts, Outcome::DoorNotClosed, seen);
                }
                let (keeper, new) = self.hears(now, event, acts);
                assert(so_far(keeper, before, now, event, new, seen));
            },
            _ => {
                let (keeper, new) = self.hears(now, event, acts);
                assert(so_far(keeper, before, now, event, new, seen));
            },
        }
    }

    pub(crate) open spec fn order_agrees_on_turns(self) -> bool {
        self.sent is Some && self.sent->0.by_rule ==> self.sent->0.turn is Lock
    }

    /// After the event.
    proof fn finishes_right(self, before: History, now: u64, event: Event, acts: Seq<Act>, seen: Seen)
        requires
            before.moments.len() > 0 && before.limits == self.limits,
            self.now == now,
            so_far(self, before, now, event, acts, seen),
            self.sent is Some ==> self.sent->0.at <= now,
            self.sees(before.plus(Moment { now, event, acts }), seen),
            event is Person ==> has_move(acts) || self.known_door() == Some(Door::Open),
            forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts }, k),
            has_answer(Moment { now, event, acts }, self.known_door() == Some(Door::Open)),
        ensures
            ({
                let (four, ended) = self.waits().looks_after_order(acts);
                let five = four.counts_tries();
                let (keeper, new) = five.locks(ended);
                &&& so_far(keeper, before, now, event, new, seen)
                &&& has_rule_order(Moment { now, event, acts: new }) <==> five.may_lock()
                &&& forall|k: int| #[trigger] is_rule_order(Moment { now, event, acts: new }, k) ==> k == new.len() - 1
                &&& has_answer(Moment { now, event, acts: new }, self.known_door() == Some(Door::Open))
            }),
    {
        let old = before.plus(Moment { now, event, acts });
        let three = self.waits();
        if three.sent is Some && three.is_over(three.sent->0) is Some {
            three.reasons_are_true(old, seen);
            ends_right(three, before, now, event, acts, three.is_over(three.sent->0)->0, seen);
        }
        let (four, ended) = three.looks_after_order(acts);
        let five = four.counts_tries();
        let is_open = self.known_door() == Some(Door::Open);
        if ended.len() > acts.len() {
            one_more_act(before, now, event, acts, ended.last(), seen);
            keeps_answer(now, event, acts, ended.last(), is_open);
        }
        assert(forall|l: int| 0 <= l < acts.len() ==> ended[l] == acts[l]);
        assert forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: ended }, k) by {
            assert(!is_rule_order(Moment { now, event, acts }, k));
        }
        if five.may_lock() {
            let new = ended.push(Act::Move(Turn::Lock));
            if event is Person {
                let l = choose|l: int| 0 <= l < acts.len() && #[trigger] acts[l] is Move;
                assert(new[l] is Move);
            }
            assert(is_rule_order(Moment { now, event, acts: new }, ended.len() as int));
            keeps_answer(now, event, ended, Act::Move(Turn::Lock), is_open);
            assert forall|k: int| #[trigger] is_rule_order(Moment { now, event, acts: new }, k) implies k == new.len() - 1 by {
                if k < ended.len() {
                    same_rule_order(Moment { now, event, acts: ended }, Moment { now, event, acts: new }, k);
                }
            }
            moves_right(five, before, now, event, ended, Sent { turn: Turn::Lock, by_rule: true, at: now, taken: None }, seen);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// All the time
// ---------------------------------------------------------------------------------------------------------------------------
proof fn known_since_next<T: Copy>(
    latest: Latest<T>,
    report: spec_fn(Event) -> Option<Report<T>>,
    before: History,
    moment: Moment,
    s: int,
    state: T,
)
    requires
        before.moments.len() > 0,
        latest.agrees(report, before),
        0 <= s <= before.end(),
    ensures
        before.plus(moment).known_since(report, latest.max_age, s, state) <==> {
            &&& before.known_since(report, latest.max_age, s, state)
            &&& moment.now < before.now() || latest.says(moment.now as int) == Some(state)
            &&& before.plus(moment).known(report, latest.max_age, moment.now as int, state)
        },
{
    let next = before.plus(moment);
    let max_age = latest.max_age;
    let last = before.end();
    earlier_moments_stay(before, moment);
    known_is_remembered(latest, report, before);
    if next.known_since(report, max_age, s, state) {
        assert forall|n: int, time: int| s <= n <= last && #[trigger] before.passes(n, time) implies before.until(n).known(
            report,
            max_age,
            time,
            state,
        ) by {
            assert(next.passes(n, time));
        }
        assert(next.passes(next.end(), moment.now as int));
        if moment.now >= before.now() {
            assert(next.passes(last, moment.now as int));
        }
    }
    if before.known_since(report, max_age, s, state) && (moment.now < before.now() || latest.says(moment.now as int) == Some(
        state,
    )) && next.known(report, max_age, moment.now as int, state) {
        assert(before.passes(last, before.now()));
        assert forall|n: int, time: int| s <= n <= next.end() && #[trigger] next.passes(n, time) implies next.until(n).known(
            report,
            max_age,
            time,
            state,
        ) by {
            if n < last {
                assert(before.passes(n, time));
            } else if n == last {
                assert(latest.says(before.now()) == Some(state));
                assert(latest.says(time) == Some(state));
            }
        }
    }
}

proof fn known_since_now<T>(
    report: spec_fn(Event) -> Option<Report<T>>,
    max_age: u64,
    history: History,
    state: T,
)
    requires
        history.moments.len() > 0,
    ensures
        history.known_since(report, max_age, history.end(), state) <==> history.known(report, max_age, history.now(), state),
{
    assert(history.moments.take(history.end() + 1) =~= history.moments);
    assert(history.passes(history.end(), history.now()));
}

// ---------------------------------------------------------------------------------------------------------------------------
// The whole step
// ---------------------------------------------------------------------------------------------------------------------------
impl Memory {
    /// The keeper just before auto-lock decides.
    spec fn decides(self, now: u64, event: Event) -> Self {
        self.just_after(now, event).0.counts_tries()
    }

    spec fn same_sensors(self, other: Self) -> bool {
        self.now == other.now && self.limits == other.limits && self.door == other.door && self.bolt == other.bolt
    }

    proof fn only_events_change_sensors(self, acts: Seq<Act>)
        ensures
            self.waits().same_sensors(self),
            self.looks_after_order(acts).0.same_sensors(self),
            self.counts_tries().same_sensors(self),
            self.locks(acts).0.same_sensors(self),
    {
    }

    /// Counting the time changes nothing that the bolt's orders depend on.
    proof fn only_counts(self, passed: int, was_locked: bool)
        ensures
            ({
                let after = self.counts_time(passed, was_locked);
                &&& after.same_sensors(self) && after.same_tries(self)
                &&& after.sent == self.sent && after.failed == self.failed && after.waiting_since == self.waiting_since
                &&& after.unlock_taken == self.unlock_taken
            }),
    {
    }

    proof fn events_change_sensors(self, now: u64, event: Event, acts: Seq<Act>)
        requires
            self.now == now,
        ensures
            ({
                let keeper = self.hears(now, event, acts).0;
                &&& keeper.now == now && keeper.limits == self.limits
                &&& keeper.door == self.door.next(about_door(), now as int, now, event)
                &&& keeper.bolt == self.bolt.next(about_bolt(), now as int, now, event)
            }),
    {
    }

    /// What is known after a step, and just before auto-lock decides.
    proof fn sensors_next(self, now: u64, event: Event)
        ensures
            ({
                let keeper = self.after(now, event);
                &&& keeper.now == now && keeper.limits == self.limits
                &&& keeper.door == self.door.next(about_door(), self.now as int, now, event)
                &&& keeper.bolt == self.bolt.next(about_bolt(), self.now as int, now, event)
                &&& keeper.same_sensors(self.decides(now, event))
            }),
    {
        hide(Memory::waits);
        hide(Memory::looks_after_order);
        hide(Memory::hears);
        hide(Memory::counts_tries);
        hide(Memory::locks);
        hide(Memory::counts_time);
        let (one, acts) = self.starts(now);
        one.only_events_change_sensors(acts);
        one.waits().only_events_change_sensors(acts);
        let (two, acts) = one.waits().looks_after_order(acts);
        two.events_change_sensors(now, event, acts);
        let (three, acts) = two.hears(now, event, acts);
        three.only_events_change_sensors(acts);
        three.waits().only_events_change_sensors(acts);
        let (four, acts) = three.waits().looks_after_order(acts);
        four.only_events_change_sensors(acts);
        four.counts_tries().only_events_change_sensors(acts);
        let six = four.counts_tries().locks(acts).0;
        six.only_counts(passed(self.now, now), one.known_locked());
        assert(self.after(now, event).same_sensors(six));
    }

    proof fn sensors_stay(self, now: u64, event: Event, acts: Seq<Act>)
        requires
            self.agrees(),
        ensures
            self.after(now, event).sensors_agree(self.history@.plus(Moment { now, event, acts })),
    {
        hide(Memory::steps);
        let moment = Moment { now, event, acts };
        self.sensors_next(now, event);
        sensor_agrees_next(self.door, about_door(), self.history@, moment);
        sensor_agrees_next(self.bolt, about_bolt(), self.history@, moment);
    }

    proof fn order_stays(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                &&& after.sent_agrees(after.history@)
                &&& after.history@.acts_are_right(self.seen(now, event))
                &&& has_rule_order(after.history@.last()) <==> self.decides(now, event).may_lock()
                &&& forall|k: int, l: int| #[trigger]
                    is_rule_order(after.history@.last(), k) && #[trigger] is_rule_order(after.history@.last(), l) ==> k == l
                &&& has_answer(after.history@.last(), after.known_door() == Some(Door::Open))
                &&& after.failed == after.history@.a_lock_failed()
            }),
    {
        hide(History::known_since);
        hide(History::a_lock_failed);
        hide(History::door_known);
        hide(History::bolt_known);
        hide(Memory::is_over);
        hide(Memory::hears);
        hide(Memory::counts_tries);
        hide(Memory::locks);
        hide(Memory::counts_time);
        let (one, _) = self.starts(now);
        let (two, acts) = self.just_before(now);
        self.starts_right(now, event);
        assert(two.now == now && two.limits == self.limits);
        two.events_change_sensors(now, event, acts);
        two.hears_right(self.history@, now, event, acts, self.seen(now, event));
        let (three, acts) = two.hears(now, event, acts);
        self.sensors_next(now, event);
        three.only_events_change_sensors(acts);
        three.finishes_right(self.history@, now, event, acts, self.seen(now, event));
        let (four, acts) = three.waits().looks_after_order(acts);
        let (six, acts) = four.counts_tries().locks(acts);
        six.only_counts(passed(self.now, now), one.known_locked());
        let after = self.after(now, event);
        assert(after.sent == six.sent && after.failed == six.failed);
    }

    // ---- What the code does with the order, the wait and the tries, in short.

    /// An event that doesn't start the delay again.
    spec fn is_quiet(event: Event) -> bool {
        match event {
            Event::Door(report) => report.value is Closed,
            Event::Bolt(report) => report.value is Unlocked,
            Event::Person(_) | Event::Forget => false,
            Event::Tick | Event::Taken => true,
        }
    }

    /// Just before the event, everything that auto-lock waits for was still known.
    spec fn still_waits(self, now: u64) -> bool {
        &&& self.now <= now && self.door.says(now as int) == Some(Door::Closed)
        &&& self.bolt.says(now as int) == Some(Bolt::Unlocked)
    }

    proof fn waiting_next(self, now: u64, event: Event)
        ensures
            ({
                let after = self.after(now, event);
                let goes_on = self.still_waits(now) && Self::is_quiet(event) && self.waiting_since is Some;
                &&& after.waiting_since == self.decides(now, event).waiting_since
                &&& after.waiting_since is Some <==> after.known_door() == Some(Door::Closed) && after.known_bolt() == Some(
                    Bolt::Unlocked,
                )
                &&& after.waiting_since is Some ==> self.now <= now
                &&& after.waiting_since is Some ==> after.waiting_since == if goes_on {
                    self.waiting_since
                } else {
                    Some(now)
                }
            }),
    {
        hide(Memory::is_over);
    }

    /// Up to the event: an order that is still on its way is the one from before, and nothing has ended it.
    proof fn order_before(self, now: u64)
        requires
            self.order_agrees_on_turns(),
        ensures
            ({
                let (two, acts) = self.just_before(now);
                &&& two.now == now && two.limits == self.limits && two.order_agrees_on_turns()
                &&& two.sent is Some ==> {
                    &&& two.sent == self.sent && self.now <= now && acts.len() == 0
                    &&& two.door == self.door && two.bolt == self.bolt && two.is_over(two.sent->0) is None
                }
            }),
    {
    }

    proof fn order_next(self, now: u64, event: Event)
        requires
            self.order_agrees_on_turns(),
            self.order_is_open(),
        ensures
            ({
                let after = self.after(now, event);
                let acts = after.history@.last().acts;
                let locks = self.decides(now, event).may_lock();
                &&& after.order_is_open()
                &&& after.sent is Some ==> {
                    // It was given just now, or it is the one from before.
                    ||| acts.len() > 0 && acts.last() is Move && after.sent->0.taken is None
                    ||| {
                        &&& acts.len() == 0 || acts.len() == 1 && acts[0] is Refuse
                        &&& self.sent is Some && self.now <= now && !(event is Forget)
                        &&& after.sent->0.taken == if event is Taken && self.sent->0.taken is None {
                            Some(now)
                        } else {
                            self.sent->0.taken
                        }
                    }
                }
                &&& !locks ==> after.sent == self.decides(now, event).sent && after.tries == self.decides(now, event).tries
                &&& after.sent is Some && after.sent->0.turn is Lock ==> after.known_door() != Some(Door::Open)
                &&& locks ==> after.sent == Some(Sent { turn: Turn::Lock, by_rule: true, at: now, taken: None }) && acts.len() > 0
                    && acts.last() == Act::Move(Turn::Lock)
                &&& !locks && after.sent is Some ==> {
                    &&& passed(after.sent->0.at, now) < self.limits.confirm_within
                    &&& after.sent->0.by_rule ==> {
                        &&& acts.len() == 0 && self.sent is Some && self.sent->0.by_rule && self.now <= now
                        &&& self.door.says(now as int) == Some(Door::Closed) && after.known_door() == Some(Door::Closed)
                        &&& event matches Event::Door(report) ==> report.value is Closed
                    }
                }
            }),
    {
        hide(Memory::counts_time);
        hide(Memory::just_before);
        self.order_before(now);
        let (three, acts) = self.just_after(now, event);
        self.after_the_tries(now, event);
    }

    proof fn moves_next(self, now: u64, event: Event)
        ensures
            ({
                let after = self.after(now, event);
                let acts = after.history@.last().acts;
                after.known_door() == Some(Door::Open) ==> forall|k: int| 0 <= k < acts.len() ==> #[trigger] acts[k] != Act::Move(
                    Turn::Lock,
                )
            }),
    {
    }

    spec fn same_tries(self, other: Self) -> bool {
        self.tries == other.tries && self.alert == other.alert && self.good_at == other.good_at
    }

    proof fn some_steps_leave_tries(self, acts: Seq<Act>)
        ensures
            self.waits().same_tries(self),
            self.looks_after_order(acts).0.same_tries(self),
    {
    }

    proof fn taking_leaves_the_rest(self, now: u64)
        ensures
            self.takes(now).same_tries(self) && self.takes(now).same_sensors(self),
    {
    }

    /// What comes after the tries changes nothing about them.
    proof fn after_the_tries(self, now: u64, event: Event)
        ensures
            ({
                let after = self.after(now, event);
                let six = self.decides(now, event).locks(self.just_after(now, event).1).0;
                after.same_tries(six) && after.sent == six.sent && after.same_sensors(six)
            }),
    {
        hide(Memory::just_after);
        hide(Memory::counts_tries);
        hide(Memory::locks);
        hide(Memory::counts_time);
        let six = self.decides(now, event).locks(self.just_after(now, event).1).0;
        six.only_counts(passed(self.now, now), self.starts(now).0.known_locked());
    }

    proof fn tries_next(self, now: u64, event: Event)
        ensures
            ({
                let after = self.after(now, event);
                let locks = self.decides(now, event).may_lock();
                let locked = after.known_bolt() == Some(Bolt::Locked);
                let open = after.known_door() == Some(Door::Open);
                let base = if (now < self.now || event is Forget) && now < self.good_at {
                    now
                } else {
                    self.good_at
                };
                let reported = event matches Event::Bolt(report) && report.value is Jammed && report.at >= base;
                let jams = after.known_bolt() == Some(Bolt::Jammed) || !locked && !open && reported;
                &&& after.good_at == larger(
                    base as int,
                    larger(
                        if locked {
                            after.bolt.at as int
                        } else {
                            base as int
                        },
                        if open {
                            after.door.at as int
                        } else {
                            base as int
                        },
                    ),
                )
                &&& after.tries == if jams {
                    self.limits.tries as int
                } else if locked || open {
                    0
                } else {
                    self.tries + if locks {
                        1int
                    } else {
                        0
                    }
                }
                &&& locks ==> !jams && !locked && !open && after.tries <= self.limits.tries
                &&& after.alert == if jams || !locked && !open && self.alert == Some(Alert::Jammed) {
                    Some(Alert::Jammed)
                } else if !locked && !open && self.alert == Some(Alert::NotLocking) || after.sent is None && after.tries
                    >= self.limits.tries {
                    Some(Alert::NotLocking)
                } else {
                    None
                }
            }),
    {
        hide(Memory::steps);
        hide(Memory::waits);
        hide(Memory::looks_after_order);
        hide(Memory::takes);
        self.after_the_tries(now, event);
        let (one, acts1) = self.starts(now);
        let (two, acts2) = one.waits().looks_after_order(acts1);
        let (three, acts3) = two.hears(now, event, acts2);
        let (four, acts4) = three.waits().looks_after_order(acts3);
        self.sensors_next(now, event);
        self.waiting_next(now, event);
        one.some_steps_leave_tries(acts1);
        one.waits().some_steps_leave_tries(acts1);
        two.taking_leaves_the_rest(now);
        three.some_steps_leave_tries(acts3);
        three.waits().some_steps_leave_tries(acts3);
        one.only_events_change_sensors(acts1);
        one.waits().only_events_change_sensors(acts1);
        two.events_change_sensors(now, event, acts2);
        three.only_events_change_sensors(acts3);
        three.waits().only_events_change_sensors(acts3);
        four.only_events_change_sensors(acts4);
        let after = self.after(now, event);
        let five = four.counts_tries();
        assert(four.limits == self.limits && five.limits == self.limits);
        assert(four.same_sensors(after) && five.same_sensors(after));
        assert(four.known_door() == after.known_door() && four.known_bolt() == after.known_bolt());
        let base = if (now < self.now || event is Forget) && now < self.good_at {
            now
        } else {
            self.good_at
        };
        let reported = event matches Event::Bolt(report) && report.value is Jammed && report.at >= base;
        assert(four.good_at == base);
        assert(reported ==> four.tries == self.limits.tries && four.alert == Some(Alert::Jammed));
        assert(!reported ==> four.tries == self.tries && four.alert == self.alert);
        assert(five.sent == four.sent);
        if let Some(alert) = self.alert {
            assert(alert == Alert::Jammed || alert == Alert::NotLocking);
        }
        let six = five.locks(acts4).0;
        assert(after.same_tries(six) && after.sent == six.sent);
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words of the promises, one moment later
// ---------------------------------------------------------------------------------------------------------------------------
proof fn jammed_next(before: History, moment: Moment)
    requires
        before.moments.len() > 0,
    ensures
        ({
            let next = before.plus(moment);
            next.jammed() <==> next.bolt_known(next.now(), Bolt::Jammed) || !next.is_good() && (next.jam_reported()
                || before.jammed())
        }),
{
    let next = before.plus(moment);
    earlier_moments_stay(before, moment);
    assert(next.until(next.end()) == next);
    if exists|j: int| #[trigger] next.jammed_at(j) {
        let j = choose|j: int| #[trigger] next.jammed_at(j);
        if j < next.end() {
            assert(!next.until(next.end()).is_good());
            assert forall|n: int| j < n <= before.end() implies !(#[trigger] before.until(n)).is_good() by {
                assert(!next.until(n).is_good());
            }
            assert(before.jammed_at(j));
        }
    }
    if !next.is_good() && next.jam_reported() {
        assert(next.jammed_at(next.end()));
    }
    if !next.is_good() && before.jammed() {
        if before.bolt_known(before.now(), Bolt::Jammed) {
            assert(before.jammed_at(before.end()));
        }
        let j = choose|j: int| #[trigger] before.jammed_at(j);
        assert forall|n: int| j < n <= next.end() implies !(#[trigger] next.until(n)).is_good() by {
            if n <= before.end() {
                assert(!before.until(n).is_good());
            }
        }
        assert(next.jammed_at(j));
    }
}

proof fn gave_up_next(before: History, moment: Moment)
    requires
        before.moments.len() > 0,
    ensures
        ({
            let next = before.plus(moment);
            next.gave_up() <==> next.rule_orders() >= next.limits.tries && next.on_its_way() is None || !next.is_good()
                && before.gave_up()
        }),
{
    let next = before.plus(moment);
    earlier_moments_stay(before, moment);
    assert(next.until(next.end()) == next);
    if next.gave_up() {
        let j = choose|j: int| #[trigger] next.gave_up_at(j);
        if j < next.end() {
            assert(!next.until(next.end()).is_good());
            assert forall|n: int| j < n <= before.end() implies !(#[trigger] before.until(n)).is_good() by {
                assert(!next.until(n).is_good());
            }
            assert(before.gave_up_at(j));
        }
    }
    if next.rule_orders() >= next.limits.tries && next.on_its_way() is None {
        assert(next.gave_up_at(next.end()));
    }
    if !next.is_good() && before.gave_up() {
        let j = choose|j: int| #[trigger] before.gave_up_at(j);
        assert forall|n: int| j < n <= next.end() implies !(#[trigger] next.until(n)).is_good() by {
            if n <= before.end() {
                assert(!before.until(n).is_good());
            }
        }
        assert(next.gave_up_at(j));
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// Each part of `agrees`, one moment later
// ---------------------------------------------------------------------------------------------------------------------------
impl Memory {
    /// What the history says is known is what is remembered.
    proof fn knows_after(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                let next = after.history@;
                &&& after.sensors_agree(next) && next.now() == now && after.now == now && after.limits == self.limits
                &&& forall|time: int, state: Door| #[trigger] next.door_known(time, state) <==> after.door.says(time) == Some(state)
                &&& forall|time: int, state: Bolt| #[trigger] next.bolt_known(time, state) <==> after.bolt.says(time) == Some(state)
                &&& next.newest_at(about_door()) == after.door.at && next.newest_at(about_bolt()) == after.bolt.at
                &&& after.door.at <= now && after.bolt.at <= now
            }),
    {
        hide(Memory::steps);
        let after = self.after(now, event);
        self.sensors_next(now, event);
        self.sensors_stay(now, event, after.history@.last().acts);
        known_is_remembered(after.door, about_door(), after.history@);
        known_is_remembered(after.bolt, about_bolt(), after.history@);
    }

    proof fn calm_next(self, now: u64, event: Event, s: int)
        requires
            self.agrees(),
            0 <= s <= self.history@.end(),
        ensures
            ({
                let after = self.after(now, event);
                let known = after.known_door() == Some(Door::Closed) && after.known_bolt() == Some(Bolt::Unlocked);
                after.history@.is_calm_since(s) <==> {
                    &&& self.history@.is_calm_since(s) && Self::is_quiet(event) && known
                    &&& now < self.now || self.still_waits(now)
                }
            }),
    {
        hide(Memory::steps);
        hide(History::known_since);
        let before = self.history@;
        let after = self.after(now, event);
        let next = after.history@;
        let moment = next.last();
        self.knows_after(now, event);
        known_since_next(self.door, about_door(), before, moment, s, Door::Closed);
        known_since_next(self.bolt, about_bolt(), before, moment, s, Bolt::Unlocked);
        assert(forall|j: int| 0 <= j <= before.end() ==> next.moments[j] == before.moments[j]);
        assert(next.moments[next.end()] == moment);
        if before.is_calm_since(s) && Self::is_quiet(event) {
            assert(next.no_person_since(s) && next.no_word_against_closed(s) && next.no_word_against_unlocked(s));
        }
        if next.is_calm_since(s) {
            assert(!(next.moments[next.end()].event is Person));
            assert forall|j: int| s < j <= before.end() implies !(#[trigger] before.moments[j].event is Person) by {
                assert(!(next.moments[j].event is Person));
            }
            assert forall|j: int| s < j <= before.end() implies (#[trigger] before.moments[j].event matches Event::Door(
                report,
            ) ==> report.value is Closed) by {
                assert(next.moments[j].event == before.moments[j].event);
            }
            assert forall|j: int| s < j <= before.end() implies (#[trigger] before.moments[j].event matches Event::Bolt(
                report,
            ) ==> report.value is Unlocked) by {
                assert(next.moments[j].event == before.moments[j].event);
            }
            if event is Forget {
                self.sensors_next(now, event);
                assert(after.door.value is None);
            }
        }
    }

    /// What was known just now makes a wait that starts now.
    proof fn calm_now(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                after.history@.is_calm_since(after.history@.end()) <==> after.known_door() == Some(Door::Closed)
                    && after.known_bolt() == Some(Bolt::Unlocked)
            }),
    {
        hide(Memory::steps);
        hide(History::known_since);
        self.knows_after(now, event);
        let after = self.after(now, event);
        known_since_now(about_door(), after.door.max_age, after.history@, Door::Closed);
        known_since_now(about_bolt(), after.bolt.max_age, after.history@, Bolt::Unlocked);
    }

    proof fn waiting_stays(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            self.after(now, event).waiting_agrees(self.after(now, event).history@),
    {
        hide(Memory::steps);
        hide(History::is_calm_since);
        let before = self.history@;
        let after = self.after(now, event);
        let next = after.history@;
        self.waiting_next(now, event);
        self.knows_after(now, event);
        self.calm_now(now, event);
        if let Some(since) = after.waiting_since {
            if self.still_waits(now) && Self::is_quiet(event) && self.waiting_since is Some {
                let s = choose|s: int| #[trigger] before.is_calm_since(s) && before.moments[s].now == since;
                assert(0 <= s <= before.end()) by {
                    reveal(History::is_calm_since);
                }
                self.calm_next(now, event, s);
                assert(next.moments[s] == before.moments[s]);
            } else {
                assert(next.moments[next.end()].now == since);
            }
        }
        assert forall|s: int| #[trigger] next.is_calm_since(s) implies (after.waiting_since matches Some(since) && since
            <= next.moments[s].now) by {
            assert(0 <= s <= next.end()) by {
                reveal(History::is_calm_since);
            }
            if s < next.end() {
                self.calm_next(now, event, s);
                assert(next.moments[s] == before.moments[s]);
            }
        }
    }

    /// The order on its way was given just now, or it was on its way before, and nothing started over.
    proof fn order_comes_from(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                let next = after.history@;
                after.sent is Some ==> {
                    ||| next.on_its_way()->0.given == next.end()
                    ||| {
                        &&& next.on_its_way() == self.history@.on_its_way() && next.on_its_way()->0.given < next.end()
                        &&& self.sent is Some && !next.starts_over()
                        &&& after.sent->0.taken == if event is Taken && self.sent->0.taken is None {
                            Some(now)
                        } else {
                            self.sent->0.taken
                        }
                    }
                }
            }),
    {
        hide(Memory::steps);
        hide(History::known_since);
        let after = self.after(now, event);
        let next = after.history@;
        let acts = next.last().acts;
        self.order_next(now, event);
        self.order_stays(now, event);
        earlier_moments_stay(self.history@, next.last());
        if after.sent is Some && acts.len() > 0 {
            last_act_counts(next, acts.len() as int);
        }
    }

    /// Promise 3, the rest of 4, and what is remembered about a rule's order.
    proof fn order_is_safe(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                &&& after.order_agrees(after.history@) && after.taken_agrees(after.history@) && after.order_is_open()
                &&& after.history@.no_order_outlives_a_sleep()
                &&& after.history@.no_order_moves_an_open_door()
                &&& after.history@.one_order_at_a_time()
            }),
    {
        hide(Memory::steps);
        hide(History::known_since);
        let before = self.history@;
        let after = self.after(now, event);
        let next = after.history@;
        let acts = next.last().acts;
        self.knows_after(now, event);
        self.order_stays(now, event);
        self.order_next(now, event);
        self.moves_next(now, event);
        self.waiting_next(now, event);
        next.follows_4_first(self.seen(now, event));
        earlier_moments_stay(before, next.last());
        known_since_now(about_door(), after.door.max_age, next, Door::Closed);
        self.order_comes_from(now, event);
        assert(after.taken_agrees(next)) by {
            if after.sent is Some && next.on_its_way()->0.given < next.end() {
                let order = next.on_its_way()->0;
                assert forall|t: int| #[trigger] next.was_taken(order, t) implies (after.sent->0.taken matches Some(taken)
                    && taken <= next.moments[t].now) by {
                    if t < next.end() {
                        assert(next.moments[t] == before.moments[t]);
                        assert(before.was_taken(order, t));
                    }
                }
            }
        }
        if after.sent is Some {
            let given = next.on_its_way()->0.given;
            if self.decides(now, event).may_lock() {
                last_act_counts(next, acts.len() as int);
                assert(given == next.end());
            } else if after.sent->0.by_rule {
                assert(next.on_its_way() == before.on_its_way());
                known_since_next(self.door, about_door(), before, next.last(), given, Door::Closed);
                assert forall|j: int| given < j <= next.end() implies (#[trigger] next.moments[j].event matches Event::Door(
                    report,
                ) ==> report.value is Closed) by {
                    if j <= before.end() {
                        assert(next.moments[j] == before.moments[j]);
                    }
                }
            }
        }
        assert forall|k: int| #[trigger] next.gives(k, Turn::Lock) implies !next.door_known(next.now(), Door::Open) by {
            assert(acts[k] == Act::Move(Turn::Lock));
        }
    }

    proof fn tries_stay(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            self.after(now, event).tries_agree(self.after(now, event).history@),
    {
        hide(Memory::steps);
        hide(History::door_known);
        hide(History::bolt_known);
        hide(History::order_after);
        hide(Memory::is_over);
        hide(History::known_since);
        hide(History::jammed);
        hide(History::gave_up);
        hide(Memory::time_agrees);
        hide(Memory::waiting_agrees);
        hide(Memory::order_is_open);
        hide(Memory::taken_agrees);
        let before = self.history@;
        let after = self.after(now, event);
        let next = after.history@;
        self.knows_after(now, event);
        self.order_stays(now, event);
        self.tries_next(now, event);
        self.sensors_next(now, event);
        earlier_moments_stay(before, next.last());
        jammed_next(before, next.last());
        gave_up_next(before, next.last());
        assert(next.went_back(next.end()) == (now < self.now));
        assert(after.good_at == next.good_at());
    }

    /// Promise 11: the time and the orders that failed.
    proof fn time_stays(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            self.after(now, event).time_agrees(self.after(now, event).history@),
    {
        hide(History::door_known);
        hide(History::bolt_known);
        hide(History::a_lock_failed);
        hide(Memory::just_after);
        let before = self.history@;
        let after = self.after(now, event);
        let next = after.history@;
        self.knows_after(now, event);
        self.knows_the_door();
        self.knows_the_bolt();
        self.order_stays(now, event);
        self.unlock_next(now, event);
        self.sensors_next(now, event);
        earlier_moments_stay(before, next.last());
        assert(next.went_back(next.end()) == (now < self.now));
        assert(after.unlock_taken == next.unlock_taken());
        assert(next.just_passed() == passed(self.now, now));
        assert(after.known_door() == Some(Door::Open) <==> next.door_known(next.now(), Door::Open));
        assert(after.known_bolt() == Some(Bolt::Unlocked) <==> next.bolt_known(next.now(), Bolt::Unlocked));
        let was_locked = self.starts(now).0.known_locked();
        assert(was_locked == (now >= self.now && before.is_locked(now as int)));
        let (six, _) = self.decides(now, event).locks(self.just_after(now, event).1);
        assert(after == Memory { history: after.history, ..six.counts_time(passed(self.now, now), was_locked) });
        self.time_is_kept(now, event);
        assert(six.limits == self.limits && six.known_door() == after.known_door() && six.known_bolt() == after.known_bolt());
        assert(after.may_lean == next.may_lean_on_bolt());
        assert(after.known_locked() == next.is_locked(next.now()));
        assert(before.moments.len() == 1 ==> before.locked_for() == 0);
    }

    /// A driver took an unlock when the event says so and an order to unlock is on its way. Nothing else changes when that was.
    proof fn unlock_next(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                after.unlock_taken == if now < self.now {
                    None
                } else if event is Taken && (after.sent matches Some(sent) && sent.turn is Unlock) {
                    Some(now)
                } else {
                    self.unlock_taken
                }
            }),
    {
        hide(Memory::is_over);
        hide(Memory::waits);
        hide(Memory::looks_after_order);
        hide(Memory::counts_tries);
        hide(Memory::locks);
        hide(Memory::counts_time);
        self.order_before(now);
        let (one, acts1) = self.starts(now);
        let (two, acts2) = one.waits().looks_after_order(acts1);
        let (three, acts3) = two.hears(now, event, acts2);
        let (four, acts4) = three.waits().looks_after_order(acts3);
        let six = four.counts_tries().locks(acts4).0;
        one.few_steps_change_unlocks(acts1);
        one.waits().few_steps_change_unlocks(acts1);
        three.few_steps_change_unlocks(acts3);
        three.waits().few_steps_change_unlocks(acts3);
        four.few_steps_change_unlocks(acts4);
        four.counts_tries().few_steps_change_unlocks(acts4);
        six.only_counts(passed(self.now, now), one.known_locked());
        if event is Taken && two.unlocks() {
            two.taking_ends_no_unlock(now, acts3);
        }
    }

    spec fn unlocks(self) -> bool {
        self.sent matches Some(sent) && sent.turn is Unlock
    }

    proof fn few_steps_change_unlocks(self, acts: Seq<Act>)
        ensures
            self.waits().unlock_taken == self.unlock_taken && self.waits().sent == self.sent,
            self.looks_after_order(acts).0.unlock_taken == self.unlock_taken,
            self.looks_after_order(acts).0.unlocks() ==> self.unlocks(),
            self.counts_tries().unlock_taken == self.unlock_taken && self.counts_tries().sent == self.sent,
            self.locks(acts).0.unlock_taken == self.unlock_taken && self.locks(acts).0.unlocks() == self.unlocks(),
    {
        hide(Memory::is_over);
    }

    /// What the lock said before its driver took an order is no answer to it.
    proof fn taking_ends_no_unlock(self, now: u64, acts: Seq<Act>)
        requires
            self.now == now && self.bolt.at <= now,
            self.unlocks() && self.is_over(self.sent->0) is None,
        ensures
            self.takes(now).waits().looks_after_order(acts).0.unlocks(),
    {
    }

    /// Nothing else changes them.
    proof fn time_is_kept(self, now: u64, event: Event)
        ensures
            ({
                let decides = self.decides(now, event);
                let six = decides.locks(self.just_after(now, event).1).0;
                &&& six.locked_for == self.locked_for && six.not_locked_for == self.not_locked_for
                &&& six.in_vain == self.in_vain && six.may_lean == self.may_lean
            }),
    {
        hide(Memory::is_over);
    }

    proof fn stays(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            self.after(now, event).agrees(),
            self.after(now, event).history@.keeps_every_promise(),
    {
        hide(Memory::steps);
        hide(History::known_since);
        hide(History::jammed);
        let after = self.after(now, event);
        let history = after.history@;
        let decides = self.decides(now, event);
        self.knows_after(now, event);
        self.order_stays(now, event);
        self.order_is_safe(now, event);
        self.order_next(now, event);
        self.waiting_stays(now, event);
        self.waiting_next(now, event);
        self.tries_stay(now, event);
        self.tries_next(now, event);
        self.sensors_next(now, event);
        self.time_stays(now, event);
        history.follows_11();
        history.follows_1(self.seen(now, event));
        self.follows_5(now, event);
        self.follows_9(now, event);
        assert(history.a_rule_waits()) by {
            if decides.may_lock() {
                let since = after.waiting_since->0;
                let s = choose|s: int| #[trigger] history.is_calm_since(s) && history.moments[s].now == since;
                assert(history.waited(s));
            }
        }
        assert(history.a_rule_gives_up());
        assert(history.a_person_is_answered()) by {
            assert forall|k: int| 0 <= k < history.last().acts.len() && #[trigger] history.last().acts[k] is Refuse implies history.refuses(
                k,
            ) by {}
        }
        assert(history.a_rule_does_lock()) by {
            if exists|s: int| #[trigger]
                history.waited(s) && history.no_word_against_closed(s) && history.no_word_against_unlocked(s) {
                let s = choose|s: int| #[trigger]
                    history.waited(s) && history.no_word_against_closed(s) && history.no_word_against_unlocked(s);
                assert(history.is_calm_since(s));
            }
        }
    }
}

impl History {
    proof fn follows_1(self, seen: Seen)
        requires
            self.acts_are_right(seen),
        ensures
            self.unlocks_only_for_a_person(),
    {
        assert forall|k: int| #[trigger] self.gives(k, Turn::Unlock) implies {
            &&& self.last().event == Event::Person(Turn::Unlock)
            &&& forall|l: int| #[trigger] self.gives(l, Turn::Unlock) ==> l == k
        } by {
            assert(self.act_is_right(k, seen));
            assert forall|l: int| #[trigger] self.gives(l, Turn::Unlock) implies l == k by {
                assert(self.act_is_right(l, seen));
                assert(self.last().acts[k] is Move && self.last().acts[l] is Move);
            }
        }
    }

    proof fn follows_4_first(self, seen: Seen)
        requires
            self.acts_are_right(seen),
        ensures
            forall|k: int|
                0 <= k < self.last().acts.len() ==> match #[trigger] self.last().acts[k] {
                    Act::Move(_) => self.order_after(k) is None,
                    Act::End(_) => self.order_after(k) is Some,
                    Act::Refuse => true,
                },
    {
        assert forall|k: int| 0 <= k < self.last().acts.len() implies match #[trigger] self.last().acts[k] {
            Act::Move(_) => self.order_after(k) is None,
            Act::End(_) => self.order_after(k) is Some,
            Act::Refuse => true,
        } by {
            assert(self.act_is_right(k, seen));
        }
    }

    proof fn follows_11(self)
        requires
            self.moments.len() > 0,
        ensures
            self.somebody_hears(),
    {
        assert forall|s: int| #[trigger] self.not_locked_since(s) && self.now() - self.moments[s].now >= self.limits.too_long
            implies self.needs_a_look().too_long by {
            self.time_adds_up(s);
        }
    }

    /// The time since moment `s` was counted, and more only where the clock was set back.
    proof fn time_adds_up(self, s: int)
        requires
            self.not_locked_since(s),
        ensures
            self.not_locked_for() >= self.now() - self.moments[s].now,
        decreases self.moments.len(),
    {
        self.time_is_never_negative();
        if s < self.end() {
            let before = self.before();
            assert(self.moments.take(self.end() + 1) =~= self.moments);
            assert(!self.until(self.end()).is_surely_locked());
            assert forall|n: int| s < n <= before.end() implies !(#[trigger] before.until(n)).is_surely_locked() by {
                assert(before.moments.take(n + 1) =~= self.moments.take(n + 1));
                assert(!self.until(n).is_surely_locked());
            }
            before.time_adds_up(s);
        }
    }

    proof fn time_is_never_negative(self)
        ensures
            self.not_locked_for() >= 0,
        decreases self.moments.len(),
    {
        if self.moments.len() > 0 {
            self.before().time_is_never_negative();
        }
    }
}

impl Memory {
    proof fn follows_5(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            self.after(now, event).history@.an_answer_is_about_the_order(),
    {
        hide(Memory::steps);
        hide(History::known_since);
        let after = self.after(now, event);
        let next = after.history@;
        let seen = self.seen(now, event);
        self.knows_after(now, event);
        self.sensors_next(now, event);
        self.order_stays(now, event);
        self.order_is_safe(now, event);
        assert forall|k: int, order: Order, outcome: Outcome| #[trigger] next.ends(k, order, outcome) implies match outcome {
            Outcome::Done => next.is_answered(order, goal(order.turn)),
            Outcome::Jammed => next.is_answered(order, Bolt::Jammed),
            _ => true,
        } by {
            assert(next.act_is_right(k, seen));
        }
        if let Some(order) = next.on_its_way() {
            assert forall|state: Bolt| #[trigger] next.is_answered(order, state) implies after.answer(after.sent->0) == Some(
                state,
            ) by {}
            assert(!next.is_answered(order, goal(order.turn)));
            assert(!next.is_answered(order, Bolt::Jammed));
        }
    }

    proof fn follows_9(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            self.after(now, event).history@.every_reason_is_true(),
    {
        hide(Memory::steps);
        hide(History::known_since);
        let after = self.after(now, event);
        let before = self.history@;
        let next = after.history@;
        let seen = self.seen(now, event);
        self.knows_after(now, event);
        self.sensors_next(now, event);
        self.order_stays(now, event);
        assert forall|k: int, order: Order, outcome: Outcome| #[trigger] next.ends(k, order, outcome) implies match outcome {
            Outcome::Done | Outcome::Jammed => true,
            Outcome::NotConfirmed => next.now() - next.moments[order.given].now >= next.limits.confirm_within,
            Outcome::DoorNotClosed => order.turn is Lock && if order.by_rule {
                !(next.closed_since(order.given) && next.no_word_against_closed(order.given))
            } else {
                next.door_known(next.now(), Door::Open)
            },
            Outcome::Replaced => exists|j: int| k < j && #[trigger] is_person_order(next.last(), j),
            Outcome::Forgotten => next.starts_over() && order.given < next.end(),
        } by {
            assert(next.act_is_right(k, seen));
            if outcome is DoorNotClosed && order.by_rule && next.closed_since(order.given) {
                order_was_given(next, k);
                known_since_next(self.door, about_door(), before, next.last(), order.given, Door::Closed);
                assert(next.moments[next.end()].event is Door);
            }
        }
    }
}

proof fn order_was_given(history: History, k: int)
    requires
        history.moments.len() > 0,
    ensures
        history.order_after(k) matches Some(order) ==> 0 <= order.given <= history.end(),
    decreases history.moments.len(), k,
{
    if k > 0 {
        if history.last().acts[k - 1] is Refuse {
            order_was_given(history, k - 1);
        }
    } else if history.moments.len() > 1 {
        order_was_given(history.before(), history.before().last().acts.len() as int);
    }
}

} // verus!
