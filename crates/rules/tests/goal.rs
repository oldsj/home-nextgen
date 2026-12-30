//! What becomes of an order to a garage door or an alarm.

// The linter knows test functions, but not their helpers.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use rules::access::Devices;
use rules::goal::{End, Event, Keeper, Limits};
use rules::lock::Report;
use rules::pins::{Answer, Guard, Saved, Want};
use rules::{Alarm, Allowed, Caller, Command, Garage, Goal, GoalOrder, Kind, Permission, State};

const START: Duration = Duration::from_secs(1000);
const SECOND: Duration = Duration::from_secs(1);
const INSTANT: Duration = Duration::from_nanos(1);
const LIMITS: Limits = Limits {
    max_age: Duration::from_secs(300),
    leave_within: Duration::from_secs(4),
    confirm_within: Duration::from_secs(20),
};

const OPEN: State = State::Garage(Garage::Open);
const CLOSED: State = State::Garage(Garage::Closed);
const OFF: State = State::Alarm(Alarm::Off);
const ON: State = State::Alarm(Alarm::On);
const RINGING: State = State::Alarm(Alarm::Ringing);

/// The only two ways to such an order: a right PIN, or the right to turn an alarm on.
fn order(goal: Goal) -> GoalOrder {
    let may = [Permission::OpenGarageWithPin, Permission::SetAlarm];
    let screen = Caller::new("buoy", &may, Devices::All);
    let want = match goal {
        Goal::GarageOpen => Want::OpenGarage("pelican-garage"),
        Goal::AlarmOff => Want::AlarmOff("foghorn-alarm"),
        Goal::AlarmOn => {
            let Ok(Allowed::Goal(order)) = screen.allow(Kind::Alarm, Command::Reach(goal)) else {
                panic!("it may turn an alarm on");
            };
            return order;
        }
    };
    let devices = vec![
        ("pelican-garage".into(), Kind::Garage),
        ("foghorn-alarm".into(), Kind::Alarm),
    ];
    let mut guard = Guard::start([&screen], devices, Saved::default(), START).unwrap();
    assert_eq!(guard.ask(START, &screen, want, 7), Ok(Answer::Good));
    let Ok(Answer::Look(looking)) = guard.try_pin(START, &screen, want, 7) else {
        panic!("nobody may look");
    };
    match guard.looked(START, looking, true) {
        Answer::Goal { order, .. } => order,
        other => panic!("{other:?}"),
    }
}

/// Who waits is a number here.
type Ended = Vec<(u8, End)>;

struct Thing(Keeper<u8>);

impl Thing {
    fn new(kind: Kind) -> Self {
        Self(Keeper::new(kind, LIMITS, START))
    }

    fn says(&mut self, now: Duration, value: State) -> Ended {
        self.0.step(now, Event::Report(Report { value, at: now }))
    }

    fn asks(&mut self, now: Duration, goal: Goal, waits: u8) -> Ended {
        let order = order(goal);
        let came = now;
        self.0.step(now, Event::Person { order, came, waits })
    }

    fn tick(&mut self, now: Duration) -> Ended {
        self.0.step(now, Event::Tick)
    }
}

#[test]
fn an_order_goes_out_once_and_is_done_when_the_device_says_so_after_that() {
    for (kind, goal, before, on_its_way, done) in [
        (
            Kind::Garage,
            Goal::GarageOpen,
            CLOSED,
            State::Garage(Garage::Moving),
            OPEN,
        ),
        (Kind::Alarm, Goal::AlarmOn, OFF, OFF, ON),
        (Kind::Alarm, Goal::AlarmOff, RINGING, RINGING, OFF),
    ] {
        let mut thing = Thing::new(kind);
        thing.says(START, before);
        assert_eq!(thing.asks(START, goal, 1), []);
        // What it says before the driver has the order isn't an answer to that.
        assert_eq!(thing.says(START + SECOND, done), []);
        assert_eq!(thing.says(START + SECOND, before), []);
        let taken = START + 2 * SECOND;
        assert_eq!(thing.0.take(taken), Some(goal));
        assert_eq!(thing.0.take(taken), None, "only once");
        // One from the time before that comes later isn't either.
        let old = Event::Report(Report {
            value: done,
            at: taken,
        });
        assert_eq!(thing.0.step(taken + SECOND, old), []);
        assert_eq!(thing.says(taken + 2 * SECOND, on_its_way), []);
        assert_eq!(thing.says(taken + 3 * SECOND, done), [(1, End::Done)]);
        assert_eq!(thing.0.state(taken + 3 * SECOND), done);
        assert_eq!(thing.0.take(taken + 4 * SECOND), None);
    }
}

