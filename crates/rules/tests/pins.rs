//! What a PIN gives. `crates/pin` proves its promises for every sequence of events. These try the built program, and the
//! way in: who may, for which lock, and that a right PIN gives one order.

// The linter knows test functions, but not their helpers.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use rules::access::Devices;
use rules::passes::{PURPOSES, Passes};
use rules::pins::{Answer, Guard, Looking, MOST_COUNTS, Saved, TooMany, Tries, Want};
use rules::{Caller, Denied, Goal, Kind, Permission, Turn};

const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 3600);
const BOLT: Want<'_> = Want::Unlock("barnacle-bolt");
const LATCH: Want<'_> = Want::Unlock("limpet-latch");
const GARAGE: Want<'_> = Want::OpenGarage("pelican-garage");
const SHED: Want<'_> = Want::OpenGarage("heron-shed");
const ALARM: Want<'_> = Want::AlarmOff("foghorn-alarm");

fn caller(name: &str, may: &[Permission]) -> Caller {
    Caller::new(name, may, Devices::All)
}

fn screen(name: &str) -> Caller {
    use Permission::{Lock, Read, UnlockWithPin};
    caller(name, &[Read, Lock, UnlockWithPin])
}

fn devices() -> Vec<(Arc<str>, Kind)> {
    vec![
        ("gull-fan".into(), Kind::Fan),
        ("barnacle-bolt".into(), Kind::Lock),
        ("limpet-latch".into(), Kind::Lock),
        ("pelican-garage".into(), Kind::Garage),
        ("heron-shed".into(), Kind::Garage),
        ("foghorn-alarm".into(), Kind::Alarm),
    ]
}

fn guard(saved: Saved, now: Duration) -> Guard {
    with_screens(&["buoy", "lantern"], saved, now).unwrap()
}

/// The settings have these screens, in this order.
fn with_screens(names: &[&str], saved: Saved, now: Duration) -> Result<Guard, TooMany> {
    let screens: Vec<_> = names.iter().map(|name| screen(name)).collect();
    Guard::start(&screens, devices(), saved, now)
}

/// One whole try at the first lock.
fn enter(guard: &mut Guard, now: Duration, screen: &Caller, right: bool) -> Answer {
    // As good as random here: it only has to be new.
    let number = now.as_nanos();
    match guard.ask(now, screen, BOLT, number).unwrap() {
        Answer::Good => {}
        other => return other,
    }
    match guard.try_pin(now, screen, BOLT, number).unwrap() {
        Answer::Look(looking) => guard.looked(now, looking, right),
        other => other,
    }
}

fn look(answer: Result<Answer, Denied>) -> Looking {
    match answer {
        Ok(Answer::Look(looking)) => looking,
        other => panic!("nobody may look: {other:?}"),
    }
}

#[test]
fn a_right_pin_gives_one_order_for_its_lock() {
    let (buoy, lantern) = (screen("buoy"), screen("lantern"));
    let mut guard = guard(Saved::default(), MINUTE);
    assert_eq!(guard.ask(MINUTE, &buoy, LATCH, 7), Ok(Answer::Good));

    // Another screen, another lock and another number are no use.
    for (screen, lock, number) in [(&lantern, LATCH, 7), (&buoy, BOLT, 7), (&buoy, LATCH, 8)] {
        let answer = guard.try_pin(MINUTE, screen, lock, number);
        assert_eq!(answer, Ok(Answer::NoTicket));
    }

    let looking = look(guard.try_pin(MINUTE, &buoy, LATCH, 7));
    let Answer::Unlock { lock, order, wrong } = guard.looked(MINUTE, looking, true) else {
        panic!("a right PIN has to unlock");
    };
    assert_eq!((&*lock, order.turn()), ("limpet-latch", Turn::Unlock));
    assert_eq!(wrong, 0);

    let again = guard.try_pin(MINUTE, &buoy, LATCH, 7);
    assert_eq!(again, Ok(Answer::NoTicket), "one ticket, one try");
}

