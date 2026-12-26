use std::sync::Arc;

use rules::fans::{LocalTime, Morning, MorningFans};

const AT: u32 = 10 * 3600 + 30 * 60;

fn rule() -> MorningFans {
    MorningFans::new(AT, ["gull-fan", "porthole-fan"].map(Arc::from))
}

fn at(day: i64, second: u32) -> LocalTime {
    LocalTime { day, second }
}

/// Runs a whole morning, a tick each second from the set time. `is_on` gets the second and how often
/// the fan was told to turn off. Returns when it was told, and whether the rule gave up.
fn morning(
    rule: &mut MorningFans,
    day: i64,
    is_on: impl Fn(u32, usize) -> Option<bool>,
) -> (Vec<u32>, bool) {
    let gull = [Arc::from("gull-fan")];
    let (mut told, mut missed) = (Vec::new(), Vec::new());
    for second in 0..3600 {
        let known = |fan: &str| match fan {
            "gull-fan" => is_on(second, told.len()),
            _ => Some(false),
        };
        let morning = rule.tick(at(day, AT + second), known);
        if !morning.off.is_empty() {
            assert_eq!(morning.off, gull);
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
    assert_eq!(rule.tick(at(1, AT - 1), |_| Some(true)), Morning::default());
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
    assert_eq!(rule.tick(at(1, AT - 1), |_| None), Morning::default());
    // The computer slept until the next day.
    assert_eq!(rule.tick(at(2, 0), |_| None).missed.len(), 2);
}