#[test]
fn a_late_order_is_never_carried_out() {
    for goal in [Goal::GarageOpen, Goal::AlarmOff, Goal::AlarmOn] {
        let kind = if goal == Goal::GarageOpen {
            Kind::Garage
        } else {
            Kind::Alarm
        };
        let late = START + LIMITS.leave_within;
        let mut thing = Thing::new(kind);
        thing.asks(START, goal, 1);
        assert_eq!(thing.0.take(late - INSTANT), Some(goal));
        // Its driver has it, and the device says nothing.
        let end = START + LIMITS.confirm_within;
        assert_eq!(thing.tick(end - INSTANT), []);
        assert_eq!(thing.tick(end), [(1, End::NotConfirmed)]);

        // Also when no tick came first.
        let mut thing = Thing::new(kind);
        thing.asks(START, goal, 1);
        assert_eq!(thing.0.take(late), None);
        assert_eq!(thing.tick(late), [(1, End::NotSent)]);
        assert_eq!(thing.0.take(late), None);

        // Somebody asked long ago, and only now their PIN is known to be right. Or it makes no sense.
        for came in [START, late + INSTANT] {
            let order = order(goal);
            let event = Event::Person {
                order,
                came,
                waits: 2,
            };
            assert_eq!(thing.0.step(late, event), [(2, End::NotSent)]);
            assert_eq!(thing.0.take(late), None);
        }
    }
}

#[test]
fn the_newest_order_wins_and_there_is_only_one() {
    let mut alarm = Thing::new(Kind::Alarm);
    alarm.says(START, ON);
    alarm.asks(START, Goal::AlarmOff, 1);
    assert_eq!(alarm.asks(START, Goal::AlarmOn, 2), [(1, End::Replaced)]);
    assert_eq!(alarm.0.take(START), Some(Goal::AlarmOn));
    assert_eq!(alarm.0.take(START), None);
    // Also when a driver has the older one already.
    assert_eq!(alarm.asks(START, Goal::AlarmOff, 3), [(2, End::Replaced)]);
    assert_eq!(alarm.0.take(START + SECOND), Some(Goal::AlarmOff));
    // The older one was done in between, and that isn't an answer to the newer one.
    let old = Event::Report(Report {
        value: OFF,
        at: START + SECOND,
    });
    assert_eq!(alarm.0.step(START + SECOND, old), []);
    assert_eq!(alarm.says(START + 2 * SECOND, ON), []);
    assert_eq!(alarm.says(START + 3 * SECOND, OFF), [(3, End::Done)]);
}

#[test]
fn after_a_sleep_or_a_clock_that_was_set_back_there_is_no_order_and_nothing_is_known() {
    let forgets: [fn(&mut Thing) -> Ended; 2] = [
        |it| it.0.step(START, Event::Forget),
        |it| it.tick(START - SECOND),
    ];
    for (kind, goal, state) in [
        (Kind::Garage, Goal::GarageOpen, CLOSED),
        (Kind::Alarm, Goal::AlarmOff, ON),
    ] {
        for forget in forgets {
            for (is_taken, end) in [(false, End::NotSent), (true, End::NotConfirmed)] {
                let mut thing = Thing::new(kind);
                thing.says(START, state);
                thing.asks(START, goal, 1);
                if is_taken {
                    assert_eq!(thing.0.take(START), Some(goal));
                }
                assert_eq!(forget(&mut thing), [(1, end)]);
                assert_eq!(thing.0.take(START), None);
                assert_eq!(thing.0.state(START), State::unknown(kind));
            }
        }
    }
}

/// It must not look closed or off just because nobody has heard anything else.
#[test]
fn what_nobody_has_heard_for_too_long_is_unknown() {
    for (kind, state) in [
        (Kind::Garage, CLOSED),
        (Kind::Garage, OPEN),
        (Kind::Alarm, OFF),
        (Kind::Alarm, RINGING),
    ] {
        let unknown = State::unknown(kind);
        assert!(unknown.is_unknown());
        let mut thing = Thing::new(kind);
        assert_eq!(thing.0.state(START), unknown);
        thing.says(START, state);
        let over = START + LIMITS.max_age;
        assert_eq!(thing.0.state(over), state);
        assert_eq!(thing.0.state(over + INSTANT), unknown);
        // An older report changes nothing, and one that says it isn't known does.
        thing.says(over, state);
        thing.says(over + SECOND, unknown);
        let old = Event::Report(Report {
            value: state,
            at: over,
        });
        thing.0.step(over + SECOND, old);
        assert_eq!(thing.0.state(over + SECOND), unknown);
    }
}

/// It moves now, whatever it said before, and maybe it never says so.
#[test]
fn once_a_driver_has_an_order_nothing_from_before_counts() {
    let ends: [fn(&mut Thing, Goal) -> Ended; 3] = [
        |it, _| it.tick(START + LIMITS.confirm_within),
        |it, goal| it.asks(START + SECOND, goal, 2),
        |it, _| it.0.step(START + SECOND, Event::Forget),
    ];
    for (kind, goal, before) in [
        (Kind::Garage, Goal::GarageOpen, CLOSED),
        (Kind::Alarm, Goal::AlarmOff, RINGING),
        (Kind::Alarm, Goal::AlarmOn, OFF),
    ] {
        for (end, why) in
            ends.into_iter()
                .zip([End::NotConfirmed, End::Replaced, End::NotConfirmed])
        {
            let unknown = State::unknown(kind);
            let mut thing = Thing::new(kind);
            thing.says(START, before);
            thing.asks(START, goal, 1);
            assert_eq!(thing.0.state(START), before);
            assert_eq!(thing.0.take(START), Some(goal));
            assert_eq!(thing.0.state(START), unknown);
            // One from up to then that only comes now, too.
            let old = Event::Report(Report {
                value: before,
                at: START,
            });
            assert_eq!(thing.0.step(START + SECOND, old), []);
            assert_eq!(thing.0.state(START + SECOND), unknown);
            assert_eq!(end(&mut thing, goal), [(1, why)]);
            let now = START + LIMITS.confirm_within;
            assert_eq!(thing.0.state(now), unknown, "{goal:?}, {why:?}");
            thing.says(now, before);
            assert_eq!(thing.0.state(now), before);
        }
    }
}