/// Whatever a ticket is for, nothing else comes of it.
#[test]
fn a_ticket_for_one_thing_is_worth_nothing_for_another() {
    use Permission::{Lock, OpenGarageWithPin, SetAlarm, UnlockWithPin};
    let mut may = vec![Lock, UnlockWithPin, OpenGarageWithPin, SetAlarm];
    may.extend(PURPOSES.map(Permission::PassWithPin));
    let buoy = caller("buoy", &may);
    let mut guard = Guard::start([&buoy], devices(), Saved::default(), MINUTE).unwrap();
    let wants: Vec<_> = [BOLT, LATCH, GARAGE, SHED, ALARM]
        .into_iter()
        .chain(PURPOSES.map(Want::Pass))
        .collect();
    for want in &wants {
        assert_eq!(guard.ask(MINUTE, &buoy, *want, 7), Ok(Answer::Good));
        for other in wants.iter().filter(|other| *other != want) {
            let answer = guard.try_pin(MINUTE, &buoy, *other, 7);
            assert_eq!(answer, Ok(Answer::NoTicket), "{other:?} for {want:?}");
        }
        // None of these was a try.
        assert_eq!(guard.to_save().wrong, 0);
        let looking = look(guard.try_pin(MINUTE, &buoy, *want, 7));
        match (guard.looked(MINUTE, looking, true), want) {
            (Answer::Unlock { lock, order, .. }, Want::Unlock(wanted)) => {
                assert_eq!((&*lock, order.turn()), (*wanted, Turn::Unlock));
            }
            (Answer::Goal { device, order, .. }, Want::OpenGarage(wanted)) => {
                assert_eq!((&*device, order.goal()), (*wanted, Goal::GarageOpen));
            }
            (Answer::Goal { device, order, .. }, Want::AlarmOff(wanted)) => {
                assert_eq!((&*device, order.goal()), (*wanted, Goal::AlarmOff));
            }
            (Answer::Pass { earned, .. }, Want::Pass(wanted)) => {
                let mut passes = Passes::default();
                passes.give(MINUTE, earned, ());
                for purpose in PURPOSES {
                    let good = passes.ask(MINUTE, "buoy", purpose, |()| true);
                    assert_eq!(good.is_some(), purpose == *wanted);
                }
            }
            (answer, _) => panic!("{answer:?} for {want:?}"),
        }
    }
    // One that isn't what they take it for.
    for want in [
        Want::OpenGarage("foghorn-alarm"),
        Want::AlarmOff("pelican-garage"),
        Want::Unlock("pelican-garage"),
        Want::OpenGarage("barnacle-bolt"),
        Want::AlarmOff("gull-fan"),
    ] {
        let answer = guard.ask(MINUTE, &buoy, want, 7);
        assert_eq!(answer, Err(Denied::Unseen), "{want:?}");
    }
}

