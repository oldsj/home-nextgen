#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use rules::Setting;
use rules::heats_again::{Act, HeatsAgain, Limits};
use rules::timed::Known;

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

const OFF: Act = Act::Order(Setting::Plug { on: false });
/// The plug has to be on for this long.
const AFTER: u64 = 1800;
const HOT: Option<u32> = Some(900);
const WARM: Option<u32> = Some(799);

/// A kettle that keeps warm, with a plug that says how it is every ten seconds.
struct Kettle {
    rule: HeatsAgain,
    now: u64,
    is: Option<bool>,
    watts: Option<u32>,
    /// It says nothing about its watts.
    mute: bool,
}

impl Kettle {
    /// On for `on` seconds, and it heated for the first 300.
    fn on_for(on: u64) -> Self {
        let limits = Limits {
            watts: 800,
            lasts: s(20),
            after: s(AFTER),
            max_age: s(120),
        };
        let mut kettle = Self {
            rule: HeatsAgain::new(Arc::from("whale-kettle"), limits),
            now: 0,
            is: None,
            watts: Some(0),
            mute: false,
        };
        kettle.says(Some(true));
        assert_eq!(kettle.run(300, HOT), []);
        assert_eq!(kettle.run(on - 300, WARM), []);
        kettle
    }

    fn says(&mut self, is: Option<bool>) {
        self.is = is;
        self.rule.changed(s(self.now), is);
    }

    /// Lets the seconds pass. Returns what there was to do, and after how many.
    fn run(&mut self, seconds: u64, watts: Option<u32>) -> Vec<(u64, Act)> {
        self.watts = watts;
        let mut acts = Vec::new();
        for second in 0..seconds {
            if self.now.is_multiple_of(10) && !self.mute {
                self.rule.measured(s(self.now), self.watts);
            }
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
fn only_a_new_start_after_the_whole_time_turns_it_off() {
    let mut kettle = Kettle::on_for(AFTER);
    assert_eq!(kettle.run(30, HOT), [(20, OFF)]);

    // Ten seconds too early: that start never counts, however long it goes on. The next one does.
    let mut kettle = Kettle::on_for(AFTER - 10);
    assert_eq!(kettle.run(3600, HOT), []);
    assert_eq!(kettle.run(10, WARM), []);
    assert_eq!(kettle.run(30, HOT), [(20, OFF)]);

    // Too short.
    let mut kettle = Kettle::on_for(AFTER);
    for _ in 0..20 {
        assert_eq!(kettle.run(20, HOT), []);
        assert_eq!(kettle.run(10, WARM), []);
    }

    // The first heating takes longer than the whole time.
    let mut kettle = Kettle::on_for(300);
    assert_eq!(kettle.run(2 * AFTER, HOT), []);
}

#[test]
fn unknown_is_no_reason_to_act() {
    // Nobody knows whether the watts were low right before.
    let mut kettle = Kettle::on_for(AFTER);
    assert_eq!(kettle.run(10, None), []);
    assert_eq!(kettle.run(600, HOT), []);
    assert_eq!(kettle.run(10, WARM), []);
    assert_eq!(kettle.run(30, HOT), [(20, OFF)]);

    // The meter was silent for longer than its word counts.
    let mut kettle = Kettle::on_for(AFTER);
    kettle.mute = true;
    assert_eq!(kettle.run(200, WARM), []);
    kettle.mute = false;
    assert_eq!(kettle.run(600, HOT), []);

    // It is silent after the start: nobody knows how long that lasts.
    let mut kettle = Kettle::on_for(AFTER);
    assert_eq!(kettle.run(5, HOT), []);
    kettle.mute = true;
    assert_eq!(kettle.run(600, HOT), []);

    // One word from before the last one says nothing.
    let mut kettle = Kettle::on_for(AFTER);
    kettle.rule.measured(s(5), HOT);
    assert_eq!(kettle.run(600, WARM), []);
}

#[test]
fn the_time_starts_again_after_a_gap_and_after_off() {
    type Break = fn(&mut Kettle);
    let breaks: [Break; 4] = [
        |kettle| {
            kettle.says(None);
            kettle.says(Some(true));
        },
        |kettle| {
            kettle.says(Some(false));
            kettle.says(Some(true));
        },
        |kettle| kettle.rule.forget(),
        |kettle| assert!(!kettle.rule.overruled(s(kettle.now))),
    ];
    for (which, happens) in breaks.into_iter().enumerate() {
        let mut kettle = Kettle::on_for(AFTER);
        happens(&mut kettle);
        assert_eq!(kettle.run(10, WARM), [], "{which}");
        assert_eq!(kettle.run(AFTER - 20, HOT), [], "{which}");
        assert_eq!(kettle.run(20, WARM), [], "{which}");
        assert_eq!(kettle.run(30, HOT), [(20, OFF)], "{which}");
    }
}

#[test]
fn it_tries_again_until_it_is_off_and_not_for_ever() {
    let orders = |acts: &[(u64, Act)]| acts.iter().filter(|(_, act)| *act == OFF).count();
    let mut kettle = Kettle::on_for(AFTER);
    let acts = kettle.run(3600, HOT);
    assert_eq!(orders(&acts), 5);
    assert!(acts.windows(2).all(|two| two[1].0 - two[0].0 >= 60));
    assert_eq!(acts.last().unwrap().1, Act::GiveUp);
    assert_eq!(acts.len(), 6);
    // Another start changes nothing, until it was off.
    kettle.run(60, WARM);
    assert_eq!(kettle.run(3600, HOT), []);

    // The second order works, and then somebody turns it on again.
    let mut kettle = Kettle::on_for(AFTER);
    assert_eq!(orders(&kettle.run(90, HOT)), 2);
    kettle.says(Some(false));
    kettle.says(Some(true));
    assert_eq!(kettle.run(3600, HOT), []);

    // Nobody knows for a while whether the first order worked. It didn't.
    let mut kettle = Kettle::on_for(AFTER);
    assert_eq!(kettle.run(21, HOT), [(20, OFF)]);
    kettle.says(None);
    assert_eq!(kettle.run(200, HOT), []);
    kettle.says(Some(true));
    assert_eq!(orders(&kettle.run(30, HOT)), 1);
    // And from here on nobody knows it any more.
    kettle.says(None);
    let acts = kettle.run(3600, HOT);
    assert_eq!((acts.len(), acts[0].1), (1, Act::GiveUp));
}

#[test]
fn an_order_from_somebody_else_ends_it() {
    let mut kettle = Kettle::on_for(AFTER);
    assert_eq!(kettle.run(21, HOT), [(20, OFF)]);
    assert!(kettle.rule.overruled(s(kettle.now)));
    assert_eq!(kettle.run(3600, HOT), []);
}