/// A parent has typed their PIN to silence it, and somebody else turns it on.
#[test]
fn an_order_that_is_refused_because_it_rings_changes_nothing() {
    let mut alarm = Thing::new(Kind::Alarm);
    alarm.says(START, RINGING);
    assert_eq!(alarm.asks(START, Goal::AlarmOff, 1), []);
    assert_eq!(alarm.asks(START, Goal::AlarmOn, 2), [(2, End::Rings)]);
    assert_eq!(alarm.0.take(START), Some(Goal::AlarmOff));
    // Its driver has it, and the alarm says that it still rings.
    assert_eq!(alarm.says(START + SECOND, RINGING), []);
    let refused = alarm.asks(START + SECOND, Goal::AlarmOn, 3);
    assert_eq!(refused, [(3, End::Rings)]);
    assert_eq!(alarm.0.take(START + SECOND), None);
    assert_eq!(alarm.says(START + 2 * SECOND, OFF), [(1, End::Done)]);
}

#[test]
fn the_newest_order_wins_also_while_an_alarm_is_being_silenced() {
    let mut alarm = Thing::new(Kind::Alarm);
    alarm.says(START, RINGING);
    alarm.asks(START, Goal::AlarmOff, 1);
    assert_eq!(alarm.0.take(START), Some(Goal::AlarmOff));
    let replaced = alarm.asks(START, Goal::AlarmOn, 2);
    assert_eq!(replaced, [(1, End::Replaced)]);
    // The older one was carried out meanwhile.
    assert_eq!(alarm.says(START + SECOND, OFF), []);
    assert_eq!(alarm.0.take(START + SECOND), Some(Goal::AlarmOn));
    assert_eq!(alarm.says(START + 2 * SECOND, ON), [(2, End::Done)]);
}

/// Somebody asked for something else and heard that they have to ask again.
#[test]
fn a_newer_order_that_never_got_here_ends_one_that_waits_for_its_driver() {
    for (kind, goal, done) in [
        (Kind::Garage, Goal::GarageOpen, OPEN),
        (Kind::Alarm, Goal::AlarmOff, OFF),
        (Kind::Alarm, Goal::AlarmOn, ON),
    ] {
        let mut thing = Thing::new(kind);
        thing.asks(START, goal, 1);
        let ended = thing.0.step(START, Event::Refused);
        assert_eq!(ended, [(1, End::Replaced)]);
        assert_eq!(thing.0.take(START), None);
        // What a driver has can't be taken back, so it still gets its answer.
        thing.asks(START, goal, 2);
        assert_eq!(thing.0.take(START), Some(goal));
        assert_eq!(thing.0.step(START, Event::Refused), []);
        assert_eq!(thing.says(START + SECOND, done), [(2, End::Done)]);
    }
}

/// Turning it on needs no PIN, so it must not be a way to silence one.
#[test]
fn an_alarm_that_rings_is_never_turned_on_again() {
    let mut alarm = Thing::new(Kind::Alarm);
    alarm.says(START, RINGING);
    assert_eq!(alarm.asks(START, Goal::AlarmOn, 1), [(1, End::Rings)]);
    assert_eq!(alarm.0.take(START), None);
    // It begins to ring before its driver has the order.
    alarm.says(START + SECOND, ON);
    assert_eq!(alarm.asks(START + SECOND, Goal::AlarmOn, 2), []);
    assert_eq!(alarm.says(START + 2 * SECOND, RINGING), [(2, End::Rings)]);
    assert_eq!(alarm.0.take(START + 2 * SECOND), None);
    // With a PIN it goes off.
    assert_eq!(alarm.asks(START + 2 * SECOND, Goal::AlarmOff, 3), []);
    assert_eq!(alarm.0.take(START + 2 * SECOND), Some(Goal::AlarmOff));
}

#[test]
fn an_order_for_another_kind_goes_nowhere() {
    for (kind, goal) in [
        (Kind::Garage, Goal::AlarmOff),
        (Kind::Garage, Goal::AlarmOn),
        (Kind::Alarm, Goal::GarageOpen),
    ] {
        let mut thing = Thing::new(kind);
        assert_eq!(thing.asks(START, goal, 1), [(1, End::NotSent)]);
        assert_eq!(thing.0.take(START), None);
    }
}