/// Or a screen would have as many tries again for each thing that needs a PIN. The den has no lock at all.
#[test]
fn everything_that_needs_a_pin_has_the_same_tries() {
    let mut may = vec![Permission::OpenGarageWithPin, Permission::SetAlarm];
    may.extend(PURPOSES.map(Permission::PassWithPin));
    let den = caller("den", &may);
    let buoy = screen("buoy");
    let mut guard = Guard::start([&den, &buoy], devices(), Saved::default(), MINUTE).unwrap();
    let mut enter = |screen: &Caller, want: Want<'_>, right: bool| {
        match guard.ask(MINUTE, screen, want, 7).unwrap() {
            Answer::Good => {}
            other => return other,
        }
        let looking = look(guard.try_pin(MINUTE, screen, want, 7));
        guard.looked(MINUTE, looking, right)
    };
    let [cameras, wall, family] = PURPOSES.map(Want::Pass);
    let wrong = |tries_left| Answer::Wrong { tries_left };
    assert_eq!(enter(&den, cameras, false), wrong(4));
    assert_eq!(enter(&buoy, BOLT, false), wrong(3));
    assert_eq!(enter(&den, wall, false), wrong(2));
    // A right one starts over the house's count and its own, as one for a door does.
    let answer = enter(&buoy, BOLT, true);
    assert!(
        matches!(answer, Answer::Unlock { wrong: 3, .. }),
        "{answer:?}"
    );
    assert_eq!(enter(&den, family, false), wrong(2));
    let answer = enter(&den, wall, true);
    assert!(
        matches!(answer, Answer::Pass { wrong: 1, .. }),
        "{answer:?}"
    );
    for (want, left) in [(GARAGE, 4), (ALARM, 3)] {
        assert_eq!(enter(&den, want, false), wrong(left));
    }
    let answer = enter(&den, GARAGE, true);
    assert!(
        matches!(answer, Answer::Goal { wrong: 2, .. }),
        "{answer:?}"
    );
    for (want, left) in [(cameras, 4), (GARAGE, 3), (family, 2), (ALARM, 1)] {
        assert_eq!(enter(&den, want, false), wrong(left));
    }
    assert_eq!(enter(&buoy, BOLT, false), wrong(0));
    let left = 15 * MINUTE;
    for (screen, want) in [
        (&den, cameras),
        (&den, family),
        (&den, GARAGE),
        (&den, ALARM),
        (&buoy, BOLT),
    ] {
        assert_eq!(enter(screen, want, true), Answer::Paused { left });
    }
}

#[test]
fn a_pass_ends_when_it_should() {
    let [cameras, wall, family] = PURPOSES;
    let second = Duration::from_secs(1);
    let screens = ["buoy", "den"].map(|name| caller(name, &PURPOSES.map(Permission::PassWithPin)));
    let mut guard = Guard::start(&screens, devices(), Saved::default(), MINUTE).unwrap();
    // What is kept of each is its number.
    let mut give = |passes: &mut Passes<u8>, now, screen: usize, purpose, kept| {
        let want = Want::Pass(purpose);
        let screen = &screens[screen];
        let answer = guard.ask(MINUTE, screen, want, 7);
        assert_eq!(answer, Ok(Answer::Good));
        let looking = look(guard.try_pin(MINUTE, screen, want, 7));
        let Answer::Pass { earned, .. } = guard.looked(MINUTE, looking, true) else {
            panic!("a right PIN has to give a pass");
        };
        passes.give(now, earned, kept)
    };
    let ask = |passes: &mut Passes<u8>, now, screen: &str, purpose, kept| {
        passes.ask(now, screen, purpose, |it| *it == kept)
    };
    let instant = Duration::from_nanos(1);

    // Asking about one for the cameras doesn't make it last longer.
    let mut passes = Passes::default();
    assert_eq!(give(&mut passes, MINUTE, 0, cameras, 1), 5 * MINUTE);
    let over = 6 * MINUTE;
    let last = ask(&mut passes, over - instant, "buoy", cameras, 1);
    assert_eq!(last, Some(instant));
    assert_eq!(ask(&mut passes, over, "buoy", cameras, 1), None);

    // The wall: two minutes without a question, or fifteen in any case. One about another screen doesn't count.
    assert_eq!(give(&mut passes, over, 0, wall, 2), 2 * MINUTE);
    assert_eq!(ask(&mut passes, over + MINUTE, "den", wall, 2), None);
    let last = over + 2 * MINUTE - instant;
    assert_eq!(ask(&mut passes, last, "den", wall, 2), None);
    assert_eq!(ask(&mut passes, over + 2 * MINUTE, "buoy", wall, 2), None);
    let mut now = 10 * MINUTE;
    let end = now + 15 * MINUTE;
    give(&mut passes, now, 0, wall, 3);
    while now + 2 * MINUTE - second < end {
        now += 2 * MINUTE - second;
        let left = (end - now).min(2 * MINUTE);
        assert_eq!(ask(&mut passes, now, "buoy", wall, 3), Some(left));
    }
    assert_eq!(ask(&mut passes, end, "buoy", wall, 3), None);

    // The family: one thing within a minute. A question about something else or another screen doesn't use it up.
    let now = end;
    assert_eq!(give(&mut passes, now, 1, family, 4), MINUTE);
    assert_eq!(ask(&mut passes, now, "den", cameras, 4), None);
    assert_eq!(ask(&mut passes, now, "den", family, 5), None);
    assert_eq!(ask(&mut passes, now, "buoy", family, 4), None);
    let once = ask(&mut passes, now, "den", family, 4);
    assert_eq!(once, Some(Duration::ZERO));
    assert_eq!(ask(&mut passes, now, "den", family, 4), None);
    give(&mut passes, now, 1, family, 5);
    assert_eq!(ask(&mut passes, now + MINUTE, "den", family, 5), None);

    // A new one ends the older one of the same screen for the same, and no other.
    let now = now + MINUTE;
    for (screen, purpose, kept) in [
        (0, cameras, 6),
        (1, cameras, 7),
        (0, wall, 8),
        (0, cameras, 9),
    ] {
        give(&mut passes, now, screen, purpose, kept);
    }
    let is_good = |passes: &mut Passes<u8>, now| {
        [
            ("buoy", cameras, 6),
            ("den", cameras, 7),
            ("buoy", wall, 8),
            ("buoy", cameras, 9),
        ]
        .map(|(screen, purpose, kept)| ask(passes, now, screen, purpose, kept).is_some())
    };
    assert_eq!(is_good(&mut passes, now), [false, true, true, true]);
    passes.end("buoy", cameras);
    assert_eq!(is_good(&mut passes, now), [false, true, true, false]);
    passes.end_unless(|kept| *kept != 7);
    assert_eq!(is_good(&mut passes, now), [false, false, true, false]);
    // A clock that was set back, and a sleep.
    assert_eq!(is_good(&mut passes, now - instant), [false; 4]);
    give(&mut passes, now, 0, wall, 8);
    passes.forget();
    assert_eq!(is_good(&mut passes, now), [false; 4]);
}

