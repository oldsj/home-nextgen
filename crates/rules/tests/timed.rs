#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use rules::timed::{Days, Due, Known, LocalTime, Timed, Weekday};
use rules::{Kind, Setting};

const AT: u32 = 10 * 3600 + 30 * 60;

fn rule() -> Timed {
    let fans = ["gull-fan", "porthole-fan"].map(|fan| (Arc::from(fan), Kind::Fan));
    Timed::new(AT, Days::ALL, false, fans).unwrap()
}

fn known(on: Option<bool>) -> Option<Known> {
    let age = Duration::ZERO;
    on.map(|on| Known { on, age })
}

fn at(day: i64, second: u32) -> LocalTime {
    LocalTime { day, second }
}

/// Runs a whole morning, a tick each second from the set time. `is_on` gets the second and how often
/// the fan was told to turn off. Returns when it was told, and whether the rule gave up.
fn morning(
    rule: &mut Timed,
    day: i64,
    is_on: impl Fn(u32, usize) -> Option<bool>,
) -> (Vec<u32>, bool) {
    let gull = [Arc::<str>::from("gull-fan")];
    let off = Setting::Fan {
        on: Some(false),
        speed: None,
    };
    let (mut told, mut missed) = (Vec::new(), Vec::new());
    for second in 0..3600 {
        let is_on = |fan: &str| match fan {
            "gull-fan" => known(is_on(second, told.len())),
            _ => known(Some(false)),
        };
        let morning = rule.tick(at(day, AT + second), is_on);
        if !morning.orders.is_empty() {
            assert_eq!(morning.orders, [(gull[0].clone(), off)]);
            told.push(second);
        }
        missed.extend(morning.missed);
    }
    assert!(missed.is_empty() || missed == gull);
    (told, !missed.is_empty())
}

#[test]
fn turns_off_the_fans_that_are_on_once_a_day() {
    let mut rule = rule();
    assert_eq!(
        rule.tick(at(1, AT - 1), |_| known(Some(true))),
        Due::default()
    );
    let once = (vec![0], false);
    assert_eq!(morning(&mut rule, 1, |_, told| Some(told == 0)), once);
    // The clock went back an hour.
    assert_eq!(morning(&mut rule, 1, |_, _| Some(true)), (vec![], false));
    assert_eq!(morning(&mut rule, 2, |_, told| Some(told == 0)), once);
}

#[test]
fn somebody_can_turn_it_on_again() {
    // Ten seconds after the rule turned it off.
    let again = |second, told| Some(told == 0 || second >= 10);
    assert_eq!(morning(&mut rule(), 1, again), (vec![0], false));
    // It was off all along, and somebody wants it on.
    let wanted = |second, _| Some(second >= 61);
    assert_eq!(morning(&mut rule(), 1, wanted), (vec![], false));
}

#[test]
fn tries_again_until_it_is_off_or_the_time_is_up() {
    let fails_twice = |_, told| Some(told < 3);
    let told = vec![0, 60, 120];
    assert_eq!(morning(&mut rule(), 1, fails_twice), (told, false));
    let told = (0..10).map(|minute| minute * 60).collect();
    assert_eq!(morning(&mut rule(), 1, |_, _| Some(true)), (told, true));
}

#[test]
fn waits_for_news_but_not_for_long() {
    // "Off" was old news, and "on" came half a minute later.
    let late = |second, told| Some(second >= 34 && told == 0);
    assert_eq!(morning(&mut rule(), 1, late), (vec![34], false));
    let unknown = |until| move |second, told| (second >= until).then_some(told == 0);
    let morning = |until| morning(&mut rule(), 1, unknown(until));
    assert_eq!(morning(300), (vec![300], false));
    assert_eq!(morning(600), (vec![], true));
}

#[test]
fn a_clock_that_goes_back_changes_nothing() {
    // It gave up, and then the same hour comes again.
    let mut again = rule();
    assert_eq!(morning(&mut again, 1, |_, _| None), (vec![], true));
    assert_eq!(morning(&mut again, 1, |_, _| Some(true)), (vec![], false));
    // One second back, to before the time.
    let mut rule = rule();
    rule.tick(at(1, AT), |_| None);
    assert_eq!(rule.tick(at(1, AT - 1), |_| None), Due::default());
    // The computer slept until the next day.
    assert_eq!(rule.tick(at(2, 0), |_| None).missed.len(), 2);
}

