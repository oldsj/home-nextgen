//! Why the keeper keeps the promises. Nobody has to read this to trust them: the prover does. Nothing here is in the program.
//!
//! First every step of the code again, as one plain expression. Then what the keeper's memory says about its history
//! (`agrees`), and why a step keeps that so.
use vstd::prelude::*;

use crate::history::{
    History, Moment, Order, about_bolt, about_door, has_rule_order, is_person_order, is_rule_order,
    larger,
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

impl Memory {
    pub(crate) open spec fn known_door(self) -> Option<Door> {
        self.door.says(self.now as int)
    }

    pub(crate) open spec fn known_bolt(self) -> Option<Bolt> {
        self.bolt.says(self.now as int)
    }

    pub(crate) open spec fn starts(self, now: u64) -> (Self, Seq<Act>) {
        let (keeper, acts) = if now < self.now {
            self.forgets(now, seq![])
        } else {
            (self, seq![])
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
        keeper.counts_tries().locks(acts)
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
            Event::Taken => match self.sent {
                Some(sent) if sent.taken is None => (
                    Memory { sent: Some(Sent { taken: Some(now), ..sent }), ..self },
                    acts,
                ),
                _ => (self, acts),
            },
            Event::Forget => self.forgets(now, acts),
        }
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
            (Memory { sent: None, ..self }, acts.push(Act::End(outcome)))
        } else {
            (self, acts)
        }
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
        if answer == Some(
            match sent.turn {
                Turn::Lock => Bolt::Locked,
                Turn::Unlock => Bolt::Unlocked,
            },
        ) {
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

/// The driver took the order that was given at moment `given`.
pub(crate) open spec fn taken_at(history: History, given: int, t: int, at: u64) -> bool {
    given < t <= history.end() && history.moments[t].event is Taken && history.moments[t].now == at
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
        &&& self.waiting_agrees(history)
        &&& self.tries_agree(history)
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
            &&& sent.taken matches Some(taken) ==> exists|t: int| #[trigger] taken_at(history, order.given, t, taken)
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
    /// The acts so far in the last moment were right: promises 1, 4 and 5.
    pub(crate) open spec fn act_is_right(self, k: int) -> bool {
        match self.last().acts[k] {
            Act::Move(turn) => {
                &&& self.order_after(k) is None
                &&& turn is Unlock ==> self.last().event == Event::Person(Turn::Unlock) && !is_rule_order(self.last(), k)
            },
            Act::End(outcome) => self.order_after(k) matches Some(order) && (order.by_rule || self.told(order, outcome)),
            Act::Refuse => true,
        }
    }

    pub(crate) open spec fn told(self, order: Order, outcome: Outcome) -> bool {
        match outcome {
            Outcome::Done => self.lock_said(
                order,
                match order.turn {
                    Turn::Lock => Bolt::Locked,
                    Turn::Unlock => Bolt::Unlocked,
                },
            ),
            Outcome::Jammed => self.lock_said(order, Bolt::Jammed),
            _ => true,
        }
    }

    pub(crate) open spec fn acts_are_right(self) -> bool {
        forall|k: int| 0 <= k < self.last().acts.len() ==> #[trigger] self.act_is_right(k)
    }
}

/// One more act changes nothing about the ones before.
proof fn one_more_act(before: History, now: u64, event: Event, acts: Seq<Act>, act: Act)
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
            &&& old.acts_are_right() ==> forall|k: int| 0 <= k < acts.len() ==> #[trigger] new.act_is_right(k)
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
    if old.acts_are_right() {
        assert forall|k: int| 0 <= k < acts.len() implies #[trigger] new.act_is_right(k) by {
            assert(old.act_is_right(k));
            assert(new.last().acts[k] == old.last().acts[k]);
            if let Act::End(outcome) = old.last().acts[k] {
                if !old.order_after(k)->0.by_rule {
                    still_told(old, new, old.order_after(k)->0, outcome);
                }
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

/// What the lock said stays said, whatever is done about it and whatever comes later.
proof fn still_told(old: History, new: History, order: Order, outcome: Outcome)
    requires
        old.told(order, outcome),
        old.moments.len() <= new.moments.len(),
        forall|j: int| 0 <= j <= old.end() ==> {
            &&& (#[trigger] new.moments[j]).now == old.moments[j].now
            &&& new.moments[j].event == old.moments[j].event
        },
    ensures
        new.told(order, outcome),
{
    assert forall|state: Bolt| #[trigger] old.lock_said(order, state) implies new.lock_said(order, state) by {
        let (t, r) = choose|t: int, r: int| #[trigger] old.said_after(t, r, state) && order.given < t;
        assert(new.moments[t].now == old.moments[t].now && new.moments[r].now == old.moments[r].now);
        assert(new.said_after(t, r, state));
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
    if keeper.sent is Some && keeper.sent->0.taken is Some {
        let given = old.on_its_way()->0.given;
        let taken = keeper.sent->0.taken->0;
        let t = choose|t: int| #[trigger] taken_at(old, given, t, taken);
        assert(new.moments[t].now == old.moments[t].now);
        assert(taken_at(new, given, t, taken));
    }
}

proof fn clock_goes_on(history: History, i: int, j: int)
    requires
        0 <= i <= j <= history.end(),
        history.one_clock(i),
    ensures
        history.moments[i].now <= history.moments[j].now,
    decreases j - i,
{
    if i < j {
        clock_goes_on(history, i, j - 1);
        assert(!history.went_back(j));
    }
}

impl Memory {
    /// When the order is over because of an answer, the lock did say that.
    proof fn answers_are_told(self, history: History)
        requires
            history.now() <= self.now,
            history.moments.len() > 0,
            self.sensors_agree(history),
            self.sent_agrees(history),
            self.sent is Some,
            !self.sent->0.by_rule,
        ensures
            self.is_over(self.sent->0) matches Some(outcome) ==> history.told(history.on_its_way()->0, outcome),
    {
        let sent = self.sent->0;
        let order = history.on_its_way()->0;
        if self.answer(sent) is Some {
            let taken = sent.taken->0;
            let t = choose|t: int| #[trigger] taken_at(history, order.given, t, taken);
            let r = choose|i: int| #[trigger]
                history.newest(about_bolt(), i) && history.news(about_bolt(), i) == Some(
                    Report { value: self.bolt.value, at: self.bolt.at },
                );
            if r <= t {
                clock_goes_on(history, r, t);
            }
            assert(history.said_after(t, r, self.answer(sent)->0));
        }
    }
}

/// In the middle of a step: the order on its way agrees with the acts so far, and those were right.
pub(crate) open spec fn so_far(keeper: Memory, before: History, now: u64, event: Event, acts: Seq<Act>) -> bool {
    let history = before.plus(Moment { now, event, acts });
    &&& keeper.sent_agrees(history)
    &&& history.acts_are_right()
}

proof fn ends_right(keeper: Memory, before: History, now: u64, event: Event, acts: Seq<Act>, outcome: Outcome)
    requires
        before.moments.len() > 0,
        so_far(keeper, before, now, event, acts),
        ({
            let history = before.plus(Moment { now, event, acts });
            keeper.sent matches Some(sent) ==> sent.by_rule || history.told(history.on_its_way()->0, outcome)
        }),
    ensures
        ({
            let (after, now_acts) = keeper.ends(outcome, acts);
            so_far(after, before, now, event, now_acts)
        }),
{
    if keeper.sent is Some {
        let old = before.plus(Moment { now, event, acts });
        let new = before.plus(Moment { now, event, acts: acts.push(Act::End(outcome)) });
        one_more_act(before, now, event, acts, Act::End(outcome));
        if !keeper.sent->0.by_rule {
            still_told(old, new, old.on_its_way()->0, outcome);
        }
        assert(new.act_is_right(acts.len() as int));
    }
}

proof fn moves_right(keeper: Memory, before: History, now: u64, event: Event, acts: Seq<Act>, sent: Sent)
    requires
        before.moments.len() > 0,
        so_far(keeper, before, now, event, acts),
        keeper.sent is None && sent.at == now && sent.taken is None,
        sent.by_rule == is_rule_order(Moment { now, event, acts: acts.push(Act::Move(sent.turn)) }, acts.len() as int),
        sent.turn is Unlock ==> event == Event::Person(Turn::Unlock) && !sent.by_rule,
    ensures
        so_far(Memory { sent: Some(sent), ..keeper }, before, now, event, acts.push(Act::Move(sent.turn))),
{
    let new = before.plus(Moment { now, event, acts: acts.push(Act::Move(sent.turn)) });
    one_more_act(before, now, event, acts, Act::Move(sent.turn));
    assert(new.act_is_right(acts.len() as int));
}

/// Whoever asked got an answer, and only somebody who wants to lock an open door gets a no.
pub(crate) open spec fn is_answered(moment: Moment, is_open: bool) -> bool {
    &&& moment.event is Person ==> {
        ||| exists|k: int| #[trigger] is_person_order(moment, k)
        ||| exists|k: int| 0 <= k < moment.acts.len() && #[trigger] moment.acts[k] is Refuse
    }
    &&& forall|k: int|
        0 <= k < moment.acts.len() && #[trigger] moment.acts[k] is Refuse ==> moment.event == Event::Person(Turn::Lock) && is_open
}

/// One more act, but no refusal, changes nothing about that.
proof fn stays_answered(now: u64, event: Event, acts: Seq<Act>, act: Act, is_open: bool)
    requires
        is_answered(Moment { now, event, acts }, is_open),
        !(act is Refuse),
    ensures
        is_answered(Moment { now, event, acts: acts.push(act) }, is_open),
{
    let old = Moment { now, event, acts };
    let new = Moment { now, event, acts: acts.push(act) };
    if event is Person {
        if exists|k: int| #[trigger] is_person_order(old, k) {
            let k = choose|k: int| #[trigger] is_person_order(old, k);
            same_rule_order(old, new, k);
            assert(is_person_order(new, k));
        } else {
            let k = choose|k: int| 0 <= k < acts.len() && #[trigger] acts[k] is Refuse;
            assert(new.acts[k] is Refuse);
        }
    }
    assert forall|k: int| 0 <= k < new.acts.len() && #[trigger] new.acts[k] is Refuse implies event == Event::Person(
        Turn::Lock,
    ) && is_open by {
        assert(old.acts[k] is Refuse);
    }
}

pub(crate) open spec fn has_move(acts: Seq<Act>) -> bool {
    exists|l: int| 0 <= l < acts.len() && #[trigger] acts[l] is Move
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
                &&& so_far(keeper, self.history@, now, event, acts)
                &&& !has_move(acts)
                &&& forall|k: int| 0 <= k < acts.len() ==> !(#[trigger] acts[k] is Refuse)
                &&& keeper.sent is Some ==> {
                    let history = self.history@.plus(Moment { now, event, acts });
                    history.on_its_way()->0.given < history.end()
                }
            }),
    {
        let before = self.history@;
        let none: Seq<Act> = seq![];
        let empty = before.plus(Moment { now, event, acts: none });
        earlier_moments_stay(before, empty.last());
        assert(empty.on_its_way() == before.on_its_way());
        sent_still_agrees(self, before, empty);
        assert(so_far(self, before, now, event, none));
        let (one, acts) = self.starts(now);
        ends_right_if(self, before, now, event, none, Outcome::Forgotten);
        let two = one.waits();
        if two.sent is Some && two.is_over(two.sent->0) is Some {
            let outcome = two.is_over(two.sent->0)->0;
            if !two.sent->0.by_rule {
                two.answers_are_told(before);
                still_told(before, empty, before.on_its_way()->0, outcome);
            }
            ends_right(two, before, now, event, none, outcome);
        }
    }

    /// The event.
    proof fn hears_right(self, before: History, now: u64, event: Event, acts: Seq<Act>)
        requires
            before.moments.len() > 0,
            self.now == now,
            so_far(self, before, now, event, acts),
            !has_move(acts),
            forall|k: int| 0 <= k < acts.len() ==> !(#[trigger] acts[k] is Refuse),
            self.sent is Some ==> {
                let history = before.plus(Moment { now, event, acts });
                history.on_its_way()->0.given < history.end()
            },
        ensures
            ({
                let (keeper, new) = self.hears(now, event, acts);
                &&& so_far(keeper, before, now, event, new)
                &&& event is Person ==> has_move(new) || keeper.known_door() == Some(Door::Open)
                &&& forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: new }, k)
                &&& is_answered(Moment { now, event, acts: new }, keeper.known_door() == Some(Door::Open))
            }),
    {
        let old = before.plus(Moment { now, event, acts });
        earlier_moments_stay(before, old.last());
        ends_right_if(self, before, now, event, acts, Outcome::DoorNotClosed);
        ends_right_if(self, before, now, event, acts, Outcome::Forgotten);
        match event {
            Event::Person(turn) => {
                if turn is Lock && self.known_door() == Some(Door::Open) {
                    one_more_act(before, now, event, acts, Act::Refuse);
                    let new = acts.push(Act::Refuse);
                    let history = before.plus(Moment { now, event, acts: new });
                    assert(history.act_is_right(acts.len() as int));
                    sent_still_agrees(self, old, history);
                    assert(forall|l: int| 0 <= l < acts.len() ==> new[l] == acts[l]);
                    assert forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: new }, k) by {}
                    assert(new[acts.len() as int] is Refuse);
                } else {
                    ends_right_if(self, before, now, event, acts, Outcome::Replaced);
                    let (keeper, ended) = self.ends(Outcome::Replaced, acts);
                    let sent = Sent { turn, by_rule: false, at: now, taken: None };
                    assert(!has_move(ended)) by {
                        assert(forall|l: int| 0 <= l < acts.len() ==> ended[l] == acts[l]);
                    }
                    let new = ended.push(Act::Move(turn));
                    assert forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts: new }, k) by {
                        assert(forall|l: int| 0 <= l < ended.len() ==> new[l] == ended[l]);
                    }
                    moves_right(keeper, before, now, event, ended, sent);
                    assert(new[ended.len() as int] is Move);
                    assert(is_person_order(Moment { now, event, acts: new }, ended.len() as int));
                }
            },
            Event::Taken => {
                let keeper = self.hears(now, event, acts).0;
                if self.sent is Some && self.sent->0.taken is None {
                    let order = old.on_its_way()->0;
                    assert(keeper.sent->0.taken == Some(now));
                    assert(taken_at(old, order.given, old.end(), keeper.sent->0.taken->0));
                    assert(keeper.sent_agrees(old));
                } else {
                    assert(keeper == self);
                }
                assert(so_far(keeper, before, now, event, acts));
            },
            Event::Forget => {
                assert(so_far(self.hears(now, event, acts).0, before, now, event, self.hears(now, event, acts).1));
            },
            _ => {
                assert(so_far(self.hears(now, event, acts).0, before, now, event, self.hears(now, event, acts).1));
            },
        }
    }

    /// After the event.
    proof fn finishes_right(self, before: History, now: u64, event: Event, acts: Seq<Act>)
        requires
            before.moments.len() > 0,
            self.now == now,
            so_far(self, before, now, event, acts),
            self.sensors_agree(before.plus(Moment { now, event, acts })),
            event is Person ==> has_move(acts) || self.known_door() == Some(Door::Open),
            forall|k: int| !#[trigger] is_rule_order(Moment { now, event, acts }, k),
            is_answered(Moment { now, event, acts }, self.known_door() == Some(Door::Open)),
        ensures
            ({
                let (four, ended) = self.waits().looks_after_order(acts);
                let five = four.counts_tries();
                let (keeper, new) = five.locks(ended);
                &&& so_far(keeper, before, now, event, new)
                &&& has_rule_order(Moment { now, event, acts: new }) <==> five.may_lock()
                &&& forall|k: int| #[trigger] is_rule_order(Moment { now, event, acts: new }, k) ==> k == new.len() - 1
                &&& is_answered(Moment { now, event, acts: new }, self.known_door() == Some(Door::Open))
            }),
    {
        let old = before.plus(Moment { now, event, acts });
        let three = self.waits();
        if three.sent is Some && three.is_over(three.sent->0) is Some {
            if !three.sent->0.by_rule {
                three.answers_are_told(old);
            }
            ends_right(three, before, now, event, acts, three.is_over(three.sent->0)->0);
        }
        let (four, ended) = three.looks_after_order(acts);
        let five = four.counts_tries();
        let is_open = self.known_door() == Some(Door::Open);
        if ended.len() > acts.len() {
            one_more_act(before, now, event, acts, ended.last());
            stays_answered(now, event, acts, ended.last(), is_open);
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
            stays_answered(now, event, ended, Act::Move(Turn::Lock), is_open);
            assert forall|k: int| #[trigger] is_rule_order(Moment { now, event, acts: new }, k) implies k == new.len() - 1 by {
                if k < ended.len() {
                    same_rule_order(Moment { now, event, acts: ended }, Moment { now, event, acts: new }, k);
                }
            }
            moves_right(five, before, now, event, ended, Sent { turn: Turn::Lock, by_rule: true, at: now, taken: None });
        }
    }
}

