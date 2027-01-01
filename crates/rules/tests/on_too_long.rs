#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use rules::on_too_long::{Act, OnTooLong};
use rules::timed::Known;
use rules::{Kind, Level, Setting};

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

const OFF: Act = Act::Order(Setting::Light {
    on: Some(false),
    brightness: None,
});
const AFTER: u64 = 1800;

/// A lamp that says how it is every ten seconds.
struct Lamp {
    rule: OnTooLong,
    now: u64,
    is: Option<bool>,
}

impl Lamp {
    /// Known to be on for this long.
    fn on_for(seconds: u64) -> Self {
        let rule = OnTooLong::new(Arc::from("squid-lamp"), Kind::Light, s(AFTER)).unwrap();
        let (now, is) = (0, None);
        let mut lamp = Self { rule, now, is };
        lamp.says(Some(true));
        assert_eq!(lamp.run(seconds), []);
        lamp
    }

    fn says(&mut self, is: Option<bool>) {
        self.is = is;
        self.rule.changed(s(self.now), is);
    }

    fn ordered(&mut self, on: Option<bool>, brightness: Option<u8>) -> bool {
        let brightness = brightness.and_then(Level::new);
        let order = Setting::Light { on, brightness };
        self.rule.overruled(s(self.now), order)
    }

    /// Lets the seconds pass. Returns what there was to do, and after how many.
    fn run(&mut self, seconds: u64) -> Vec<(u64, Act)> {
        let mut acts = Vec::new();
        for second in 0..seconds {
            let age = s(self.now % 10);
            let known = self.is.map(|on| Known { on, age });
            let act = self.rule.tick(s(self.now), known);
            acts.extend(act.map(|act| (second, act)));
            self.now += 1;
        }
        acts
    }
}

#[test]
fn only_what_can_be_switched_has_such_a_rule_and_it_only_turns_off() {
    for kind in [Kind::Fan, Kind::Light, Kind::Plug] {
        let mut rule = OnTooLong::new(Arc::from("squid"), kind, s(AFTER)).unwrap();
        let (on, age) = (true, s(0));
        assert_eq!(rule.tick(s(0), Some(Known { on, age })), None);
        let off = Setting::switch(kind, false).unwrap();
        let act = rule.tick(s(AFTER), Some(Known { on, age }));
        assert_eq!(act, Some(Act::Order(off)));
    }
    for kind in [
        Kind::Door,
        Kind::Leak,
        Kind::Temperature,
        Kind::Lock,
        Kind::Garage,
        Kind::Alarm,
    ] {
        assert!(OnTooLong::new(Arc::from("squid"), kind, s(AFTER)).is_none());
    }
}

#[test]
fn what_starts_the_time_over_and_what_doesnt() {
    type Event = fn(&mut Lamp);
    let events: [(Event, bool); 9] = [
        (|lamp| lamp.says(Some(false)), true),
        (|lamp| lamp.rule.forget(), true),
        (|lamp| assert!(!lamp.ordered(Some(true), None)), true),
        (|lamp| assert!(!lamp.ordered(Some(true), Some(40))), true),
        (|lamp| assert!(!lamp.ordered(None, Some(40))), true),
        // The order to turn it off got lost.
        (|lamp| assert!(!lamp.ordered(Some(false), None)), false),
        (|lamp| assert!(!lamp.ordered(Some(false), Some(40))), false),
        (|lamp| assert!(!lamp.ordered(None, None)), false),
        (|lamp| lamp.says(None), false),
    ];
    for (which, (happens, starts_over)) in events.into_iter().enumerate() {
        let mut lamp = Lamp::on_for(AFTER - 100);
        happens(&mut lamp);
        lamp.says(Some(true));
        let after = if starts_over { AFTER } else { 100 };
        assert_eq!(lamp.run(after + 1), [(after, OFF)], "{which}");
    }
}

#[test]
fn without_knowing_that_it_is_on_there_is_no_order() {
    let mut lamp = Lamp::on_for(AFTER - 100);
    lamp.says(None);
    assert_eq!(lamp.run(2 * AFTER), []);
    lamp.says(Some(true));
    assert_eq!(lamp.run(1), [(0, OFF)]);

    let mut lamp = Lamp::on_for(AFTER - 100);
    lamp.says(None);
    assert_eq!(lamp.run(2 * AFTER), []);
    lamp.says(Some(false));
    assert_eq!(lamp.run(2 * AFTER), []);
}

#[test]
fn it_tries_again_gives_up_and_listens_to_a_person() {
    let mut lamp = Lamp::on_for(AFTER);
    let acts = lamp.run(2 * AFTER);
    let (last, orders) = acts.split_last().unwrap();
    assert_eq!((last.1, orders.len()), (Act::GiveUp, 5));
    assert!(orders.iter().all(|(_, act)| *act == OFF));
    // It works again once somebody wanted it on.
    assert!(!lamp.ordered(Some(true), None));
    assert_eq!(lamp.run(AFTER + 1), [(AFTER, OFF)]);
    // While it still tries, an order to turn it off doesn't end that, and one to turn it on does.
    assert!(!lamp.ordered(Some(false), None));
    assert_eq!(lamp.run(70).len(), 1);
    assert!(lamp.ordered(Some(true), None));
    assert_eq!(lamp.run(AFTER), []);
}
