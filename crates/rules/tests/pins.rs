//! Unlocking with a PIN. `crates/pin` proves its promises for every sequence of events. These try the built program, and the
//! way in: who may, for which lock, and that a right PIN gives one order.

// The linter knows test functions, but not their helpers.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use rules::access::Devices;
use rules::pins::{Answer, Guard, Looking, Saved};
use rules::{Caller, Denied, Permission, Turn};

const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 3600);

fn caller(name: &str, may: &[Permission]) -> Caller {
    Caller::new(name, may, Devices::All)
}

fn screen(name: &str) -> Caller {
    use Permission::{Lock, Read, UnlockWithPin};
    caller(name, &[Read, Lock, UnlockWithPin])
}

fn locks() -> Vec<Arc<str>> {
    vec!["barnacle-bolt".into(), "limpet-latch".into()]
}

fn guard(saved: Saved, now: Duration) -> Guard {
    Guard::start(&[screen("buoy"), screen("lantern")], locks(), saved, now)
}

/// One whole try at the first lock.
fn enter(guard: &mut Guard, now: Duration, screen: &Caller, right: bool) -> Answer {
    // As good as random here: it only has to be new.
    let number = now.as_nanos();
    match guard.ask(now, screen, "barnacle-bolt", number).unwrap() {
        Answer::Good => {}
        other => return other,
    }
    match guard.try_pin(now, screen, "barnacle-bolt", number).unwrap() {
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
    assert_eq!(
        guard.ask(MINUTE, &buoy, "limpet-latch", 7),
        Ok(Answer::Good)
    );

    // Another screen, another lock and another number are no use.
    for (screen, lock, number) in [
        (&lantern, "limpet-latch", 7),
        (&buoy, "barnacle-bolt", 7),
        (&buoy, "limpet-latch", 8),
    ] {
        let answer = guard.try_pin(MINUTE, screen, lock, number);
        assert_eq!(answer, Ok(Answer::NoTicket));
    }

    let looking = look(guard.try_pin(MINUTE, &buoy, "limpet-latch", 7));
    let Answer::Unlock { lock, order, wrong } = guard.looked(MINUTE, looking, true) else {
        panic!("a right PIN has to unlock");
    };
    assert_eq!((&*lock, order.turn()), ("limpet-latch", Turn::Unlock));
    assert_eq!(wrong, 0);

    let again = guard.try_pin(MINUTE, &buoy, "limpet-latch", 7);
    assert_eq!(again, Ok(Answer::NoTicket), "one ticket, one try");
}

#[test]
fn a_ticket_and_the_look_at_a_pin_end_after_30_seconds_and_with_a_sleep() {
    let buoy = screen("buoy");
    let second = Duration::from_secs(1);
    let nearly = MINUTE + 30 * second;
    let late = nearly + Duration::from_nanos(1);
    let ticket = |guard: &mut Guard, now| {
        let answer = guard.ask(now, &buoy, "barnacle-bolt", 7);
        assert_eq!(answer, Ok(Answer::Good));
    };

    let mut house = guard(Saved::default(), Duration::ZERO);
    ticket(&mut house, MINUTE);
    let answer = house.try_pin(late, &buoy, "barnacle-bolt", 7);
    assert_eq!(answer, Ok(Answer::NoTicket));

    // Looking at it took too long.
    let mut house = guard(Saved::default(), Duration::ZERO);
    ticket(&mut house, MINUTE);
    let looking = look(house.try_pin(nearly, &buoy, "barnacle-bolt", 7));
    assert_eq!(house.looked(late, looking, true), Answer::NoTicket);
    assert_eq!(house.to_save().wrong, 1);

    // A sleep, and a clock that was set back.
    let changes: [fn(&mut Guard); 2] = [|it| it.forget(MINUTE), |it| it.tick(MINUTE / 2)];
    for change in changes {
        let mut house = guard(Saved::default(), Duration::ZERO);
        ticket(&mut house, MINUTE);
        change(&mut house);
        let answer = house.try_pin(MINUTE, &buoy, "barnacle-bolt", 7);
        assert_eq!(answer, Ok(Answer::NoTicket));

        ticket(&mut house, MINUTE);
        let looking = look(house.try_pin(MINUTE, &buoy, "barnacle-bolt", 7));
        change(&mut house);
        assert_eq!(house.looked(MINUTE, looking, true), Answer::NoTicket);
    }
}

#[test]
fn five_wrong_ones_from_all_screens_and_then_longer_and_longer_pauses() {
    let screens = [screen("buoy"), screen("lantern")];
    let mut now = MINUTE;
    let mut guard = guard(Saved::default(), now);
    for minutes in [15, 30, 60, 120, 240, 480, 960, 1440, 1440] {
        for (tries_left, screen) in (0..5).rev().zip(screens.iter().cycle()) {
            now += Duration::from_secs(1);
            let answer = enter(&mut guard, now, screen, false);
            assert_eq!(answer, Answer::Wrong { tries_left });
        }
        let pause = minutes * MINUTE;
        let nearly = now + pause - Duration::from_nanos(1);
        for (at, left) in [(now, pause), (nearly, Duration::from_nanos(1))] {
            for screen in &screens {
                // A right one too, with a ticket or without.
                let answer = enter(&mut guard, at, screen, true);
                assert_eq!(answer, Answer::Paused { left });
                let answer = guard.try_pin(at, screen, "barnacle-bolt", 7);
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

#[test]
fn only_who_needs_a_pin_gets_a_ticket() {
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
        let answer = guard.ask(MINUTE, &somebody, "barnacle-bolt", 7);
        assert_eq!(answer, Err(denied), "{may:?}");
        let answer = guard.try_pin(MINUTE, &somebody, "barnacle-bolt", 7);
        assert_eq!(answer, Err(denied), "{may:?}");
    }
    let answer = guard.ask(MINUTE, &screen("buoy"), "gull-fan", 7);
    assert_eq!(answer, Err(Denied::Unseen));
    // Its right isn't enough: the lock has to be on its list.
    let may = [Read, Lock, UnlockWithPin];
    let list = Devices::Only(["limpet-latch".to_owned()].into());
    let buoy = Caller::new("buoy", &may, list);
    for (lock, answer) in [
        ("barnacle-bolt", Err(Denied::Unseen)),
        ("limpet-latch", Ok(Answer::Good)),
    ] {
        assert_eq!(guard.ask(MINUTE, &buoy, lock, 7), answer);
    }
    let answer = guard.try_pin(MINUTE, &buoy, "barnacle-bolt", 7);
    assert_eq!(answer, Err(Denied::Unseen));
}

/// Somebody who tries as often as they can, while the service restarts, the computer sleeps and the clock is set back at random.
/// The test keeps its own books, in real time.
#[test]
fn restarts_and_clocks_give_no_new_tries() {
    let screens = [screen("buoy"), screen("lantern")];
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |n: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % n
    };
    let mut longest = 0;
    for _ in 0..200 {
        let mut real = Duration::ZERO;
        // What the service takes for now.
        let mut clock = DAY;
        let mut house = guard(Saved::default(), clock);
        let mut wrong = 0;
        let mut last = Duration::ZERO;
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
                    let saved = house.to_save();
                    let waited = Duration::from_secs(saved.waited.as_secs());
                    clock = Duration::from_secs(below(100_000));
                    house = guard(Saved { waited, ..saved }, clock);
                }
                2 => {
                    clock = clock.saturating_sub(passed);
                    house.tick(clock);
                }
                _ => {
                    clock += passed;
                    let screen = &screens[usize::from(below(2) == 0)];
                    let right = below(40) == 0;
                    match enter(&mut house, clock, screen, right) {
                        answer @ (Answer::Wrong { .. } | Answer::Unlock { .. }) => {
                            assert_eq!(matches!(answer, Answer::Unlock { .. }), right);
                            if wrong > 0 && wrong % 5 == 0 {
                                let pause = (15 * MINUTE * 2_u32.pow(wrong / 5 - 1)).min(DAY);
                                assert!(real - last >= pause, "{wrong} wrong: {:?}", real - last);
                                longest = longest.max(wrong / 5);
                            }
                            wrong = if right { 0 } else { wrong + 1 };
                            last = real;
                        }
                        answer => assert!(matches!(answer, Answer::Paused { .. }), "{answer:?}"),
                    }
                }
            }
        }
    }
    // It got as far as the pauses that don't get longer any more.
    assert!(longest > 7, "{longest}");
}
