//! The one way to the bolt. `history.rs` says what is promised about it.
use alloc::vec::Vec;

use vstd::prelude::*;

use crate::history::History;
#[cfg(verus_keep_ghost)]
use crate::history::Moment;
use crate::latest::Latest;
use crate::words::{Act, Alert, Bolt, Door, Event, Limits, Look, Outcome, Turn};

verus! {

#[derive(Clone, Copy, Debug)]
pub(crate) struct Sent {
    pub(crate) turn: Turn,
    pub(crate) by_rule: bool,
    pub(crate) at: u64,
    pub(crate) taken: Option<u64>,
}

/// Looks after one bolt and its door.
///
/// Auto-lock orders the bolt to lock when, for the whole delay and without a break, the door was known to be closed and the bolt
/// was known to be unlocked. Anything that breaks this starts the delay again: another state, silence, a late report that says
/// otherwise, a person's order, a restart, time that goes backwards.
#[derive(Clone, Copy)]
pub struct Keeper {
    memory: Memory,
}

/// What a keeper remembers. In the middle of a step it may not make sense yet, so it is apart.
#[derive(Clone, Copy)]
pub(crate) struct Memory {
    pub(crate) limits: Limits,
    pub(crate) now: u64,
    pub(crate) door: Latest<Door>,
    pub(crate) bolt: Latest<Bolt>,
    /// Since when the door is known closed and the bolt known unlocked, without a break.
    pub(crate) waiting_since: Option<u64>,
    /// The one order on its way.
    pub(crate) sent: Option<Sent>,
    /// Orders by auto-lock since the bolt was last locked or the door last open. A jam uses them all up.
    pub(crate) tries: u8,
    pub(crate) alert: Option<Alert>,
    /// The newest report that the bolt is locked or the door open. A jam before that is over. One from later still alerts, even
    /// if the door stayed open after that report: rather too often than too rarely.
    pub(crate) good_at: u64,
    /// For how long the door has been known to be locked, without a break.
    pub(crate) locked_for: u64,
    /// How much time has passed since that was last long enough to believe it.
    pub(crate) not_locked_for: u64,
    /// A person's order to lock failed in this step.
    pub(crate) failed: bool,
    /// One did, and since then the door wasn't surely locked.
    pub(crate) in_vain: bool,
    /// The bolt was out in an open door, and since then it wasn't known to be unlocked.
    pub(crate) may_lean: bool,
    /// When a driver last took an order to unlock.
    pub(crate) unlock_taken: Option<u64>,
    /// Everything that happened, for the proof. It isn't in the program.
    pub(crate) history: Ghost<History>,
}

impl Keeper {
    /// Every keeper there is: what it remembers agrees with its history, and that keeps every promise. The prover sees to it
    /// wherever one is made or changed.
    #[verifier::type_invariant]
    spec fn is_sound(self) -> bool {
        self.memory.agrees() && self.history().keeps_every_promise()
    }

    /// Everything that happened to it.
    pub closed spec fn history(self) -> History {
        self.memory.history@
    }

    /// Nothing is known at first, so after a restart the delay starts again.
    pub fn new(limits: Limits, now: u64) -> (new: Self)
        ensures
            new.history() == (History { limits, moments: seq![Moment { now, event: Event::Forget, acts: seq![] }] }),
            new.history().keeps_every_promise(),
    {
        let memory = Memory {
            limits,
            now,
            door: Latest::new(limits.door_max_age, now),
            bolt: Latest::new(limits.bolt_max_age, now),
            waiting_since: None,
            sent: None,
            tries: 0,
            alert: None,
            good_at: now,
            locked_for: 0,
            not_locked_for: 0,
            failed: false,
            in_vain: false,
            may_lean: false,
            unlock_taken: None,
            history: Ghost(History { limits, moments: seq![Moment { now, event: Event::Forget, acts: seq![] }] }),
        };
        proof {
            memory.starts_sound();
        }
        Keeper { memory }
    }

    pub fn door(&self) -> (door: Door)
        ensures
            forall|state: Door| !(state is Unknown) ==> (state == door <==> #[trigger] self.history().door_known(
                self.history().now(),
                state,
            )),
    {
        proof {
            use_type_invariant(self);
            self.memory.knows_the_door();
        }
        match self.memory.door.get(self.memory.now) {
            Some(door) => door,
            None => Door::Unknown,
        }
    }

    /// Once a driver took an order to unlock, a "locked" from before that is worth nothing.
    pub fn bolt(&self) -> (bolt: Bolt)
        ensures
            forall|state: Bolt| !(state is Unknown) ==> (state == bolt <==> #[trigger] self.history().bolt_still_known(
                self.history().now(),
                state,
            )),
    {
        proof {
            use_type_invariant(self);
            self.memory.knows_the_bolt();
        }
        match self.memory.bolt.get(self.memory.now) {
            Some(Bolt::Locked) if self.memory.may_have_unlocked() => Bolt::Unknown,
            Some(bolt) => bolt,
            None => Bolt::Unknown,
        }
    }

    pub fn alert(&self) -> (alert: Option<Alert>)
        ensures
            alert == self.history().alert(),
    {
        proof {
            use_type_invariant(self);
        }
        self.memory.alert
    }

    /// Whether somebody should look at the door, because it isn't known to be locked.
    pub fn needs_a_look(&self) -> (look: Look)
        ensures
            look == self.history().needs_a_look(),
    {
        proof {
            use_type_invariant(self);
        }
        Look { lock_failed: self.memory.in_vain, too_long: self.memory.not_locked_for >= self.memory.limits.too_long }
    }

    /// Whether the bolt was out in an open door, and wasn't known to be unlocked since then. A closed door may only lean on it.
    pub fn may_lean_on_bolt(&self) -> (may_lean: bool)
        ensures
            may_lean == self.history().may_lean_on_bolt(),
    {
        proof {
            use_type_invariant(self);
        }
        self.memory.may_lean
    }

    /// How many orders auto-lock has given since the bolt was last locked or the door open. After a jam: all it had.
    pub fn tries(&self) -> (tries: u8)
        ensures
            tries == if self.history().jammed() {
                self.history().limits.tries as int
            } else {
                self.history().rule_orders()
            },
    {
        proof {
            use_type_invariant(self);
        }
        self.memory.tries
    }

    /// Takes one event and says what to do. Nothing else may change a keeper.
    pub fn step(&mut self, now: u64, event: Event) -> (acts: Vec<Act>)
        ensures
            final(self).history() == (History {
                limits: old(self).history().limits,
                moments: old(self).history().moments.push(Moment { now, event, acts: acts@ }),
            }),
            final(self).history().keeps_every_promise(),
    {
        proof {
            use_type_invariant(&*self);
        }
        let mut memory = self.memory;
        let acts = memory.step(now, event);
        self.memory = memory;
        acts
    }
}

