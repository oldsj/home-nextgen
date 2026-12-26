use std::sync::Arc;

use rules::fans::{LocalTime, MorningFans};

const AT: u32 = 10 * 3600 + 30 * 60;

fn rule() -> MorningFans {
    MorningFans::new(AT, ["gull-fan", "porthole-fan"].map(Arc::from))
}

fn at(day: i64, second: u32) -> LocalTime {
    LocalTime { day, second }
}

#[test]
fn turns_off_the_fans_that_are_on_once_a_day() {
    let mut rule = rule();
    let gull_on = |fan: &str| Some(fan == "gull-fan");
    assert!(rule.tick(at(1, AT - 1), gull_on).is_empty());
    assert_eq!(rule.tick(at(1, AT), gull_on), [Arc::from("gull-fan")]);
    // Somebody turned it on again, or the clock went back an hour.
    assert!(rule.tick(at(1, AT + 1), gull_on).is_empty());
    assert!(rule.tick(at(1, AT - 3600), gull_on).is_empty());
    assert!(rule.tick(at(1, AT), gull_on).is_empty());
    assert_eq!(rule.tick(at(2, AT + 5), gull_on), [Arc::from("gull-fan")]);
}

#[test]
fn waits_for_an_unknown_fan_but_not_for_long() {
    let mut rule = rule();
    assert!(rule.tick(at(1, AT), |_| None).is_empty());
    assert_eq!(rule.tick(at(1, AT + 60), |_| Some(true)).len(), 2);
    assert!(rule.tick(at(2, AT), |_| None).is_empty());
    assert!(rule.tick(at(2, AT + 600), |_| Some(true)).is_empty());
}
