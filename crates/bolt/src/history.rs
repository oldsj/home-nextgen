//! What is promised about the bolt, for people to read. First what the words mean, then the promises, one `spec fn` each.
//!
//! Everything here looks only at the history: what happened, when, and what the keeper said to do. Nothing looks into the
//! keeper. So the promises would mean the same for one that is written in another way. Nothing here is in the program.
//!
//! Each promise is about the last moment of a history. [`Keeper::step`](crate::Keeper::step) keeps them all at every step, so
//! they hold for every moment. `docs/design.md` has them in plain words, with the same numbers.
use vstd::prelude::*;

#[cfg(verus_keep_ghost)]
use crate::latest::Report;
use crate::words::{Act, Event, Limits, Turn};
#[cfg(verus_keep_ghost)]
use crate::words::{Alert, Bolt, Door, Look, Outcome};

verus! {

/// One event, when the keeper heard of it, and what it said to do.
pub ghost struct Moment {
    pub now: u64,
    pub event: Event,
    pub acts: Seq<Act>,
}

/// Everything that happened since the keeper was made. Moment 0 is its start, when nothing was known: a `Forget`.
pub ghost struct History {
    pub limits: Limits,
    pub moments: Seq<Moment>,
}

/// An order on its way.
pub ghost struct Order {
    pub turn: Turn,
    /// Auto-lock gave it, and not a person.
    pub by_rule: bool,
    /// The number of the moment when it was given.
    pub given: int,
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: time
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// The number of the last moment.
    pub open spec fn end(self) -> int {
        self.moments.len() - 1
    }

    pub open spec fn last(self) -> Moment {
        self.moments[self.end()]
    }

    pub open spec fn now(self) -> int {
        self.last().now as int
    }

    /// The history as it was right after moment `n`.
    pub open spec fn until(self, n: int) -> History {
        History { limits: self.limits, moments: self.moments.take(n + 1) }
    }

    /// The history without its last moment.
    pub open spec fn before(self) -> History {
        self.until(self.end() - 1)
    }

    /// The clock was set back just before moment `i`.
    pub open spec fn went_back(self, i: int) -> bool {
        0 < i && self.moments[i].now < self.moments[i - 1].now
    }

    /// Nothing from before the last moment counts any more: a sleep, or a clock that was set back.
    pub open spec fn starts_over(self) -> bool {
        self.last().event is Forget || self.went_back(self.end())
    }

    /// `time` is when moment `n` was, or after that and not later than the next one.
    pub open spec fn passes(self, n: int, time: int) -> bool {
        ||| time == self.moments[n].now
        ||| n < self.end() && self.moments[n].now <= time <= self.moments[n + 1].now
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: what is known
// ---------------------------------------------------------------------------------------------------------------------------
/// What a report about the door says, out of an event.
pub open spec fn about_door() -> spec_fn(Event) -> Option<Report<Door>> {
    |event: Event|
        match event {
            Event::Door(report) => Some(report),
            _ => None,
        }
}

/// The same for the bolt.
pub open spec fn about_bolt() -> spec_fn(Event) -> Option<Report<Bolt>> {
    |event: Event|
        match event {
            Event::Bolt(report) => Some(report),
            _ => None,
        }
}

impl History {
    /// What moment `i` tells about the door or the bolt, and since when that is true. Most often that is what a report says.
    /// But after `Forget`, a clock that was set back, or a report from the future, the news is that nothing is known: `None`
    /// inside, from now on. A report that comes with a clock that was set back only counts if it is from now.
    pub open spec fn news<T>(self, report: spec_fn(Event) -> Option<Report<T>>, i: int) -> Option<Report<Option<T>>> {
        let now = self.moments[i].now;
        match report(self.moments[i].event) {
            Some(report) if report.at == now || report.at < now && !self.went_back(i) => Some(
                Report { value: Some(report.value), at: report.at },
            ),
            None if !self.went_back(i) && !(self.moments[i].event is Forget) => None,
            _ => Some(Report { value: None, at: now }),
        }
    }

    /// Moment `i` brought the newest news: the clock wasn't set back since, and no other news since it last was is from a later
    /// time. If two are from the same time, the one that came last counts.
    pub open spec fn newest<T>(self, report: spec_fn(Event) -> Option<Report<T>>, i: int) -> bool {
        &&& 0 <= i <= self.end() && self.news(report, i) is Some
        &&& forall|j: int| i < j <= self.end() ==> !#[trigger] self.went_back(j)
        &&& forall|j: int|
            0 <= j <= self.end() && self.one_clock(j) ==> (#[trigger] self.news(report, j) matches Some(other) ==> {
                ||| other.at < self.news(report, i)->0.at
                ||| other.at == self.news(report, i)->0.at && j <= i
            })
    }

    /// The clock wasn't set back since moment `j`.
    pub open spec fn one_clock(self, j: int) -> bool {
        forall|c: int| j < c <= self.end() ==> !#[trigger] self.went_back(c)
    }

    /// The newest news says `state`, and it isn't too old at this time, which is now or before the next moment.
    pub open spec fn known<T>(
        self,
        report: spec_fn(Event) -> Option<Report<T>>,
        max_age: u64,
        time: int,
        state: T,
    ) -> bool {
        exists|i: int| #[trigger]
            self.newest(report, i) && self.news(report, i)->0.value == Some(state) && self.news(report, i)->0.at <= time
                <= self.news(report, i)->0.at + max_age
    }

    pub open spec fn door_known(self, time: int, state: Door) -> bool {
        self.known(about_door(), self.limits.door_max_age, time, state)
    }

    pub open spec fn bolt_known(self, time: int, state: Bolt) -> bool {
        self.known(about_bolt(), self.limits.bolt_max_age, time, state)
    }

    /// This was known at every point in time from moment `s` until now: right after each moment, and all the time up to the next.
    pub open spec fn known_since<T>(
        self,
        report: spec_fn(Event) -> Option<Report<T>>,
        max_age: u64,
        s: int,
        state: T,
    ) -> bool {
        forall|n: int, time: int|
            s <= n <= self.end() && #[trigger] self.passes(n, time) ==> self.until(n).known(report, max_age, time, state)
    }

    pub open spec fn closed_since(self, s: int) -> bool {
        self.known_since(about_door(), self.limits.door_max_age, s, Door::Closed)
    }

    pub open spec fn unlocked_since(self, s: int) -> bool {
        self.known_since(about_bolt(), self.limits.bolt_max_age, s, Bolt::Unlocked)
    }

    /// After moment `s`, no report said that the door wasn't closed. Not even one that came late.
    pub open spec fn no_word_against_closed(self, s: int) -> bool {
        forall|j: int|
            s < j <= self.end() ==> (#[trigger] self.moments[j].event matches Event::Door(report) ==> report.value
                is Closed)
    }

    /// The same for a bolt that wasn't unlocked.
    pub open spec fn no_word_against_unlocked(self, s: int) -> bool {
        forall|j: int|
            s < j <= self.end() ==> (#[trigger] self.moments[j].event matches Event::Bolt(report) ==> report.value
                is Unlocked)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: orders
// ---------------------------------------------------------------------------------------------------------------------------
/// Act `k` of this moment is the order that a person asked for just then: the same turn, and the first order.
pub open spec fn is_person_order(moment: Moment, k: int) -> bool {
    &&& 0 <= k < moment.acts.len()
    &&& moment.acts[k] matches Act::Move(turn) && moment.event == Event::Person(turn)
    &&& forall|l: int| 0 <= l < k ==> !(#[trigger] moment.acts[l] is Move)
}

/// Any other order is a rule's.
pub open spec fn is_rule_order(moment: Moment, k: int) -> bool {
    0 <= k < moment.acts.len() && moment.acts[k] is Move && !is_person_order(moment, k)
}

pub open spec fn has_rule_order(moment: Moment) -> bool {
    exists|k: int| #[trigger] is_rule_order(moment, k)
}

impl History {
    /// The order on its way after the first `k` acts of the last moment: the last one that was given, if it didn't end since.
    pub open spec fn order_after(self, k: int) -> Option<Order>
        decreases self.moments.len(), k,
    {
        if self.moments.len() == 0 {
            None
        } else if k <= 0 {
            self.before().order_after(self.before().last().acts.len() as int)
        } else {
            match self.last().acts[k - 1] {
                Act::Move(turn) => Some(
                    Order { turn, by_rule: is_rule_order(self.last(), k - 1), given: self.end() },
                ),
                Act::End(_) => None,
                Act::Refuse => self.order_after(k - 1),
            }
        }
    }

    /// The order on its way now.
    pub open spec fn on_its_way(self) -> Option<Order> {
        self.order_after(self.last().acts.len() as int)
    }

    /// Act `k` of the last moment says that this order is over, and why.
    pub open spec fn ends(self, k: int, order: Order, outcome: Outcome) -> bool {
        0 <= k < self.last().acts.len() && self.last().acts[k] == Act::End(outcome) && self.order_after(k) == Some(order)
    }

    /// When a driver last took an order to unlock. `None`: never, or not since the clock was set back.
    pub open spec fn unlock_taken(self) -> Option<u64>
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 || self.went_back(self.end()) {
            None
        } else if self.last().event is Taken && (self.on_its_way() matches Some(order) && order.turn is Unlock) {
            Some(self.last().now)
        } else {
            self.before().unlock_taken()
        }
    }

    /// A driver took an order to unlock, and there is no news about the bolt from after that. So the bolt may be in by now,
    /// whatever was known before.
    pub open spec fn may_have_unlocked(self) -> bool {
        self.unlock_taken() matches Some(taken) && self.newest_at(about_bolt()) <= taken
    }

    /// The same as `bolt_known`, but such an unlock ends a "locked". This is what people are told, and what 11 goes by.
    ///
    /// Everything else goes by `bolt_known`, and so counts what the lock did say: a rule gets its new tries from a "locked", an
    /// alert ends with it, and a bolt that was out in an open door still was.
    pub open spec fn bolt_still_known(self, time: int, state: Bolt) -> bool {
        self.bolt_known(time, state) && !(state is Locked && self.may_have_unlocked())
    }

    /// Its driver took this order at moment `t`.
    pub open spec fn was_taken(self, order: Order, t: int) -> bool {
        order.given < t <= self.end() && self.moments[t].event is Taken
    }

    /// The bolt is known to be in this state now, and that is news about this order. For a person's order: the lock said it about a
    /// time after its driver took the order. A rule only orders while the bolt is known to be unlocked, so for its order any other
    /// state is news.
    pub open spec fn is_answered(self, order: Order, state: Bolt) -> bool {
        &&& self.bolt_known(self.now(), state)
        &&& order.by_rule || exists|t: int| #[trigger]
            self.was_taken(order, t) && self.moments[t].now < self.newest_at(about_bolt())
    }
}

/// Where the bolt has to be when this is done.
pub open spec fn goal(turn: Turn) -> Bolt {
    match turn {
        Turn::Lock => Bolt::Locked,
        Turn::Unlock => Bolt::Unlocked,
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: tries and jams
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// The bolt is known to be locked, or the door to be open. This ends an alert and gives auto-lock new tries.
    pub open spec fn is_good(self) -> bool {
        self.bolt_known(self.now(), Bolt::Locked) || self.door_known(self.now(), Door::Open)
    }

    /// How many orders a rule gave since that was last so.
    pub open spec fn rule_orders(self) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 || self.is_good() {
            0
        } else {
            self.before().rule_orders() + if has_rule_order(self.last()) {
                1int
            } else {
                0
            }
        }
    }

    /// The bolt was last known to be locked, or the door to be open, by a report from this time, or by an older one. At first it
    /// is the time of the start.
    pub open spec fn good_at(self) -> int
        decreases self.moments.len(), 1int,
    {
        let before = self.good_before();
        let locked = if self.bolt_known(self.now(), Bolt::Locked) {
            self.newest_at(about_bolt())
        } else {
            before
        };
        let open = if self.door_known(self.now(), Door::Open) {
            self.newest_at(about_door())
        } else {
            before
        };
        larger(before, larger(locked, open))
    }

    /// The same, just before the last moment. When the clock is set back, it can't be later than now.
    pub open spec fn good_before(self) -> int
        decreases self.moments.len(), 0int,
    {
        if self.moments.len() <= 1 {
            self.now()
        } else if self.went_back(self.end()) && self.now() < self.before().good_at() {
            self.now()
        } else {
            self.before().good_at()
        }
    }

    /// The time of the newest news.
    pub open spec fn newest_at<T>(self, report: spec_fn(Event) -> Option<Report<T>>) -> int {
        self.news(report, choose|i: int| #[trigger] self.newest(report, i))->0.at as int
    }

    /// The lock says now that the bolt jammed, and not before the bolt was last locked or the door open. It can be a late
    /// report, or one with a wrong time in the future: something pushed against the bolt.
    pub open spec fn jam_reported(self) -> bool {
        self.last().event matches Event::Bolt(report) && report.value is Jammed && report.at >= self.good_before()
    }

    /// The bolt jammed, and since then it wasn't locked and the door wasn't open: it is known to be jammed now, or it was at
    /// moment `j`, or a report said so then.
    pub open spec fn jammed(self) -> bool {
        ||| self.bolt_known(self.now(), Bolt::Jammed)
        ||| exists|j: int| #[trigger] self.jammed_at(j)
    }

    pub open spec fn jammed_at(self, j: int) -> bool {
        &&& 0 <= j <= self.end()
        &&& self.until(j).bolt_known(self.until(j).now(), Bolt::Jammed) || self.until(j).jam_reported() && !self.until(
            j,
        ).is_good()
        &&& forall|n: int| j < n <= self.end() ==> !(#[trigger] self.until(n)).is_good()
    }

    /// A rule used up its tries, and the last one was over at some moment `j` with no other order on its way. Since then the bolt
    /// wasn't locked and the door wasn't open.
    pub open spec fn gave_up(self) -> bool {
        exists|j: int| #[trigger] self.gave_up_at(j)
    }

    pub open spec fn gave_up_at(self, j: int) -> bool {
        &&& 0 < j <= self.end()  // With no tries at all, the alert comes with the first event, and not before.
        &&& self.until(j).rule_orders() >= self.limits.tries && self.until(j).on_its_way() is None
        &&& forall|n: int| j < n <= self.end() ==> !(#[trigger] self.until(n)).is_good()
    }

    /// Since moment `s`, at least the whole delay ago, the door was known to be closed and the bolt to be unlocked, and no person
    /// gave an order after it.
    pub open spec fn waited(self, s: int) -> bool {
        &&& 0 <= s <= self.end()
        &&& self.closed_since(s) && self.unlocked_since(s) && self.no_person_since(s)
        &&& self.limits.delay matches Some(delay) && self.now() - self.moments[s].now >= delay
    }

    pub open spec fn no_person_since(self, s: int) -> bool {
        forall|j: int| s < j <= self.end() ==> !(#[trigger] self.moments[j].event is Person)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: locked
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// The bolt was known to be out while the door was known to be open, and since then it wasn't known to be unlocked. So when the
    /// door is "closed", it may only lean on its own bolt. Nothing else ends that: no sleep, and no silence.
    pub open spec fn may_lean_on_bolt(self) -> bool
        decreases self.moments.len(),
    {
        self.moments.len() > 0 && !self.bolt_known(self.now(), Bolt::Unlocked) && (self.before().may_lean_on_bolt()
            || self.door_known(self.now(), Door::Open) && self.bolt_known(self.now(), Bolt::Locked))
    }

    /// At this time, the door is known to be closed and the bolt to be locked, also after the last unlock, and the bolt holds the
    /// door. Nothing less will do: a bolt can be out in an open door, and then the lock says "locked" too.
    pub open spec fn is_locked(self, time: int) -> bool {
        self.door_known(time, Door::Closed) && self.bolt_still_known(time, Bolt::Locked) && !self.may_lean_on_bolt()
    }

    /// For how long the door has been known to be locked by now, without a break: right after each moment, and all the time up to
    /// the next. A person's order to lock that failed is a break too, because then nobody knows what the lock's word is worth.
    pub open spec fn locked_for(self) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() <= 1 || self.went_back(self.end()) || !self.before().is_locked(self.now()) || !self.is_locked(
            self.now(),
        ) || self.a_lock_failed() {
            0
        } else {
            self.before().locked_for() + self.just_passed()
        }
    }

    /// The time from the moment before the last to the last. A clock that was set back doesn't say how long that was.
    pub open spec fn just_passed(self) -> int {
        if self.moments.len() <= 1 || self.went_back(self.end()) {
            0
        } else {
            self.now() - self.before().now()
        }
    }

    /// The door is known to be locked, and that lasts. A "locked" that comes and goes isn't worth much.
    pub open spec fn is_surely_locked(self) -> bool {
        self.is_locked(self.now()) && self.locked_for() >= self.limits.believe_after
    }

    /// How much time has passed since that was last so, or since the start. Nothing else starts it over: no sleep, no clock that is
    /// set back, no silence, no open door and no short "locked".
    pub open spec fn not_locked_for(self) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 || self.is_surely_locked() {
            0
        } else {
            self.before().not_locked_for() + self.just_passed()
        }
    }

    /// A person's order to lock ended just now, and it isn't known that the lock did it. If a person gave the next order, that one
    /// counts.
    pub open spec fn a_lock_failed(self) -> bool {
        exists|k: int, order: Order, outcome: Outcome| #[trigger] self.ends(k, order, outcome) && fails_to_lock(order, outcome)
    }

    /// That was so at some moment, and since then the door wasn't surely locked.
    pub open spec fn was_asked_in_vain(self) -> bool
        decreases self.moments.len(),
    {
        self.moments.len() > 0 && (self.a_lock_failed() || !self.is_surely_locked() && self.before().was_asked_in_vain())
    }
}

pub open spec fn fails_to_lock(order: Order, outcome: Outcome) -> bool {
    order.turn is Lock && !order.by_rule && !(outcome is Done) && !(outcome is Replaced)
}

pub open spec fn larger(a: int, b: int) -> int {
    if a >= b {
        a
    } else {
        b
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The promises
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// 1. An unlock comes only from a person's order to unlock, and once.
    pub open spec fn unlocks_only_for_a_person(self) -> bool {
        forall|k: int| #[trigger]
            self.gives(k, Turn::Unlock) ==> {
                &&& self.last().event == Event::Person(Turn::Unlock)
                &&& forall|l: int| #[trigger] self.gives(l, Turn::Unlock) ==> l == k
            }
    }

    pub open spec fn gives(self, k: int, turn: Turn) -> bool {
        0 <= k < self.last().acts.len() && self.last().acts[k] == Act::Move(turn)
    }

    /// 2. A rule orders only after the whole delay with the door known to be closed and the bolt known to be unlocked, and no
    /// person's order in it. And no report said otherwise, not even a late one.
    pub open spec fn a_rule_waits(self) -> bool {
        has_rule_order(self.last()) ==> exists|s: int| #[trigger]
            self.waited(s) && self.no_word_against_closed(s) && self.no_word_against_unlocked(s)
    }

    /// 3. A rule's order lives only while the door is known to be closed. A person's order to lock never lives while it is known
    /// to be open.
    ///
    /// Time alone tells the keeper nothing. So when the last "closed" gets too old, a rule's order lives until the next event,
    /// and then it ends, even if that event says "closed" again.
    pub open spec fn no_order_moves_an_open_door(self) -> bool {
        &&& self.on_its_way() matches Some(order) ==> {
            &&& order.by_rule ==> self.closed_since(order.given) && self.no_word_against_closed(order.given)
            &&& order.turn is Lock ==> forall|time: int| self.now() <= time ==> !#[trigger] self.door_known(time, Door::Open)
        }
        // Nor is one given then, not even one that ends in the same moment.
        &&& forall|k: int| #[trigger] self.gives(k, Turn::Lock) ==> !self.door_known(self.now(), Door::Open)
    }

    /// 4. There is at most one order. Each ends once, before the next one, and at the latest with the first event after its time
    /// is up.
    pub open spec fn one_order_at_a_time(self) -> bool {
        &&& forall|k: int|
            0 <= k < self.last().acts.len() ==> match #[trigger] self.last().acts[k] {
                Act::Move(_) => self.order_after(k) is None,
                Act::End(_) => self.order_after(k) is Some,
                Act::Refuse => true,
            }
        &&& self.on_its_way() matches Some(order) ==> order.given == self.end() || self.now()
            - self.moments[order.given].now < self.limits.confirm_within
    }

    /// 5. A person hears "done" or "jammed" only because of something the lock said after its driver took that order, and only
    /// while that is what is known. A rule's order ends that way only while that is known, too. And as soon as the lock has said
    /// so, the order is over.
    pub open spec fn an_answer_is_about_the_order(self) -> bool {
        &&& forall|k: int, order: Order, outcome: Outcome| #[trigger]
            self.ends(k, order, outcome) ==> match outcome {
                Outcome::Done => self.is_answered(order, goal(order.turn)),
                Outcome::Jammed => self.is_answered(order, Bolt::Jammed),
                _ => true,
            }
        &&& self.on_its_way() matches Some(order) ==> !self.is_answered(order, goal(order.turn)) && !self.is_answered(
            order,
            Bolt::Jammed,
        )
    }

    /// 6. After three orders of a rule, or a jam from after the bolt was last locked or the door open, there is no other until
    /// the bolt is locked or the door open. The three are `limits.tries`.
    pub open spec fn a_rule_gives_up(self) -> bool {
        &&& has_rule_order(self.last()) ==> !self.jammed() && self.rule_orders() <= self.limits.tries
        // There are never two in one moment, so `rule_orders` counts them all.
        &&& forall|k: int, l: int| #[trigger]
            is_rule_order(self.last(), k) && #[trigger] is_rule_order(self.last(), l) ==> k == l
    }

    /// There is an alert at once for a jam, and for the three as soon as the last is over and no other order is on its way.
    /// Otherwise there is none. [`Keeper::alert`](crate::Keeper::alert) always gives this one.
    pub open spec fn alert(self) -> Option<Alert> {
        if self.jammed() {
            Some(Alert::Jammed)
        } else if self.gave_up() {
            Some(Alert::NotLocking)
        } else {
            None
        }
    }

    /// 7. When 2 holds, no late report said otherwise, no other order is on its way and there are tries left, the order does
    /// come. So after each moment one of these isn't so, or an order is on its way.
    pub open spec fn a_rule_does_lock(self) -> bool {
        (exists|s: int| #[trigger]
            self.waited(s) && self.no_word_against_closed(s) && self.no_word_against_unlocked(s))
            && !self.jammed() && self.rule_orders() < self.limits.tries ==> self.on_its_way() is Some
    }

    /// 8. After a sleep, or a clock that was set back, no order from before it is on its way.
    pub open spec fn no_order_outlives_a_sleep(self) -> bool {
        self.starts_over() ==> (self.on_its_way() matches Some(order) ==> order.given == self.end())
    }

    /// 9. Every order that ends in another way than in 5 does so for the reason that it gives. "Not confirmed": its time is up.
    /// "Door not closed": it is an order to lock, and the door is known to be open, or for a rule's order, it wasn't known to be
    /// closed all the time or a report said otherwise. "Replaced": a person gave the next order just then. "Forgotten": it is from
    /// before a sleep or a clock that was set back.
    pub open spec fn every_reason_is_true(self) -> bool {
        forall|k: int, order: Order, outcome: Outcome| #[trigger]
            self.ends(k, order, outcome) ==> match outcome {
                Outcome::Done | Outcome::Jammed => true,
                Outcome::NotConfirmed => self.now() - self.moments[order.given].now >= self.limits.confirm_within,
                Outcome::DoorNotClosed => order.turn is Lock && if order.by_rule {
                    !(self.closed_since(order.given) && self.no_word_against_closed(order.given))
                } else {
                    self.door_known(self.now(), Door::Open)
                },
                Outcome::Replaced => exists|j: int| k < j && #[trigger] is_person_order(self.last(), j),
                Outcome::Forgotten => self.starts_over() && order.given < self.end(),
            }
    }

    /// 10. A person's order always goes out, unless it is to lock and the door is known to be open. That is the only one that is
    /// refused, so nobody is kept in.
    pub open spec fn a_person_is_answered(self) -> bool {
        &&& self.last().event is Person ==> {
            ||| exists|k: int| #[trigger] is_person_order(self.last(), k)
            ||| exists|k: int| #[trigger] self.refuses(k)
        }
        &&& forall|k: int| #[trigger]
            self.refuses(k) ==> self.last().event == Event::Person(Turn::Lock) && self.door_known(self.now(), Door::Open)
    }

    pub open spec fn refuses(self, k: int) -> bool {
        0 <= k < self.last().acts.len() && self.last().acts[k] is Refuse
    }

    /// 11. Somebody hears of it when the door isn't known to be locked, whatever the reason. When it wasn't surely locked at any
    /// moment after moment `s`, and that is `limits.too_long` ago, somebody should look. And at once when a person's order to
    /// lock fails.
    pub open spec fn somebody_hears(self) -> bool {
        &&& forall|s: int| #[trigger] self.not_locked_since(s) && self.now() - self.moments[s].now >= self.limits.too_long
            ==> self.needs_a_look().too_long
        &&& self.a_lock_failed() ==> self.needs_a_look().lock_failed
    }

    pub open spec fn not_locked_since(self, s: int) -> bool {
        &&& 0 <= s <= self.end()
        &&& forall|n: int| s < n <= self.end() ==> !(#[trigger] self.until(n)).is_surely_locked()
    }

    /// Both for as long as 11 needs them, and no longer. [`Keeper::needs_a_look`](crate::Keeper::needs_a_look) always gives this.
    /// The alert of 6 has no part in it.
    pub open spec fn needs_a_look(self) -> Look {
        Look { lock_failed: self.was_asked_in_vain(), too_long: self.not_locked_for() >= self.limits.too_long }
    }

    pub open spec fn keeps_every_promise(self) -> bool {
        &&& self.unlocks_only_for_a_person()
        &&& self.a_rule_waits()
        &&& self.no_order_moves_an_open_door()
        &&& self.one_order_at_a_time()
        &&& self.an_answer_is_about_the_order()
        &&& self.a_rule_gives_up()
        &&& self.a_rule_does_lock()
        &&& self.no_order_outlives_a_sleep()
        &&& self.every_reason_is_true()
        &&& self.a_person_is_answered()
        &&& self.somebody_hears()
    }
}

} // verus!