impl Memory {
    fn step(&mut self, now: u64, event: Event) -> (acts: Vec<Act>)
        requires
            old(self).agrees(),
        ensures
            final(self).agrees(),
            final(self).history@ == (History {
                limits: old(self).history@.limits,
                moments: old(self).history@.moments.push(Moment { now, event, acts: acts@ }),
            }),
            final(self).history@.keeps_every_promise(),
    {
        hide(Memory::agrees);
        hide(History::keeps_every_promise);
        // Each part does what the proof says it does. Here only their order matters.
        hide(Memory::forgets);
        hide(Memory::known_locked);
        hide(Memory::waits);
        hide(Memory::looks_after_order);
        hide(Memory::hears);
        hide(Memory::counts_tries);
        hide(Memory::locks);
        hide(Memory::counts_time);
        let mut acts: Vec<Act> = Vec::new();
        let passed = now.saturating_sub(self.now);
        self.failed = false;
        if now < self.now {
            // The ages of all reports are wrong now.
            self.forget(now, &mut acts);
            self.unlock_taken = None;
        }
        self.now = now;
        proof {
            assert((*self, acts@) == old(self).starts(now));
        }
        let was_locked = self.is_locked();
        // First what the time alone changed. Otherwise a report that ends a long silence would hide that there was one, and an
        // answer that comes too late would still count.
        self.check_waiting();
        self.check_sent(&mut acts);
        proof {
            assert((*self, acts@) == old(self).just_before(now));
        }
        self.hear(now, event, &mut acts);
        self.check_waiting();
        self.check_sent(&mut acts);
        proof {
            assert((*self, acts@) == old(self).just_after(now, event));
        }
        self.check_tries();
        self.auto_lock(&mut acts);
        self.check_locked(passed, was_locked);
        proof {
            assert((*self, acts@) == old(self).steps(now, event));
        }
        self.history = Ghost(
            History {
                limits: old(self).history@.limits,
                moments: old(self).history@.moments.push(Moment { now, event, acts: acts@ }),
            },
        );
        proof {
            assert(*self == old(self).after(now, event));
            old(self).stays_sound(now, event);
        }
        acts
    }

