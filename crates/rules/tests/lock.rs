//! The promises about the bolt, checked after every step of every short sequence of events and
//! of a few million random ones.
//!
//! [`Witness`] is a second opinion: it keeps the reports themselves and works out from them, in
//! its own way, whether an order was allowed. It shares no code with the keeper.

// The linter knows test functions, but not their helpers.
#![allow(clippy::panic, clippy::unwrap_used, clippy::indexing_slicing)]

use std::time::Duration;

use rules::access::Devices;
use rules::lock::{Act, Alert, Event, Keeper, Limits, Look, Outcome, Report};
use rules::{Allowed, Bolt, BoltOrder, Caller, Command, Door, Kind, Permission, Turn};

// Small numbers, so that short sequences reach everything. One unit is a second.
const DELAY: u64 = 4;
const DOOR_MAX_AGE: u64 = 2;
const BOLT_MAX_AGE: u64 = 3;
const CONFIRM: u64 = 2;
const TRIES: u8 = 2;
const LOOK: u64 = 7;
const BELIEVE: u64 = 2;

const fn wanted(turn: Turn) -> Bolt {
    match turn {
        Turn::Lock => Bolt::Locked,
        Turn::Unlock => Bolt::Unlocked,
    }
}

fn seconds(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn limits() -> Limits {
    Limits {
        delay: Some(seconds(DELAY)),
        door_max_age: seconds(DOOR_MAX_AGE),
        bolt_max_age: seconds(BOLT_MAX_AGE),
        confirm_within: seconds(CONFIRM),
        tries: TRIES,
        too_long: seconds(LOOK),
        believe_after: seconds(BELIEVE),
    }
}

fn keeper() -> Keeper {
    Keeper::new(limits(), seconds(START))
}

/// Far enough from zero for late reports and a clock that goes back.
const START: u64 = 100;

fn person(turn: Turn) -> BoltOrder {
    let caller = Caller::new(
        "captain",
        &[Permission::Lock, Permission::Unlock],
        Devices::All,
    );
    match caller.allow(Kind::Lock, Command::Turn(turn)) {
        Ok(Allowed::Bolt(order)) => order,
        other => panic!("{other:?}"),
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    /// Time passes: this many seconds, then a tick.
    Wait(u64),
    /// Time passes and the keeper isn't told. The next event comes that much later.
    Stall(u64),
    /// A report that is this many seconds old.
    Door(Door, u64),
    Bolt(Bolt, u64),
    /// A report stamped in the future.
    FutureDoor,
    Person(Turn),
    /// The driver takes the order on its way.
    Taken,
    ClockBack(u64),
    Forget,
}

const STEPS: [Step; 23] = [
    Step::Wait(1),
    Step::Door(Door::Closed, 0),
    Step::Bolt(Bolt::Unlocked, 0),
    Step::Door(Door::Open, 0),
    Step::Door(Door::Unknown, 0),
    Step::Bolt(Bolt::Locked, 0),
    Step::Bolt(Bolt::Jammed, 0),
    Step::Bolt(Bolt::Unknown, 0),
    Step::Person(Turn::Lock),
    Step::Person(Turn::Unlock),
    Step::Taken,
    // Rarer: late, odd, and time that jumps.
    Step::Door(Door::Closed, 1),
    Step::Door(Door::Closed, 3),
    Step::Door(Door::Open, 1),
    Step::Bolt(Bolt::Unlocked, 2),
    Step::Bolt(Bolt::Locked, 1),
    Step::Bolt(Bolt::Jammed, 1),
    Step::FutureDoor,
    Step::Wait(3),
    Step::Stall(1),
    Step::Stall(3),
    Step::ClockBack(1),
    Step::Forget,
];

#[derive(Clone, Copy)]
struct Heard<T> {
    arrived: u64,
    at: u64,
    value: T,
}

/// Everything one sensor said since the witness last had to start over.
#[derive(Clone)]
struct Diary<T> {
    max_age: u64,
    since: u64,
    heard: Vec<Heard<T>>,
}

impl<T: Copy + PartialEq> Diary<T> {
    fn new(max_age: u64, now: u64) -> Self {
        Self {
            max_age,
            since: now,
            heard: Vec::with_capacity(16),
        }
    }

    /// What the reports up to this one say at `now`: the newest by its own time, if still fresh.
    /// `None` is unknown.
    fn known(&self, count: usize, now: u64) -> Option<T> {
        self.heard[..count]
            .iter()
            .filter(|heard| heard.at >= self.since)
            .max_by_key(|heard| heard.at) // the last one, if two are equally new
            .filter(|heard| heard.at <= now && now - heard.at <= self.max_age)
            .map(|heard| heard.value)
    }

    fn newest(&self) -> u64 {
        self.heard.iter().map(|heard| heard.at).max().unwrap_or(0)
    }

    fn now(&self, now: u64) -> Option<T> {
        self.known(self.heard.len(), now)
    }

    /// Did it say anything that was true after this moment?
    fn news_since(&self, moment: u64) -> bool {
        self.heard.iter().any(|heard| heard.at > moment)
    }

    /// Was this known in every moment from `from` to `now`, with no report against it?
    fn all_the_time(&self, wanted: T, from: u64, now: u64) -> bool {
        if from < self.since {
            return false;
        }
        let before = self.heard.partition_point(|heard| heard.arrived <= from);
        if self.known(before, from) != Some(wanted) {
            return false;
        }
        for (index, heard) in self.heard.iter().enumerate().skip(before) {
            // Up to just before it arrived, and it doesn't say otherwise.
            if self.known(index, heard.arrived) != Some(wanted) || heard.value != wanted {
                return false;
            }
        }
        self.now(now) == Some(wanted)
    }

    fn hear(&mut self, now: u64, at: u64, value: T) {
        if self.heard.len() > 40 {
            let old = now.saturating_sub(DELAY + self.max_age + 1);
            self.heard.retain(|heard| heard.arrived >= old);
        }
        let arrived = now;
        self.heard.push(Heard { arrived, at, value });
    }
}

#[derive(Clone, Copy)]
struct Order {
    turn: Turn,
    by_rule: bool,
    given: u64,
    taken: Option<u64>,
}

#[derive(Clone)]
struct Witness {
    now: u64,
    /// The last time the keeper was told about.
    told: u64,
    door: Diary<Door>,
    bolt: Diary<Bolt>,
    /// The order that may still move the bolt.
    on_its_way: Option<Order>,
    rule_orders: u8,
    jammed: bool,
    /// When the bolt was last locked or the door open: a jam from before that is over.
    good_at: u64,
    touched: u64,
    lately: Lately,
    /// The bolt was out in an open door, and since then it wasn't seen unlocked.
    may_lean: bool,
    /// When a driver last took an order to unlock.
    unlock_taken: Option<u64>,
}

/// When the door was last known to be locked, on a clock that only ever goes on.
#[derive(Clone, Default)]
struct Lately {
    clock: u64,
    /// Since when it is, without a break.
    locked_from: Option<u64>,
    /// When that had last been so for long enough to believe it.
    believed: u64,
    /// A person's order to lock failed after that.
    in_vain: bool,
}

/// How often things happened, so that a test that checks nothing is noticed.
#[derive(Clone, Copy, Default, Debug)]
struct Seen {
    steps: u64,
    rule_orders: u64,
    ended_by_door: u64,
    not_confirmed: u64,
    gave_up: u64,
    refused: u64,
    in_vain: u64,
    not_locked: u64,
    leaned: u64,
    unlocking: u64,
}

impl Witness {
    fn new() -> Self {
        Self {
            now: START,
            told: START,
            door: Diary::new(DOOR_MAX_AGE, START),
            bolt: Diary::new(BOLT_MAX_AGE, START),
            on_its_way: None,
            rule_orders: 0,
            jammed: false,
            good_at: START,
            touched: START,
            lately: Lately::default(),
            may_lean: false,
            unlock_taken: None,
        }
    }

    /// Where people may think that the bolt is. A "locked" from before an unlock is worth nothing to them. For the
    /// rules, everything that the lock said still counts.
    fn shown_bolt(&self, now: u64) -> Option<Bolt> {
        let is_old = self
            .unlock_taken
            .is_some_and(|taken| !self.bolt.news_since(taken));
        let bolt = self.bolt.now(now);
        bolt.filter(|bolt| !is_old || *bolt != Bolt::Locked)
    }

    fn is_locked(&self, now: u64) -> bool {
        let is_so = (self.door.now(now), self.shown_bolt(now));
        is_so == (Some(Door::Closed), Some(Bolt::Locked)) && !self.may_lean
    }

    fn start_over(&mut self) {
        self.door = Diary::new(DOOR_MAX_AGE, self.now);
        self.bolt = Diary::new(BOLT_MAX_AGE, self.now);
        self.good_at = self.good_at.min(self.now);
    }

    /// Does one step with the keeper and checks every promise.
    fn check(&mut self, keeper: &mut Keeper, step: Step, seen: &mut Seen) -> Result<(), String> {
        // What was known before still has to count now. Otherwise there was a gap.
        let mut goes_on = match step {
            Step::Wait(time) => self.is_locked(self.now + time),
            Step::ClockBack(time) => {
                self.now - time >= self.told && self.is_locked(self.now - time)
            }
            _ => self.is_locked(self.now),
        };
        let mut failed = false;
        let mut asked = None;
        let event = match step {
            Step::Wait(time) => {
                self.now += time;
                Event::Tick
            }
            Step::Stall(time) => {
                self.now += time;
                return Ok(());
            }
            Step::ClockBack(time) => {
                self.now -= time;
                // After a stall, the time can still be later than the last one the keeper saw.
                if self.now < self.told {
                    self.touched = self.touched.min(self.now);
                    self.start_over();
                    self.unlock_taken = None;
                }
                Event::Tick
            }
            Step::Forget => {
                self.start_over();
                Event::Forget
            }
            Step::Door(value, age) => {
                self.door.hear(self.now, self.now - age, value);
                Event::Door(Report {
                    value,
                    at: seconds(self.now - age),
                })
            }
            Step::Bolt(value, age) => {
                self.bolt.hear(self.now, self.now - age, value);
                self.jammed |= value == Bolt::Jammed && self.now - age >= self.good_at;
                Event::Bolt(Report {
                    value,
                    at: seconds(self.now - age),
                })
            }
            Step::FutureDoor => {
                self.door.hear(self.now, self.now, Door::Unknown);
                Event::Door(Report {
                    value: Door::Closed,
                    at: seconds(self.now + 5),
                })
            }
            Step::Taken => Event::Taken,
            Step::Person(turn) => {
                asked = Some(turn);
                self.touched = self.now;
                Event::Person(person(turn))
            }
        };
        let acts = keeper.step(seconds(self.now), event);
        self.lately.clock += self.now.saturating_sub(self.told);
        self.told = self.now;
        seen.steps += 1;

        let door = self.door.now(self.now).unwrap_or_default();
        let bolt = self.bolt.now(self.now).unwrap_or_default();
        if bolt == Bolt::Locked || door == Door::Open {
            self.rule_orders = 0;
            self.jammed = false;
            if bolt == Bolt::Locked {
                self.good_at = self.good_at.max(self.bolt.newest());
            }
            if door == Door::Open {
                self.good_at = self.good_at.max(self.door.newest());
            }
        }
        self.jammed |= bolt == Bolt::Jammed;

        for act in &acts {
            match act {
                Act::Move(order) => {
                    if self.on_its_way.is_some() {
                        return Err("two orders at once".into());
                    }
                    // The answer to a person comes first, so a second order would be a rule's.
                    let by_rule = asked.take().is_none_or(|turn| turn != order.turn());
                    self.on_its_way = Some(Order {
                        turn: order.turn(),
                        by_rule,
                        given: self.now,
                        taken: None,
                    });
                    if by_rule {
                        seen.rule_orders += 1;
                        self.rule_orders += 1;
                        self.check_rule(order.turn())?;
                    } else if order.turn() == Turn::Lock && door == Door::Open {
                        return Err("a person locked an open door".into());
                    }
                }
                Act::End(outcome) => {
                    let Some(order) = self.on_its_way.take() else {
                        return Err("ended an order that wasn't there".into());
                    };
                    self.check_end(order, *outcome, step)?;
                    seen.ended_by_door += u64::from(*outcome == Outcome::DoorNotClosed);
                    seen.not_confirmed += u64::from(*outcome == Outcome::NotConfirmed);
                    let is_fine = matches!(outcome, Outcome::Done | Outcome::Replaced);
                    failed |= order.turn == Turn::Lock && !order.by_rule && !is_fine;
                }
                Act::Refuse => {
                    seen.refused += 1;
                    if asked.take() != Some(Turn::Lock) || door != Door::Open {
                        return Err("refused for no reason".into());
                    }
                }
            }
        }
        if asked.is_some() {
            return Err("a person got no answer".into());
        }
        if let (Step::Taken, Some(order)) = (step, &mut self.on_its_way) {
            order.taken.get_or_insert(self.now);
            if order.turn == Turn::Unlock {
                self.unlock_taken = Some(self.now);
            }
        }
        let shown = self.shown_bolt(self.now).unwrap_or_default();
        if (keeper.door(), keeper.bolt()) != (door, shown) {
            return Err(format!("the witness knows {door:?} and {shown:?}"));
        }
        seen.unlocking += u64::from(shown != bolt);
        // An order that can still move the bolt must be safe now, not only when it was given.
        if let Some(order) = self.on_its_way {
            let answer = self.answer(order);
            if order.by_rule && !self.closed_since(order, step) {
                return Err("auto-lock's order lives on, but the door wasn't always closed".into());
            }
            if order.turn == Turn::Lock && door == Door::Open {
                return Err("a person's order lives on, but the door is open".into());
            }
            if answer == Bolt::Jammed || answer == wanted(order.turn) {
                return Err("the lock answered, and the order lives on".into());
            }
            if self.now - order.given >= CONFIRM {
                return Err("an order without an answer lives on".into());
            }
        }
        goes_on &= !failed;
        self.may_lean |= door == Door::Open && bolt == Bolt::Locked;
        self.may_lean &= bolt != Bolt::Unlocked;
        if keeper.may_lean_on_bolt() != self.may_lean {
            return Err("the bolt was out in an open door, or it wasn't".into());
        }
        let closed_and_out = door == Door::Closed && bolt == Bolt::Locked;
        seen.leaned += u64::from(closed_and_out && self.may_lean);
        self.check_lately(keeper.needs_a_look(), goes_on, failed, seen)?;
        if self.jammed && keeper.alert() != Some(Alert::Jammed) {
            return Err("a jam without an alert".into());
        }
        if self.rule_orders >= TRIES && self.on_its_way.is_none() && keeper.alert().is_none() {
            return Err("the last try is over, and nobody is told".into());
        }
        // A false alert is soon ignored, and one about a jam stops auto-lock.
        let trying = self.on_its_way.is_some_and(|order| order.by_rule);
        match keeper.alert() {
            Some(Alert::Jammed) if !self.jammed => return Err("a jam that isn't".into()),
            Some(Alert::NotLocking) if trying || self.rule_orders < TRIES => {
                return Err("it gave up too early".into());
            }
            _ => {}
        }
        // Doing nothing would keep all the other promises.
        let may_try = self.on_its_way.is_none() && self.rule_orders < TRIES;
        if may_try && self.check_rule(Turn::Lock).is_ok() {
            return Err("it should have locked".into());
        }
        seen.gave_up += u64::from(keeper.alert() == Some(Alert::NotLocking));
        Ok(())
    }

    /// Somebody hears of it when the door isn't known to be locked for too long, or when a person's
    /// order to lock fails. And nobody hears of it for another reason.
    fn check_lately(
        &mut self,
        look: Look,
        goes_on: bool,
        failed: bool,
        seen: &mut Seen,
    ) -> Result<(), String> {
        let is_locked = self.is_locked(self.now);
        let lately = &mut self.lately;
        if !is_locked {
            lately.locked_from = None;
        } else if !goes_on || lately.locked_from.is_none() {
            lately.locked_from = Some(lately.clock);
        }
        let believed = |from| lately.clock - from >= BELIEVE;
        if lately.locked_from.is_some_and(believed) {
            lately.believed = lately.clock;
            lately.in_vain = false;
        }
        lately.in_vain |= failed;
        let too_long = lately.clock - lately.believed >= LOOK;
        seen.not_locked += u64::from(too_long);
        seen.in_vain += u64::from(lately.in_vain);
        let right = Look {
            lock_failed: lately.in_vain,
            too_long,
        };
        if look == right {
            Ok(())
        } else {
            Err(format!("{look:?} should be {right:?}"))
        }
    }

    /// What the lock says about this order. What it said before a person's order is no answer.
    fn answer(&self, order: Order) -> Bolt {
        let about_it = |taken| self.bolt.news_since(taken);
        if order.by_rule || order.taken.is_some_and(about_it) {
            self.bolt.now(self.now).unwrap_or_default()
        } else {
            Bolt::Unknown
        }
    }

    /// Was the door known to be closed in every moment since this order? A silence counts, even
    /// one that is over, and so does a late report that the door wasn't closed: then the order
    /// should never have been given.
    fn closed_since(&self, order: Order, step: Step) -> bool {
        let against = matches!(step, Step::Door(Door::Open | Door::Unknown, _));
        !against && self.door.all_the_time(Door::Closed, order.given, self.now)
    }

    /// Whoever waits for the order must be told what really happened.
    fn check_end(&self, order: Order, outcome: Outcome, step: Step) -> Result<(), String> {
        let door = self.door.now(self.now).unwrap_or_default();
        // The clock can go back to before the order.
        let in_time = self.now.saturating_sub(order.given) < CONFIRM;
        let true_enough = match outcome {
            Outcome::Done => in_time && self.answer(order) == wanted(order.turn),
            Outcome::Jammed => in_time && self.answer(order) == Bolt::Jammed,
            Outcome::DoorNotClosed => {
                order.turn == Turn::Lock
                    && (door == Door::Open || order.by_rule && !self.closed_since(order, step))
            }
            Outcome::NotConfirmed => !in_time,
            Outcome::Replaced => matches!(step, Step::Person(_)),
            Outcome::Forgotten => matches!(step, Step::Forget | Step::ClockBack(_)),
        };
        if true_enough {
            Ok(())
        } else {
            Err(format!(
                "the order ended with {outcome:?}, which isn't true"
            ))
        }
    }

    /// The promises about a rule's order.
    fn check_rule(&self, turn: Turn) -> Result<(), String> {
        if turn != Turn::Lock {
            return Err("a rule unlocked".into());
        }
        let from = self.now.saturating_sub(DELAY);
        if !self.door.all_the_time(Door::Closed, from, self.now) {
            return Err("the door wasn't known to be closed for the whole delay".into());
        }
        if !self.bolt.all_the_time(Bolt::Unlocked, from, self.now) {
            return Err("the bolt wasn't known to be unlocked for the whole delay".into());
        }
        if self.touched > from {
            return Err("a person gave an order during the delay".into());
        }
        if self.jammed {
            return Err("auto-lock pushed a jammed bolt".into());
        }
        if self.rule_orders > TRIES {
            return Err("too many tries".into());
        }
        Ok(())
    }
}

/// Every sequence of `depth` steps from here.
fn every_sequence(
    keeper: &Keeper,
    witness: &Witness,
    depth: u32,
    path: &mut Vec<Step>,
    seen: &mut Seen,
) {
    if depth == 0 {
        return;
    }
    for step in STEPS {
        let (mut keeper, mut witness) = (keeper.clone(), witness.clone());
        path.push(step);
        if let Err(broken) = witness.check(&mut keeper, step, seen) {
            panic!("{broken}\nafter {path:?}\n{keeper:?}");
        }
        every_sequence(&keeper, &witness, depth - 1, path, seen);
        path.pop();
    }
}

/// Every sequence after these first steps.
fn every_sequence_after(first: &[Step], depth: u32) -> Seen {
    let (mut keeper, mut witness) = (keeper(), Witness::new());
    let mut seen = Seen::default();
    for &step in first {
        witness.check(&mut keeper, step, &mut seen).unwrap();
    }
    every_sequence(&keeper, &witness, depth, &mut first.to_vec(), &mut seen);
    seen
}

const CLOSED: Step = Step::Door(Door::Closed, 0);
const UNLOCKED: Step = Step::Bolt(Bolt::Unlocked, 0);
const SECOND: Step = Step::Wait(1);
/// One second before auto-lock would act.
const ALMOST: [Step; 9] = [
    CLOSED, UNLOCKED, SECOND, SECOND, CLOSED, UNLOCKED, SECOND, CLOSED, UNLOCKED,
];

#[test]
fn every_sequence_from_a_restart() {
    let seen = every_sequence_after(&[], 5);
    assert!(seen.steps > 2_000_000, "{seen:?}");
}

#[test]
fn every_sequence_from_just_before_auto_lock() {
    let seen = every_sequence_after(&ALMOST, 5);
    assert!(
        seen.rule_orders > 500 && seen.ended_by_door > 1000,
        "{seen:?}"
    );
}

#[test]
fn every_sequence_from_the_last_try() {
    let mut first = ALMOST.to_vec();
    first.push(SECOND); // the first try
    first.extend([CLOSED, UNLOCKED, SECOND, SECOND]); // the second and last
    first.extend([CLOSED, UNLOCKED, SECOND]);
    let seen = every_sequence_after(&first, 5);
    assert!(seen.gave_up > 1000 && seen.not_confirmed > 1000, "{seen:?}");
}

/// A person's order to lock failed. Then the bolt was locked after all, and now a driver has an order to unlock.
#[test]
fn every_sequence_from_an_unlock_on_its_way() {
    const LOCKED: Step = Step::Bolt(Bolt::Locked, 0);
    let first = [
        CLOSED,
        Step::Person(Turn::Lock),
        Step::Wait(CONFIRM),
        CLOSED,
        LOCKED,
        Step::Person(Turn::Unlock),
        Step::Taken,
    ];
    let seen = every_sequence_after(&first, 4);
    assert!(seen.unlocking > 10_000 && seen.in_vain > 10_000, "{seen:?}");
}

#[test]
fn millions_of_random_steps() {
    let mut random: u64 = 0x5eed_0f71_de00_0001;
    let mut next = |below: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        usize::try_from(random % 1_000_003).unwrap() % below
    };
    let mut seen = Seen::default();
    let (mut keeper, mut witness) = (keeper(), Witness::new());
    let mut path = Vec::new();
    for _ in 0..3_000_000 {
        // Mostly a quiet house, so that long waits get to their end.
        let step = match next(100) {
            0..88 => [CLOSED, UNLOCKED, SECOND][next(3)],
            _ => STEPS[next(STEPS.len())],
        };
        if path.len() == 40 {
            path.remove(0);
        }
        path.push(step);
        if let Err(broken) = witness.check(&mut keeper, step, &mut seen) {
            panic!("{broken}\nthe last steps: {path:?}\n{keeper:?}");
        }
    }
    assert!(
        seen.rule_orders > 1000 && seen.gave_up > 1000 && seen.refused > 100,
        "{seen:?}"
    );
    assert!(
        seen.in_vain > 1000 && seen.not_locked > 1000 && seen.leaned > 1000,
        "{seen:?}"
    );
}

/// The promises above also hold for a rule that never locks. This one does.
#[test]
fn locks_after_the_delay_tries_again_and_then_tells_somebody() {
    let mut keeper = keeper();
    let mut orders = Vec::new();
    let quiet = |keeper: &mut Keeper, from: u64, to: u64, orders: &mut Vec<u64>| {
        for second in from..to {
            let at = seconds(START + second);
            for event in [
                Event::Door(Report {
                    value: Door::Closed,
                    at,
                }),
                Event::Bolt(Report {
                    value: Bolt::Unlocked,
                    at,
                }),
                Event::Tick,
            ] {
                let acts = keeper.step(at, event);
                orders.extend(
                    acts.iter()
                        .filter(|act| matches!(act, Act::Move(_)))
                        .map(|_| second),
                );
            }
        }
    };
    quiet(&mut keeper, 0, 20, &mut orders);
    assert_eq!(orders, [DELAY, DELAY + CONFIRM]);
    assert_eq!(keeper.alert(), Some(Alert::NotLocking));

    // Somebody goes out: a new start.
    let open = Report {
        value: Door::Open,
        at: seconds(START + 20),
    };
    keeper.step(seconds(START + 20), Event::Door(open));
    assert_eq!(keeper.alert(), None);
    orders.clear();
    quiet(&mut keeper, 21, 21 + DELAY + 1, &mut orders);
    assert_eq!(orders, [21 + DELAY]);

    // This time the lock answers.
    let locked = Report {
        value: Bolt::Locked,
        at: seconds(START + 26),
    };
    let acts = keeper.step(seconds(START + 26), Event::Bolt(locked));
    assert_eq!(acts, [Act::End(Outcome::Done)]);
    assert_eq!((keeper.tries(), keeper.alert()), (0, None));
}

/// The witness counts in seconds. Here one millisecond makes the difference.
#[test]
fn every_limit_holds_to_the_millisecond() {
    let at = |ms| seconds(START) + Duration::from_millis(ms);
    let closed = |ms| {
        let (value, at) = (Door::Closed, at(ms));
        Event::Door(Report { value, at })
    };
    let bolt = |value, ms| Event::Bolt(Report { value, at: at(ms) });
    let quiet = || {
        let limits = Limits {
            delay: Some(Duration::from_millis(100)),
            door_max_age: Duration::from_millis(60),
            bolt_max_age: seconds(1),
            confirm_within: Duration::from_millis(50),
            tries: TRIES,
            too_long: Duration::from_millis(400),
            believe_after: Duration::from_millis(30),
        };
        let mut keeper = Keeper::new(limits, at(0));
        assert_eq!(keeper.step(at(0), closed(0)), []);
        assert_eq!(keeper.step(at(0), bolt(Bolt::Unlocked, 0)), []);
        keeper
    };
    let lock = || person(Turn::Lock);

    // The whole delay. The door's first report is just new enough when the next one comes.
    let mut keeper = quiet();
    assert_eq!(keeper.step(at(60), closed(60)), []);
    assert_eq!(keeper.step(at(99), Event::Tick), []);
    assert_eq!(keeper.step(at(100), Event::Tick), [Act::Move(lock())]);

    // Then the door is silent for too long, and nobody looks before it says "closed" again. It
    // could have been open in between, so the order is over.
    assert_eq!(keeper.step(at(120), Event::Tick), []);
    let over = [Act::End(Outcome::DoorNotClosed)];
    assert_eq!(keeper.step(at(121), closed(121)), over);

    // The same silence during the delay starts it again.
    let mut keeper = quiet();
    for ms in [61, 100, 160] {
        assert_eq!(keeper.step(at(ms), closed(ms)), []);
    }
    assert_eq!(keeper.step(at(161), Event::Tick), [Act::Move(lock())]);

    // An answer counts until just before the order is over.
    for (ms, outcome) in [(49, Outcome::Done), (50, Outcome::NotConfirmed)] {
        let mut keeper = quiet();
        assert_eq!(
            keeper.step(at(0), Event::Person(lock())),
            [Act::Move(lock())]
        );
        assert_eq!(keeper.step(at(1), Event::Taken), []);
        let acts = keeper.step(at(ms), bolt(Bolt::Locked, ms));
        assert_eq!(acts, [Act::End(outcome)]);
    }
}

/// A day with the usual limits: auto-lock after ten minutes, silent after five, and a look after two
/// hours. `says` is what is heard in a second. Returns when somebody first should look, in minutes.
fn first_look(delay: Option<u64>, says: impl Fn(u64) -> Vec<Event>) -> Option<u64> {
    let minutes = |n| seconds(60 * n);
    let limits = Limits {
        delay: delay.map(minutes),
        door_max_age: minutes(5),
        bolt_max_age: minutes(5),
        confirm_within: seconds(20),
        tries: 3,
        too_long: minutes(120),
        believe_after: minutes(1),
    };
    let mut keeper = Keeper::new(limits, seconds(0));
    (0..24 * 3600).find_map(|second| {
        for event in says(second).into_iter().chain([Event::Tick]) {
            keeper.step(seconds(second), event);
        }
        (keeper.needs_a_look() != Look::default()).then_some(second / 60)
    })
}

#[test]
fn whatever_keeps_the_door_from_being_locked_somebody_hears_of_it() {
    let door = |value, now| {
        let at = seconds(now);
        Event::Door(Report { value, at })
    };
    let bolt = |value, now| {
        let at = seconds(now);
        Event::Bolt(Report { value, at })
    };
    type Says<'a> = Box<dyn Fn(u64) -> Vec<Event> + 'a>;
    let each_minute = |a: Door, b: Bolt| -> Says<'_> {
        Box::new(move |now| match now % 60 {
            0 => vec![door(a, now), bolt(b, now)],
            _ => vec![],
        })
    };
    let days: [(&str, Option<u64>, Says<'_>); 10] = [
        ("nothing is heard at all", Some(10), Box::new(|_| vec![])),
        (
            "auto-lock is off",
            None,
            each_minute(Door::Closed, Bolt::Unlocked),
        ),
        (
            "the door is open",
            Some(10),
            each_minute(Door::Open, Bolt::Unlocked),
        ),
        (
            "the bolt is out in an open door",
            Some(10),
            each_minute(Door::Open, Bolt::Locked),
        ),
        (
            "the bolt was out in an open door, and now the door leans on it",
            Some(10),
            Box::new(|now| match (now, now % 60) {
                (0, _) => vec![door(Door::Open, now), bolt(Bolt::Locked, now)],
                (_, 0) => vec![door(Door::Closed, now), bolt(Bolt::Locked, now)],
                _ => vec![],
            }),
        ),
        (
            "the door sensor is dead",
            Some(10),
            Box::new(|now| match now % 60 {
                0 => vec![bolt(Bolt::Unlocked, now)],
                _ => vec![],
            }),
        ),
        (
            "the lock is silent",
            Some(10),
            Box::new(|now| match now % 60 {
                0 => vec![door(Door::Closed, now)],
                _ => vec![],
            }),
        ),
        (
            "the door sensor speaks a little too seldom",
            Some(10),
            Box::new(|now| match (now % 60, now % 310) {
                (_, 0) => vec![door(Door::Closed, now)],
                (0, _) => vec![bolt(Bolt::Unlocked, now)],
                _ => vec![],
            }),
        ),
        (
            "the clock jumps all the time",
            Some(10),
            Box::new(|now| match (now % 540, now % 60) {
                (0, _) => vec![Event::Forget],
                (_, 1) => vec![door(Door::Closed, now), bolt(Bolt::Unlocked, now)],
                _ => vec![],
            }),
        ),
        (
            "each time, the old word comes before the new one",
            None,
            Box::new(|now| match now % 60 {
                0 => vec![
                    door(Door::Closed, now),
                    bolt(Bolt::Locked, now),
                    bolt(Bolt::Unlocked, now),
                ],
                _ => vec![],
            }),
        ),
    ];
    for (what, delay, says) in days {
        assert_eq!(first_look(delay, says), Some(120), "{what}");
    }
}

/// People come and go all day, each time the door stands open for a while, and auto-lock works.
#[test]
fn an_ordinary_day_is_quiet() {
    let look = first_look(Some(10), |now| {
        // Every hour it is open for half an hour, then closed, and ten minutes later locked.
        let (value, bolt) = match now / 60 % 60 {
            0..30 => (Door::Open, Bolt::Unlocked),
            30..40 => (Door::Closed, Bolt::Unlocked),
            _ => (Door::Closed, Bolt::Locked),
        };
        let at = seconds(now);
        let bolt = Report { value: bolt, at };
        match now % 60 {
            0 => vec![Event::Door(Report { value, at }), Event::Bolt(bolt)],
            _ => vec![],
        }
    });
    assert_eq!(look, None);
}

/// A person who asks for the door to be locked may be gone before anybody knows that it failed.
#[test]
fn an_order_to_lock_that_fails_is_told_at_once_and_until_the_door_is_locked() {
    let hear = |keeper: &mut Keeper, now: u64, door: Door, bolt: Bolt| {
        let at = seconds(START + now);
        keeper.step(at, Event::Door(Report { value: door, at }));
        keeper.step(at, Event::Bolt(Report { value: bolt, at }));
    };
    let at = |now: u64| seconds(START + now);
    let mut keeper = keeper();
    hear(&mut keeper, 0, Door::Closed, Bolt::Unlocked);
    keeper.step(at(0), Event::Person(person(Turn::Lock)));
    keeper.step(at(1), Event::Taken);
    assert_eq!(keeper.needs_a_look(), Look::default());
    let acts = keeper.step(at(2), Event::Tick);
    assert_eq!(acts, [Act::End(Outcome::NotConfirmed)]);
    assert!(keeper.needs_a_look().lock_failed);
    // It is no alert of the bolt, and hides none.
    assert_eq!(keeper.alert(), None);
    // Neither a sleep nor an open door ends it, and a locked one only when it stays so.
    keeper.step(at(2), Event::Forget);
    hear(&mut keeper, 3, Door::Open, Bolt::Unlocked);
    assert!(keeper.needs_a_look().lock_failed);
    hear(&mut keeper, 4, Door::Closed, Bolt::Locked);
    hear(&mut keeper, 5, Door::Closed, Bolt::Locked);
    assert!(keeper.needs_a_look().lock_failed);
    hear(&mut keeper, 6, Door::Closed, Bolt::Locked);
    assert_eq!(keeper.needs_a_look(), Look::default());
}

/// Nothing but an unlocked bolt shows that a door that was open can really close again.
#[test]
fn a_door_that_closed_on_its_bolt_is_only_locked_after_an_unlock() {
    let mut keeper = keeper();
    let mut hear = |now: u64, door: Door, bolt: Bolt| {
        let at = seconds(START + now);
        keeper.step(at, Event::Door(Report { value: door, at }));
        keeper.step(at, Event::Bolt(Report { value: bolt, at }));
        keeper.may_lean_on_bolt()
    };
    assert!(!hear(0, Door::Closed, Bolt::Locked));
    assert!(hear(1, Door::Open, Bolt::Locked));
    // Silence, a jam and a sensor that isn't sure change nothing.
    for (now, door, bolt) in [
        (2, Door::Closed, Bolt::Locked),
        (20, Door::Unknown, Bolt::Unknown),
        (21, Door::Closed, Bolt::Jammed),
        (22, Door::Closed, Bolt::Locked),
    ] {
        assert!(hear(now, door, bolt), "{now}");
    }
    assert!(!hear(23, Door::Closed, Bolt::Unlocked));
    assert!(!hear(24, Door::Closed, Bolt::Locked));
}

/// After a sleep, or when the clock was set back, nobody knows how old an order is. An unlock from
/// before must not open the door an hour later.
#[test]
fn no_order_outlives_a_sleep_or_a_clock_that_goes_back() {
    let now = seconds(START);
    let forgotten = || Act::End(Outcome::Forgotten);
    for turn in [Turn::Lock, Turn::Unlock] {
        for taken in [false, true] {
            // The driver may have taken it already, or not yet.
            let given = || {
                let mut keeper = keeper();
                let acts = keeper.step(now, Event::Person(person(turn)));
                assert_eq!(acts, [Act::Move(person(turn))]);
                if taken {
                    assert_eq!(keeper.step(now, Event::Taken), []);
                }
                keeper
            };
            let earlier = seconds(START - 1);

            assert_eq!(given().step(now, Event::Forget), [forgotten()]);
            assert_eq!(given().step(earlier, Event::Tick), [forgotten()]);
            assert_eq!(given().step(earlier, Event::Forget), [forgotten()]);
            // A new order counts, and only that one.
            let acts = given().step(earlier, Event::Person(person(turn)));
            assert_eq!(acts, [forgotten(), Act::Move(person(turn))]);
        }
    }
}