#[test]
fn a_day_that_was_skipped_is_told_once_when_it_matters() {
    const LATE: u32 = AT + 600;
    // Whether the first tick that looks says that it is still on, and whether it gives up.
    let look = |rule: &mut Timed, day, second, is_on| {
        let due = rule.tick(at(day, second), |_| known(is_on));
        assert!(second < LATE || due.orders.is_empty());
        (due.still_on.len(), due.missed.len())
    };
    let watched = || {
        let mut rule = rule();
        rule.watch("gull-fan");
        rule
    };
    let (on, off) = (Some(true), Some(false));
    assert_eq!(look(&mut rule(), 1, LATE, on), (0, 0), "not watched");

    let mut rule = watched();
    assert_eq!(look(&mut rule, 1, LATE, None), (0, 0));
    assert_eq!(look(&mut rule, 1, LATE + 900, on), (1, 0));
    assert_eq!(look(&mut rule, 1, LATE + 901, on), (0, 0));
    // The clock goes back. The rule runs, and what it says when it gives up was said about one of them.
    let due = rule.tick(at(1, AT), |_| known(on));
    assert_eq!(due.orders.len(), 2);
    assert_eq!(look(&mut rule, 1, LATE, on), (0, 1));
    assert_eq!(look(&mut rule, 1, LATE + 1, on), (0, 0));
    assert_eq!(look(&mut rule, 2, LATE, on), (1, 0));

    // It was off, and somebody turned it on later.
    let mut rule = watched();
    assert_eq!(look(&mut rule, 1, LATE, off), (0, 0));
    assert_eq!(look(&mut rule, 1, LATE + 1, on), (0, 0));

    // The rule did its work, or gave up.
    let mut rule = watched();
    assert_eq!(look(&mut rule, 1, AT + 60, off), (0, 0));
    assert_eq!(look(&mut rule, 1, LATE, on), (0, 0));
    let mut rule = watched();
    assert_eq!(look(&mut rule, 1, AT, on), (0, 0));
    assert_eq!(look(&mut rule, 1, LATE, on), (0, 2));
}

/// A kettle that is turned on, as somebody who plays the clock and the plug sees it.
struct Kettle {
    rule: Timed,
    is: Option<bool>,
    /// The time of its last word, in the seconds that `run` counts.
    said: u32,
    ran: u32,
}

const ON: Setting = Setting::Plug { on: true };

impl Kettle {
    fn at(second: u32, days: Days) -> Self {
        let kettle = [(Arc::from("whale-kettle"), Kind::Plug)];
        Self {
            rule: Timed::new(second, days, true, kettle).unwrap(),
            is: Some(false),
            said: 0,
            ran: 0,
        }
    }

    /// Looked before the time, on day 1.
    fn waiting() -> Self {
        let mut kettle = Self::at(AT, Days::ALL);
        assert_eq!(kettle.run(1, AT - 5, 5), (vec![], false));
        kettle
    }

    /// The plug says something.
    fn says(&mut self, is: Option<bool>) {
        self.is = is;
        self.said = self.ran;
        self.rule.changed("whale-kettle", is);
    }

    /// A tick each second. Returns the times of the orders, and whether it gave up. The plug says how
    /// it is every ten seconds, and never does what it is told.
    fn run(&mut self, day: i64, from: u32, seconds: u32) -> (Vec<u32>, bool) {
        let (mut told, mut missed) = (Vec::new(), false);
        for second in from..from + seconds {
            self.ran += 1;
            if self.ran.is_multiple_of(10) {
                self.said = self.ran;
            }
            let age = Duration::from_secs((self.ran - self.said).into());
            let is = self.is.map(|on| Known { on, age });
            let due = self.rule.tick(at(day, second), |_| is);
            for (name, setting) in due.orders {
                assert_eq!((&*name, setting), ("whale-kettle", ON));
                told.push(second);
            }
            missed |= !due.missed.is_empty();
        }
        (told, missed)
    }
}

const NOTHING: (Vec<u32>, bool) = (Vec::new(), false);
const GAVE_UP: (Vec<u32>, bool) = (Vec::new(), true);

#[test]
fn on_comes_once_a_date_and_again_only_while_it_stays_off() {
    let mut kettle = Kettle::waiting();
    let (told, missed) = kettle.run(1, AT, 3600);
    assert_eq!((told.len(), told[0], missed), (10, AT, true));
    assert!(told.windows(2).all(|two| two[1] - two[0] >= 60), "{told:?}");
    // The same hour comes again.
    assert_eq!(kettle.run(1, AT - 600, 3600), NOTHING);
    assert_eq!(kettle.run(2, AT - 5, 6), (vec![AT], false));

    // The hour comes again while it still tries.
    let mut kettle = Kettle::waiting();
    assert_eq!(kettle.run(1, AT, 1), (vec![AT], false));
    assert_eq!(kettle.run(1, AT - 3000, 6000), GAVE_UP);
}

#[test]
fn on_leaves_it_alone_once_it_was_on() {
    let mut kettle = Kettle::waiting();
    kettle.is = Some(true);
    assert_eq!(kettle.run(1, AT, 5), NOTHING);
    kettle.says(Some(false));
    assert_eq!(kettle.run(1, AT + 5, 3600), NOTHING);

    // On and off again between two ticks.
    let mut kettle = Kettle::waiting();
    assert_eq!(kettle.run(1, AT, 1), (vec![AT], false));
    kettle.says(Some(true));
    kettle.says(Some(false));
    assert_eq!(kettle.run(1, AT + 1, 3600), NOTHING);
}