proof fn ends_right_if(keeper: Memory, before: History, now: u64, event: Event, acts: Seq<Act>, outcome: Outcome)
    requires
        before.moments.len() > 0,
        so_far(keeper, before, now, event, acts),
        !(outcome is Done) && !(outcome is Jammed),
    ensures
        ({
            let (after, now_acts) = keeper.ends(outcome, acts);
            so_far(after, before, now, event, now_acts)
        }),
{
    ends_right(keeper, before, now, event, acts, outcome);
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
                &&& after.history@.acts_are_right()
                &&& has_rule_order(after.history@.last()) <==> self.decides(now, event).may_lock()
                &&& forall|k: int, l: int| #[trigger]
                    is_rule_order(after.history@.last(), k) && #[trigger] is_rule_order(after.history@.last(), l) ==> k == l
                &&& is_answered(after.history@.last(), after.known_door() == Some(Door::Open))
            }),
    {
        hide(History::known_since);
        let (two, acts) = self.just_before(now);
        self.starts_right(now, event);
        two.hears_right(self.history@, now, event, acts);
        let (three, acts) = two.hears(now, event, acts);
        self.sensors_stay(now, event, acts);
        self.sensors_next(now, event);
        three.only_events_change_sensors(acts);
        three.finishes_right(self.history@, now, event, acts);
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

    proof fn order_next(self, now: u64, event: Event)
        requires
            self.sent is Some && self.sent->0.by_rule ==> self.sent->0.turn is Lock,
        ensures
            ({
                let after = self.after(now, event);
                let acts = after.history@.last().acts;
                let locks = self.decides(now, event).may_lock();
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
        hide(Memory::waits);
        hide(Memory::looks_after_order);
        let (one, acts1) = self.starts(now);
        let (two, acts2) = one.waits().looks_after_order(acts1);
        let (three, acts3) = two.hears(now, event, acts2);
        let (four, acts4) = three.waits().looks_after_order(acts3);
        self.sensors_next(now, event);
        self.waiting_next(now, event);
        one.some_steps_leave_tries(acts1);
        one.waits().some_steps_leave_tries(acts1);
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
        assert(after == Memory { history: after.history, ..five.locks(acts4).0 });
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

    /// Promise 3, the rest of 4, and what is remembered about a rule's order.
    proof fn order_is_safe(self, now: u64, event: Event)
        requires
            self.agrees(),
        ensures
            ({
                let after = self.after(now, event);
                &&& after.order_agrees(after.history@)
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
        next.follows_4_first();
        earlier_moments_stay(before, next.last());
        known_since_now(about_door(), after.door.max_age, next, Door::Closed);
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
        history.follows_1();
        history.follows_5();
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
    proof fn follows_1(self)
        requires
            self.acts_are_right(),
        ensures
            self.unlocks_only_for_a_person(),
    {
        assert forall|k: int| #[trigger] self.gives(k, Turn::Unlock) implies {
            &&& self.last().event == Event::Person(Turn::Unlock)
            &&& forall|l: int| #[trigger] self.gives(l, Turn::Unlock) ==> l == k
        } by {
            assert(self.act_is_right(k));
            assert forall|l: int| #[trigger] self.gives(l, Turn::Unlock) implies l == k by {
                assert(self.act_is_right(l));
                assert(self.last().acts[k] is Move && self.last().acts[l] is Move);
            }
        }
    }

    proof fn follows_4_first(self)
        requires
            self.acts_are_right(),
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
            assert(self.act_is_right(k));
        }
    }

    proof fn follows_5(self)
        requires
            self.acts_are_right(),
        ensures
            self.an_answer_is_about_the_order(),
    {
        assert forall|k: int| 0 <= k < self.last().acts.len() implies (#[trigger] self.last().acts[k] matches Act::End(
            outcome,
        ) ==> (self.order_after(k) matches Some(order) ==> !order.by_rule ==> self.told(order, outcome))) by {
            assert(self.act_is_right(k));
        }
    }
}

} // verus!