#[test]
fn a_ticket_and_the_look_at_a_pin_end_after_30_seconds_and_with_a_sleep() {
    let buoy = screen("buoy");
    let second = Duration::from_secs(1);
    let nearly = MINUTE + 30 * second;
    let late = nearly + Duration::from_nanos(1);
    let ticket = |guard: &mut Guard, now| {
        let answer = guard.ask(now, &buoy, BOLT, 7);
        assert_eq!(answer, Ok(Answer::Good));
    };

    let mut house = guard(Saved::default(), Duration::ZERO);
    ticket(&mut house, MINUTE);
    let answer = house.try_pin(late, &buoy, BOLT, 7);
    assert_eq!(answer, Ok(Answer::NoTicket));

    // Looking at it took too long.
    let mut house = guard(Saved::default(), Duration::ZERO);
    ticket(&mut house, MINUTE);
    let looking = look(house.try_pin(nearly, &buoy, BOLT, 7));
    assert_eq!(house.looked(late, looking, true), Answer::NoTicket);
    assert_eq!(house.to_save().wrong, 1);

    // A sleep, and a clock that was set back.
    let changes: [fn(&mut Guard); 2] = [|it| it.forget(MINUTE), |it| it.tick(MINUTE / 2)];
    for change in changes {
        let mut house = guard(Saved::default(), Duration::ZERO);
        ticket(&mut house, MINUTE);
        change(&mut house);
        let answer = house.try_pin(MINUTE, &buoy, BOLT, 7);
        assert_eq!(answer, Ok(Answer::NoTicket));

        ticket(&mut house, MINUTE);
        let looking = look(house.try_pin(MINUTE, &buoy, BOLT, 7));
        change(&mut house);
        assert_eq!(house.looked(MINUTE, looking, true), Answer::NoTicket);
    }
}