#[test]
fn on_ends_with_an_order_from_somebody_else() {
    let mut kettle = Kettle::waiting();
    assert!(!kettle.rule.overruled("whale-kettle"), "not yet");
    assert_eq!(kettle.run(1, AT, 1), (vec![AT], false));
    assert!(!kettle.rule.overruled("gull-fan"));
    assert!(kettle.rule.overruled("whale-kettle"));
    assert_eq!(kettle.run(1, AT + 1, 3600), NOTHING);
    assert_eq!(kettle.run(2, AT - 5, 6), (vec![AT], false));
}

#[test]
fn on_does_nothing_while_the_state_is_unknown() {
    let mut kettle = Kettle::waiting();
    kettle.says(None);
    assert_eq!(kettle.run(1, AT, 300), NOTHING);
    kettle.says(Some(false));
    assert_eq!(kettle.run(1, AT + 300, 1), (vec![AT + 300], false));
    // After an order, it can have been on and off while nobody knew.
    kettle.says(None);
    kettle.says(Some(false));
    assert_eq!(kettle.run(1, AT + 301, 3600), GAVE_UP);

    let mut kettle = Kettle::waiting();
    kettle.says(None);
    assert_eq!(kettle.run(1, AT, 3600), GAVE_UP);
}

#[test]
fn on_doesnt_take_an_old_off_for_an_answer() {
    let mut kettle = Kettle::waiting();
    let ages = [
        (0, 0, true),
        (60, 60, false),
        (60, 50, false),
        (60, 49, true),
    ];
    for (second, age, orders) in ages {
        let age = Duration::from_secs(age);
        let old = |_: &str| Some(Known { on: false, age });
        let due = kettle.rule.tick(at(1, AT + second), old);
        assert_eq!(!due.orders.is_empty(), orders, "{second} {age:?}");
    }
}

#[test]
fn on_begins_only_when_somebody_sees_the_time_come() {
    // A start right at the time, and one before the same hour comes again.
    let mut kettle = Kettle::at(AT, Days::ALL);
    assert_eq!(kettle.run(1, AT, 1200), NOTHING);
    assert_eq!(kettle.run(1, AT - 1200, 3600), NOTHING);
    assert_eq!(kettle.run(2, AT - 5, 6), (vec![AT], false));

    // The clock jumped over the time, by a little or by much.
    for late in [0, 20, 3600] {
        let mut kettle = Kettle::waiting();
        kettle.rule.lose_sight();
        assert_eq!(kettle.run(1, AT + late, 3600), NOTHING);
    }
    // It jumped after an order.
    let mut kettle = Kettle::waiting();
    assert_eq!(kettle.run(1, AT, 1), (vec![AT], false));
    kettle.rule.lose_sight();
    assert_eq!(kettle.run(1, AT + 120, 3600), GAVE_UP);
}

#[test]
fn on_at_an_hour_that_doesnt_come_is_skipped() {
    const TWO: u32 = 2 * 3600;
    const THREE: u32 = 3 * 3600;
    for (set, comes) in [(TWO + 1800, false), (THREE, true)] {
        let mut kettle = Kettle::at(set, Days::ALL);
        assert_eq!(kettle.run(1, TWO - 60, 60), NOTHING);
        let (told, _) = kettle.run(1, THREE, 5);
        assert_eq!(!told.is_empty(), comes, "{set}");
        assert_eq!(kettle.run(1, THREE + 5, 50).0, [0; 0]);
    }
}

#[test]
fn on_at_midnight_and_on_its_days() {
    const DAY: u32 = 24 * 3600;
    // January 1, 1970 was a Thursday, and is day 0.
    let friday = Days::NONE.with(Weekday::Friday);
    let mut kettle = Kettle::at(0, friday);
    for day in 0..15 {
        let told = kettle.run(day, 0, 60).0;
        let comes = day == 1 || day == 8;
        assert_eq!(told, vec![0; usize::from(comes)], "{day}");
        kettle.is = Some(comes);
        kettle.run(day, 60, 5);
        kettle.is = Some(false);
        kettle.run(day, DAY - 5, 5);
    }

    // It still tries when the date changes: that is another day.
    let mut kettle = Kettle::at(DAY - 600, Days::ALL);
    kettle.run(1, DAY - 605, 5);
    assert_eq!(kettle.run(1, DAY - 600, 600).0.len(), 10);
    assert_eq!(kettle.run(2, 0, 3600), GAVE_UP);
}

#[test]
fn off_only_on_its_days() {
    let fan = [(Arc::from("gull-fan"), Kind::Fan)];
    let friday = Days::NONE.with(Weekday::Friday);
    let mut rule = Timed::new(AT, friday, false, fan).unwrap();
    for day in 0..15 {
        let due = rule.tick(at(day, AT), |_| known(Some(true)));
        assert_eq!(!due.orders.is_empty(), day == 1 || day == 8, "{day}");
    }
}

#[test]
fn nothing_but_fans_lights_and_plugs() {
    for on in [true, false] {
        for kind in [Kind::Lock, Kind::Door, Kind::Leak] {
            let device = [(Arc::from("barnacle-bolt"), kind)];
            assert!(Timed::new(AT, Days::ALL, on, device).is_none(), "{kind:?}");
        }
    }
}