    fn hear(&mut self, now: u64, event: Event, acts: &mut Vec<Act>)
        ensures
            (*final(self), final(acts)@) == old(self).hears(now, event, old(acts)@),
    {
        match event {
            Event::Tick => {},
            Event::Door(report) => {
                // Even a late one: the door wasn't closed all the time, so auto-lock's order should not have been given.
                if !matches!(report.value, Door::Closed) {
                    self.waiting_since = None;
                    if let Some(sent) = self.sent {
                        if sent.by_rule {
                            self.end(Outcome::DoorNotClosed, acts);
                        }
                    }
                }
                self.door.take(now, report);
            },
            Event::Bolt(report) => {
                if !matches!(report.value, Bolt::Unlocked) {
                    self.waiting_since = None;
                }
                self.bolt.take(now, report);
                // Even a late one: something pushed against the bolt.
                if matches!(report.value, Bolt::Jammed) && report.at >= self.good_at {
                    self.jam();
                }
            },
            Event::Person(turn) => self.person(turn, acts),
            Event::Taken => self.taken(now),
            Event::Forget => self.forget(now, acts),
        }
    }

    /// Its driver took the order.
    fn taken(&mut self, now: u64)
        ensures
            *final(self) == old(self).takes(now),
    {
        if let Some(sent) = self.sent {
            if matches!(sent.turn, Turn::Unlock) {
                self.unlock_taken = Some(now);
            }
            if sent.taken.is_none() {
                self.sent = Some(Sent { turn: sent.turn, by_rule: sent.by_rule, at: sent.at, taken: Some(now) });
            }
        }
    }

    /// A person's order.
    ///
    /// Locking is refused while the door is known to be open: the bolt would stick out, hit the frame, and the lock would say
    /// "locked" about an open door. It is allowed while the door is unknown, because a sensor with an empty battery must not keep
    /// a person from locking up at night. Unlocking is never refused, so that nobody is kept in.
    fn person(&mut self, turn: Turn, acts: &mut Vec<Act>)
        ensures
            (*final(self), final(acts)@) == old(self).person_asks(turn, old(acts)@),
    {
        if matches!(turn, Turn::Lock) && matches!(self.door.get(self.now), Some(Door::Open)) {
            acts.push(Act::Refuse);
            return;
        }
        self.end(Outcome::Replaced, acts);
        self.waiting_since = None;
        self.sent = Some(Sent { turn, by_rule: false, at: self.now, taken: None });
        acts.push(Act::Move(turn));
    }

    fn forget(&mut self, now: u64, acts: &mut Vec<Act>)
        ensures
            (*final(self), final(acts)@) == old(self).forgets(now, old(acts)@),
    {
        self.end(Outcome::Forgotten, acts);
        self.door.forget(now);
        self.bolt.forget(now);
        if now < self.good_at {
            self.good_at = now;
        }
    }

    fn end(&mut self, outcome: Outcome, acts: &mut Vec<Act>)
        ensures
            (*final(self), final(acts)@) == old(self).ends(outcome, old(acts)@),
    {
        if let Some(sent) = self.sent {
            if matches!(sent.turn, Turn::Lock) && !sent.by_rule && !matches!(outcome, Outcome::Done | Outcome::Replaced) {
                self.failed = true;
            }
            self.sent = None;
            acts.push(Act::End(outcome));
        }
    }

    /// Whether a driver took an order to unlock, and the lock has said nothing since.
    fn may_have_unlocked(&self) -> (may_have: bool)
        ensures
            may_have == self.may_be_in(),
    {
        match self.unlock_taken {
            Some(taken) => self.bolt.at <= taken,
            None => false,
        }
    }

    /// Whether the door is locked, and not only the bolt out.
    fn is_locked(&self) -> (is_locked: bool)
        ensures
            is_locked == self.known_locked(),
    {
        matches!(self.door.get(self.now), Some(Door::Closed)) && matches!(self.bolt.get(self.now), Some(Bolt::Locked))
            && !self.may_have_unlocked() && !self.may_lean
    }

    fn check_lean(&mut self)
        ensures
            *final(self) == old(self).leans(),
    {
        let bolt = self.bolt.get(self.now);
        let is_out_in_open_door = matches!(self.door.get(self.now), Some(Door::Open)) && matches!(bolt, Some(Bolt::Locked));
        self.may_lean = !matches!(bolt, Some(Bolt::Unlocked)) && (self.may_lean || is_out_in_open_door);
    }