#[test]
fn five_wrong_ones_from_all_screens_and_then_longer_and_longer_pauses() {
    // So many that none has a pause of its own, with four wrong ones at most.
    let screens: Vec<_> = (0..12).map(|it| screen(&format!("buoy-{it}"))).collect();
    let mut now = MINUTE;
    let mut guard = Guard::start(&screens, devices(), Saved::default(), now).unwrap();
    // Which screen is next, and how many tries it has left of its own after that.
    let mut turns = (0..4)
        .rev()
        .flat_map(|own| screens.iter().map(move |it| (own + 1, it)));
    for minutes in [15, 30, 60, 120, 240, 480, 960, 1440, 1440] {
        for tries_left in (0..5).rev() {
            let (own, screen) = turns.next().unwrap();
            now += Duration::from_secs(1);
            let answer = enter(&mut guard, now, screen, false);
            let tries_left = own.min(tries_left);
            assert_eq!(answer, Answer::Wrong { tries_left });
        }
        let pause = minutes * MINUTE;
        let nearly = now + pause - Duration::from_nanos(1);
        for (at, left) in [(now, pause), (nearly, Duration::from_nanos(1))] {
            for screen in &screens {
                // A right one too, with a ticket or without.
                let answer = enter(&mut guard, at, screen, true);
                assert_eq!(answer, Answer::Paused { left });
                let answer = guard.try_pin(at, screen, BOLT, 7);
                assert_eq!(answer, Ok(Answer::Paused { left }));
            }
        }
        now += pause;
    }
    let answer = enter(&mut guard, now, &screens[0], true);
    assert!(
        matches!(answer, Answer::Unlock { wrong: 45, .. }),
        "{answer:?}"
    );
    assert_eq!(guard.to_save().wrong, 0);
    let answer = enter(&mut guard, now, &screens[0], false);
    assert_eq!(answer, Answer::Wrong { tries_left: 4 });
}

/// Somebody took the lantern along and goes on guessing for a year. On the buoy, parents type right PINs all the time.
#[test]
fn a_right_pin_helps_nobody_on_another_screen() {
    let (buoy, lantern) = (screen("buoy"), screen("lantern"));
    let mut now = MINUTE;
    let mut guard = guard(Saved::default(), now);
    let year = now + 365 * DAY;
    let (mut tries, mut minutes) = (0, 15);
    while now < year {
        for tries_left in (0..5).rev() {
            let answer = enter(&mut guard, now, &lantern, false);
            assert_eq!(answer, Answer::Wrong { tries_left });
            tries += 1;
            now += Duration::from_nanos(1);
            // They hear of it, and nobody is in their way.
            let answer = enter(&mut guard, now, &buoy, true);
            assert!(
                matches!(answer, Answer::Unlock { wrong: 1, .. }),
                "{answer:?}"
            );
            assert_eq!(guard.pause_left(), None);
        }
        let left = minutes * MINUTE - Duration::from_nanos(1);
        for right in [true, false] {
            let answer = enter(&mut guard, now, &lantern, right);
            assert_eq!(answer, Answer::Paused { left });
        }
        now += left;
        minutes = (2 * minutes).min(24 * 60);
    }
    assert_eq!(tries, 1855);

    // A right one on the lantern itself starts its count over.
    enter(&mut guard, now, &lantern, true);
    let answer = enter(&mut guard, now, &lantern, false);
    assert_eq!(answer, Answer::Wrong { tries_left: 4 });
}

/// A screen whose count is dropped would start over once it is back in the settings.
#[test]
fn no_count_is_dropped_when_there_is_no_room_for_more() {
    let tries = Tries {
        wrong: 4,
        waited: MINUTE,
    };
    let gone = |many: usize| Saved {
        screens: (0..many)
            .map(|it| (format!("old-{it}").into(), tries))
            .collect(),
        ..Saved::default()
    };
    let screens = ["buoy", "lantern"];
    let most = MOST_COUNTS - screens.len();
    let mut guard = with_screens(&screens, gone(most), MINUTE).unwrap();
    for name in screens {
        enter(&mut guard, MINUTE, &screen(name), false);
    }
    let saved = guard.to_save().screens;
    assert_eq!(saved.len(), MOST_COUNTS);
    assert_eq!(saved["old-7"], tries);
    let full = with_screens(&screens, gone(most + 1), MINUTE);
    assert_eq!(full.err(), Some(TooMany { gone: most + 1 }));
    // It isn't one more when it gets an old name.
    let screens = ["old-7", "lantern"];
    with_screens(&screens, gone(most + 1), MINUTE).unwrap();
}

#[test]
fn only_who_needs_a_pin_gets_a_ticket() {
    use Permission::{CheckPasses, PassWithPin};
    use Permission::{Control, Lock, Pretend, Read, SeeLock, Unlock, UnlockWithPin};
    let mut guard = guard(Saved::default(), MINUTE);
    for (may, denied) in [
        (&[UnlockWithPin][..], Denied::Unseen),
        (&[Read, Control, UnlockWithPin], Denied::Unseen),
        (&[Read, SeeLock, UnlockWithPin], Denied::Forbidden),
        (&[Read, Control, Lock, Pretend], Denied::Forbidden),
        // It needs no PIN.
        (&[Read, Lock, Unlock, UnlockWithPin], Denied::WrongKind),
        // It wasn't in the settings at the start.
        (&[Read, Lock, UnlockWithPin], Denied::Unseen),
    ] {
        let somebody = caller("somebody", may);
        let answer = guard.ask(MINUTE, &somebody, BOLT, 7);
        assert_eq!(answer, Err(denied), "{may:?}");
        let answer = guard.try_pin(MINUTE, &somebody, BOLT, 7);
        assert_eq!(answer, Err(denied), "{may:?}");
    }
    // Each pass needs its own right. Neither the one for doors nor the agent's gives any.
    let [cameras, wall, _] = PURPOSES;
    let all = [Lock, UnlockWithPin, CheckPasses, PassWithPin(wall)];
    let buoy = caller("buoy", &all);
    for (want, answer) in [
        (Want::Pass(cameras), Err(Denied::Unseen)),
        (Want::Pass(wall), Ok(Answer::Good)),
    ] {
        assert_eq!(guard.ask(MINUTE, &buoy, want, 7), answer);
    }
    let answer = guard.try_pin(MINUTE, &buoy, Want::Pass(cameras), 7);
    assert_eq!(answer, Err(Denied::Unseen));
    let answer = guard.ask(MINUTE, &screen("buoy"), Want::Unlock("gull-fan"), 7);
    assert_eq!(answer, Err(Denied::Unseen));
    // Neither do the ones for the garage door and the alarm: not for each other, and not by only seeing one.
    let (garage, alarm) = (Permission::OpenGarageWithPin, Permission::SetAlarm);
    for (may, want, denied) in [
        (&[Read, garage][..], ALARM, Denied::Unseen),
        (&[Read, alarm], GARAGE, Denied::Unseen),
        (&[Read, Lock, UnlockWithPin], GARAGE, Denied::Unseen),
        (&[Read, Lock, UnlockWithPin], ALARM, Denied::Unseen),
        (
            &[Read, garage, Permission::SeeAlarm],
            ALARM,
            Denied::Forbidden,
        ),
        (
            &[Read, alarm, Permission::SeeGarage],
            GARAGE,
            Denied::Forbidden,
        ),
        (&[Read, garage, alarm], BOLT, Denied::Unseen),
    ] {
        let buoy = caller("buoy", may);
        assert_eq!(guard.ask(MINUTE, &buoy, want, 7), Err(denied), "{may:?}");
        let answer = guard.try_pin(MINUTE, &buoy, want, 7);
        assert_eq!(answer, Err(denied), "{may:?}");
    }
    // Its right isn't enough: the lock has to be on its list.
    let may = [Read, Lock, UnlockWithPin];
    let list = Devices::Only(["limpet-latch".to_owned()].into());
    let buoy = Caller::new("buoy", &may, list);
    for (lock, answer) in [(BOLT, Err(Denied::Unseen)), (LATCH, Ok(Answer::Good))] {
        assert_eq!(guard.ask(MINUTE, &buoy, lock, 7), answer);
    }
    let answer = guard.try_pin(MINUTE, &buoy, BOLT, 7);
    assert_eq!(answer, Err(Denied::Unseen));
}