    /// Counts the time in which the door isn't known to be locked. It only starts over when the door is, for long enough: a driver
    /// that repeats an old "locked" right before each "unlocked" would hold off the alert for good otherwise.
    fn check_locked(&mut self, passed: u64, was_locked: bool)
        ensures
            *final(self) == old(self).counts_time(passed as int, was_locked),
    {
        self.check_lean();
        let is_locked = self.is_locked();
        self.locked_for = if was_locked && is_locked && !self.failed {
            self.locked_for.saturating_add(passed)
        } else {
            0
        };
        let surely = is_locked && self.locked_for >= self.limits.believe_after;
        self.not_locked_for = if surely {
            0
        } else {
            self.not_locked_for.saturating_add(passed)
        };
        self.in_vain = self.failed || self.in_vain && !surely;
    }

    fn check_waiting(&mut self)
        ensures
            *final(self) == old(self).waits(),
    {
        if matches!(self.door.get(self.now), Some(Door::Closed)) && matches!(self.bolt.get(self.now), Some(Bolt::Unlocked)) {
            if self.waiting_since.is_none() {
                self.waiting_since = Some(self.now);
            }
        } else {
            self.waiting_since = None;
        }
    }

    /// Is the order on its way over?
    fn check_sent(&mut self, acts: &mut Vec<Act>)
        ensures
            (*final(self), final(acts)@) == old(self).looks_after_order(old(acts)@),
    {
        let Some(sent) = self.sent else { return };
        // What the lock said before its driver took a person's order is no answer to it: it can still be about the order before.
        // Auto-lock only sends one while the bolt is known to be unlocked, so for that any other state is news.
        let about_it = match sent.taken {
            Some(taken) => self.bolt.at > taken,
            None => false,
        };
        let answer = if sent.by_rule || about_it {
            self.bolt.get(self.now)
        } else {
            None
        };
        let outcome = match (sent.turn, answer, self.door.get(self.now)) {
            (Turn::Lock, Some(Bolt::Locked), _) => Outcome::Done,
            (Turn::Unlock, Some(Bolt::Unlocked), _) => Outcome::Done,
            (_, Some(Bolt::Jammed), _) => Outcome::Jammed,
            (Turn::Lock, _, Some(Door::Open)) => Outcome::DoorNotClosed,
            (Turn::Lock, _, door) if sent.by_rule && !matches!(door, Some(Door::Closed)) => Outcome::DoorNotClosed,
            _ => {
                if self.now.saturating_sub(sent.at) >= self.limits.confirm_within {
                    Outcome::NotConfirmed
                } else {
                    return;
                }
            },
        };
        self.end(outcome, acts);
    }

    /// Only a locked bolt or an open door gives auto-lock new tries. A connection that comes and goes doesn't, and a jam uses
    /// them all up.
    fn check_tries(&mut self)
        ensures
            *final(self) == old(self).counts_tries(),
    {
        if matches!(self.bolt.get(self.now), Some(Bolt::Locked)) {
            self.good(self.bolt.at);
        }
        if matches!(self.door.get(self.now), Some(Door::Open)) {
            self.good(self.door.at);
        }
        if matches!(self.bolt.get(self.now), Some(Bolt::Jammed)) {
            self.jam();
        }
        // Whatever is known by now: the last try is over, and nobody saw the bolt lock.
        if self.sent.is_none() && self.tries >= self.limits.tries && self.alert.is_none() {
            self.alert = Some(Alert::NotLocking);
        }
    }

    fn good(&mut self, at: u64)
        ensures
            *final(self) == old(self).is_good(at),
    {
        self.tries = 0;
        self.alert = None;
        if at > self.good_at {
            self.good_at = at;
        }
    }

    fn jam(&mut self)
        ensures
            *final(self) == old(self).jams(),
    {
        self.tries = self.limits.tries;
        self.alert = Some(Alert::Jammed);
    }

    /// The only place where a rule moves the bolt.
    fn auto_lock(&mut self, acts: &mut Vec<Act>)
        ensures
            (*final(self), final(acts)@) == old(self).locks(old(acts)@),
    {
        let (Some(delay), Some(since)) = (self.limits.delay, self.waiting_since) else {
            return;
        };
        if self.sent.is_some() || self.now.saturating_sub(since) < delay {
            return;
        }
        if self.tries >= self.limits.tries {
            return;
        }
        self.tries = self.tries + 1;
        self.sent = Some(Sent { turn: Turn::Lock, by_rule: true, at: self.now, taken: None });
        acts.push(Act::Move(Turn::Lock));
    }
}

} // verus!