/// Somebody who tries as often as they can on two screens, while the service restarts, with other settings too, the computer
/// sleeps and the clock is set back at random. The test keeps its own books, in real time.
#[test]
fn restarts_and_clocks_give_no_new_tries() {
    // With each of these, a screen has another number, or is gone for a while.
    let settings: [&[&str]; 5] = [
        &["buoy", "lantern"],
        &["lantern", "buoy"],
        &["whelk", "lantern", "buoy"],
        &["buoy"],
        &["whelk", "lantern"],
    ];
    let screens = [screen("buoy"), screen("lantern")];
    // Whether a pause is over by now that began after so many wrong ones.
    let is_over = |wrong: u32, waited: Duration| {
        wrong == 0
            || !wrong.is_multiple_of(5)
            || waited >= (15 * MINUTE * 2_u32.pow(wrong / 5 - 1)).min(DAY)
    };
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |n: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % n
    };
    let (mut longest, mut own_longest) = (0, 0);
    for _ in 0..200 {
        let mut real = Duration::ZERO;
        // What the service takes for now.
        let mut clock = DAY;
        let mut has = settings[0];
        let mut house = guard(Saved::default(), clock);
        let mut wrong = 0;
        let mut last = Duration::ZERO;
        // For each screen, how many were wrong and when the last was.
        let mut own = [(0, Duration::ZERO); 2];
        for _ in 0..300 {
            let passed = Duration::from_secs(match below(4) {
                0 => below(3),
                1 => below(20 * 60),
                _ => below(5 * 3600),
            });
            real += passed;
            match below(6) {
                // The steady clock stood still, and somebody noticed.
                0 => house.forget(clock),
                1 => {
                    // Whole seconds, as in the file.
                    let mut saved = house.to_save();
                    for tries in saved.screens.values_mut() {
                        tries.waited = Duration::from_secs(tries.waited.as_secs());
                    }
                    let waited = Duration::from_secs(saved.waited.as_secs());
                    clock = Duration::from_secs(below(100_000));
                    has = settings[usize::try_from(below(5)).unwrap()];
                    house = with_screens(has, Saved { waited, ..saved }, clock).unwrap();
                }
                2 => {
                    clock = clock.saturating_sub(passed);
                    house.tick(clock);
                }
                _ => {
                    clock += passed;
                    let number = usize::from(below(2) == 0);
                    let screen = &screens[number];
                    if !has.contains(&&**screen.name()) {
                        house.tick(clock);
                        continue;
                    }
                    let (own_wrong, own_last) = &mut own[number];
                    let right = below(40) == 0;
                    match enter(&mut house, clock, screen, right) {
                        answer @ (Answer::Wrong { .. } | Answer::Unlock { .. }) => {
                            assert!(is_over(wrong, real - last), "{wrong} {:?}", real - last);
                            let waited = real - *own_last;
                            assert!(is_over(*own_wrong, waited), "{own_wrong} {waited:?}");
                            longest = longest.max(wrong / 5);
                            own_longest = own_longest.max(*own_wrong / 5);
                            let count = |wrong: u32| if right { 0 } else { wrong + 1 };
                            (wrong, last) = (count(wrong), real);
                            (*own_wrong, *own_last) = (count(*own_wrong), real);
                            match answer {
                                Answer::Wrong { tries_left } => {
                                    let left = |wrong: u32| (5 - wrong % 5) % 5;
                                    assert_eq!(tries_left, left(wrong).min(left(*own_wrong)));
                                }
                                _ => assert!(right),
                            }
                        }
                        answer => assert!(matches!(answer, Answer::Paused { .. }), "{answer:?}"),
                    }
                }
            }
        }
    }
    // It got as far as the pauses that don't get longer any more.
    assert!(longest > 7 && own_longest > 7, "{longest} {own_longest}");
}
