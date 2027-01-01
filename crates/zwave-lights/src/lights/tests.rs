//! A day in no time: what the radio program and our service say is made up, and so is the clock.

use serde_json::{Value, json};
use zwave_lights::words::Level;

use super::*;
use crate::guard::Gate;
use crate::guard::tests::{chosen, light, takes};

const HALL: u16 = 12;
const PLUG: u16 = 300;

fn level(level: u8) -> State {
    State::Level(Level::near(level))
}

struct Play {
    lights: Lights,
    now: Instant,
    orders: u64,
    /// Whether there is enough left for questions that can wait.
    spare: bool,
}

/// What left: its number, and the rest of it.
type Sent = Option<(u64, Value)>;

impl Play {
    /// A dimmer in the hall and a plug. Both are known, and our service is there.
    fn new() -> Self {
        let mut play = Self::fresh();
        play.start();
        play.settle(json!(0), json!(true));
        play.words();
        play
    }

    fn fresh() -> Self {
        let now = Instant::now();
        let both = vec![
            chosen("hall", HALL, Kind::Dimmer),
            chosen("plug", PLUG, Kind::Switch),
        ];
        let mut lights = Lights::new(both, now);
        lights.house_came();
        Self {
            lights,
            now,
            orders: 0,
            spare: true,
        }
    }

    fn start(&mut self) {
        let world = json!({
            "controller": {"status": 0},
            "nodes": [light(HALL, Kind::Dimmer), light(PLUG, Kind::Switch), {"nodeId": 1}]
        });
        let world = serde_json::from_value(world).unwrap();
        self.lights.start(&world, self.now);
    }

    fn pass(&mut self, millis: u64) {
        self.now += Duration::from_millis(millis);
        self.lights.tick(self.now).unwrap();
    }

    fn sent(&mut self) -> Sent {
        let (id, command) = self.lights.next(self.now, self.spare)?;
        let mut text: Value = serde_json::from_str(&command.text(id)).unwrap();
        let text = text.as_object_mut().unwrap();
        assert_eq!(text.remove("messageId"), Some(json!(id.to_string())));
        Some((id, json!(text)))
    }

    /// Waits for what leaves next, and gives back how long that took.
    fn next(&mut self) -> (u64, Value, Duration) {
        let since = self.now;
        loop {
            if let Some((id, text)) = self.sent() {
                return (id, text, self.now - since);
            }
            self.pass(50);
            assert!(self.now - since < Duration::from_secs(3600), "nothing left");
        }
    }

    /// The next one has to be a question. Answers it, with what the radio program says beside it.
    fn answer(&mut self, value: &Value) -> Duration {
        let (id, text, waited) = self.next();
        assert_eq!(text["command"], "node.poll_value");
        let node = text["nodeId"].as_u64().unwrap();
        self.updated(node.try_into().unwrap(), value);
        self.result(id, &json!({"value": value}));
        waited
    }

    /// Answers every question until none is due for a while.
    fn settle(&mut self, hall: Value, plug: Value) {
        loop {
            let since = self.now;
            while !self.lights.ready(self.now, true) {
                self.pass(50);
                if self.now - since > Duration::from_secs(30) {
                    return;
                }
            }
            let (id, text, _) = self.next();
            let value = if text["nodeId"] == HALL { &hall } else { &plug };
            self.updated(text["nodeId"].as_u64().unwrap().try_into().unwrap(), value);
            self.result(id, &json!({"value": value}));
        }
    }

    fn says(&mut self, message: &Value) {
        let text = message.to_string();
        let message = serde_json::from_str(&text).unwrap();
        self.lights.heard(&message, self.now).unwrap();
    }

    fn result(&mut self, id: u64, result: &Value) {
        self.says(&json!({
            "type": "result", "success": true, "messageId": id.to_string(), "result": result
        }));
    }

    fn fails(&mut self, id: u64) {
        self.says(&json!({
            "type": "result", "success": false, "messageId": id.to_string(),
            "errorCode": "zwave_error", "zwaveErrorCode": 204
        }));
    }

    fn event(&mut self, event: Value) {
        self.says(&json!({"type": "event", "event": event}));
    }

    /// What the radio program says by itself: it heard it, or it only assumes it.
    fn updated(&mut self, node: u16, value: &Value) {
        let class = if node == HALL { 38 } else { 37 };
        self.event(json!({
            "source": "node", "event": "value updated", "nodeId": node, "args": {
                "commandClass": class, "endpoint": 0, "property": "currentValue",
                "newValue": value, "prevValue": 5
            }
        }));
    }

    fn order(&mut self, light: &str, to: State) -> u64 {
        self.orders += 1;
        let leave_by = self.lights.clock(self.now) + 4000;
        let order = FromHouse::Set {
            id: self.orders,
            light: light.into(),
            to,
            leave_by,
        };
        self.lights.house_said(order, self.now);
        self.orders
    }

    fn ask(&mut self, light: &str) {
        let light = light.into();
        self.lights.house_said(FromHouse::Ask { light }, self.now);
    }

    fn stick(&mut self, status: u8) {
        self.event(json!({"source": "controller", "event": "status changed", "status": status}));
    }

    fn words(&mut self) -> Vec<FromLights> {
        std::iter::from_fn(|| self.lights.word()).collect()
    }
}

fn is(light: &str, state: Option<State>) -> FromLights {
    FromLights::Light {
        light: light.into(),
        kind: if light == "hall" {
            Kind::Dimmer
        } else {
            Kind::Switch
        },
        state,
    }
}

const fn came(id: u64, came: Came) -> FromLights {
    FromLights::Order { id, came }
}

#[test]
fn what_was_remembered_says_nothing() {
    let mut play = Play::fresh();
    play.start();
    assert_eq!(play.words(), [is("hall", None), is("plug", None)]);
    // Without an answer there is no order either.
    let id = play.order("hall", State::Off);
    assert_eq!(play.words(), [came(id, Came::NotSent)]);
    // Nor does what the radio program may only assume count.
    play.updated(HALL, &json!(40));
    assert_eq!(play.words(), []);
    play.answer(&json!(41));
    assert_eq!(play.words(), [is("hall", Some(level(41)))]);
}

#[test]
fn done_is_what_the_light_says_after_the_order() {
    let mut play = Play::new();
    let order = play.order("hall", level(60));
    let (id, text, waited) = play.next();
    assert_eq!(waited, Duration::ZERO);
    assert_eq!(text["command"], "node.set_value");
    assert_eq!(text["value"], 60);
    // The radio program took it, and says what it assumes now.
    play.updated(HALL, &json!(60));
    play.result(id, &json!({"result": {"status": 255}}));
    play.updated(HALL, &json!(60));
    assert_eq!(play.words(), []);
    // The light is on its way.
    play.answer(&json!(20));
    play.answer(&json!(45));
    let told = [20, 45].map(|it| is("hall", Some(level(it))));
    assert_eq!(play.words(), told);
    play.answer(&json!(59));
    let there = is("hall", Some(level(59)));
    let told = [there.clone(), came(order, Came::Done)];
    assert_eq!(play.words(), told);
    // Once more, and then not for a while.
    play.answer(&json!(59));
    assert_eq!(play.words(), [there]);
    play.settle(json!(59), json!(true));
    assert!(play.answer(&json!(true)) > Duration::from_secs(8 * 60));
}

#[test]
fn a_slow_light_has_time_until_the_last_moment() {
    for it_tells in [true, false] {
        let mut play = Play::new();
        let order = play.order("hall", level(99));
        let (id, ..) = play.next();
        play.result(id, &json!({"result": {"status": 254}}));
        let start = play.now;
        let mut words = Vec::new();
        while !words.contains(&came(order, Came::Done)) {
            let passed = u64::try_from((play.now - start).as_millis()).unwrap();
            assert!(passed < 8000);
            if it_tells && passed == 7000 {
                play.updated(HALL, &json!(99));
                assert!(
                    play.lights.ready(play.now, true),
                    "it says that it is there"
                );
            }
            if let Some((id, _)) = play.sent() {
                let value = (passed * 99 / 7000).min(99);
                play.result(id, &json!({"value": value}));
            }
            words.extend(play.words());
            play.pass(50);
        }
    }
}

#[test]
fn what_a_light_doesnt_say_isnt_done() {
    // It stays where it is.
    let mut play = Play::new();
    let order = play.order("hall", level(60));
    let (id, ..) = play.next();
    play.result(id, &json!({"result": {"status": 255}}));
    while !play.words().contains(&came(order, Came::NotConfirmed)) {
        if play.lights.ready(play.now, true) {
            play.answer(&json!(0));
        }
        play.pass(50);
    }
    // It doesn't answer: then nobody knows how it is.
    play.settle(json!(0), json!(true));
    play.words();
    let order = play.order("hall", level(60));
    let (id, ..) = play.next();
    play.updated(HALL, &json!(60));
    play.result(id, &json!({"result": {"status": 255}}));
    let (id, ..) = play.next();
    play.fails(id);
    assert_eq!(
        play.words(),
        [is("hall", None), came(order, Came::NotConfirmed)]
    );
    // It says no, and it can't be reached.
    for (answer, what) in [(Some(2), Came::Refused), (None, Came::NotConfirmed)] {
        play.settle(json!(0), json!(true));
        play.words();
        let order = play.order("plug", State::Off);
        let (id, ..) = play.next();
        match answer {
            Some(status) => play.result(id, &json!({"result": {"status": status}})),
            None => play.fails(id),
        }
        assert!(play.words().contains(&came(order, what)));
    }
}

/// Somebody else uses the light: a tap at the wall, or another program.
#[test]
fn a_change_is_asked_about_at_once() {
    let mut play = Play::new();
    play.updated(HALL, &json!(99));
    assert_eq!(play.words(), [], "the radio program may only assume it");
    assert_eq!(play.answer(&json!(12)), Duration::ZERO);
    assert_eq!(play.words(), [is("hall", Some(level(12)))]);
    // Somebody taps again, a moment later.
    play.answer(&json!(12));
    play.pass(300);
    play.updated(HALL, &json!(99));
    assert_eq!(play.answer(&json!(99)), Duration::ZERO);
    assert_eq!(play.words().last(), Some(&is("hall", Some(level(99)))));
    // A light that never sits still is asked less and less.
    play.settle(json!(99), json!(true));
    let mut asked = 0;
    for step in 0..3000 {
        play.updated(HALL, &json!(step % 90));
        if let Some((id, text)) = play.sent() {
            asked += u32::from(text["nodeId"] == HALL);
            let value = if text["nodeId"] == HALL {
                json!(step % 90)
            } else {
                json!(true)
            };
            play.result(id, &json!({"value": value}));
        }
        play.pass(200);
    }
    assert!((60..75).contains(&asked), "{asked} in ten minutes");
}

/// Whoever isn't there holds up the others.
#[test]
fn a_dead_light_is_left_alone() {
    let mut play = Play::new();
    play.settle(json!(0), json!(true));
    let order = play.order("hall", State::Off);
    let (id, ..) = play.next();
    play.fails(id);
    play.event(json!({"source": "node", "event": "dead", "nodeId": HALL}));
    assert!(play.words().contains(&came(order, Came::NotConfirmed)));
    let pauses = [10, 600, 600].map(Duration::from_secs);
    for pause in pauses {
        let since = play.now;
        loop {
            let (id, text, _) = play.next();
            if text["nodeId"] == HALL {
                play.fails(id);
                break;
            }
            play.updated(PLUG, &json!(true));
            play.result(id, &json!({"value": true}));
        }
        assert_eq!(play.now - since, pause);
    }
    // It is back, and has its peace for a minute all the same.
    play.event(json!({"source": "node", "event": "alive", "nodeId": HALL}));
    assert_eq!(play.answer(&json!(0)), A_MINUTE);
    play.event(json!({"source": "node", "event": "alive", "nodeId": HALL}));
    assert_eq!(play.answer(&json!(0)), Duration::ZERO);
}

/// It doesn't answer, and there is always a reason to ask it. The radio can do one thing at a time, so a lock
/// would have to wait.
#[test]
fn a_light_that_isnt_there_leaves_the_radio_free() {
    for (reason, takes) in [
        ("our service asks", 3200),
        ("it says something new", 3200),
        ("it is dead, and then alive", 3200),
        // So long that the radio is stuck.
        ("our service asks", 16_000),
        ("it says something new", 16_000),
    ] {
        let mut play = Play::new();
        play.ask("hall");
        let (mut ends, mut pauses) = (None, Vec::new());
        let mut open: Option<(u64, Instant)> = None;
        for step in 0..6000 {
            play.pass(100);
            match reason {
                _ if step % 10 != 0 => {}
                "our service asks" => play.ask("hall"),
                "it says something new" => play.updated(HALL, &json!(1 + step / 10 % 90)),
                _ => play.event(json!({"source": "node", "event": "alive", "nodeId": HALL})),
            }
            if let Some((id, _)) = open.take_if(|(_, until)| *until <= play.now) {
                play.event(json!({"source": "node", "event": "dead", "nodeId": HALL}));
                play.fails(id);
                ends = Some(play.now);
            }
            match play.sent() {
                Some((id, text)) if text["nodeId"] == HALL => {
                    open = Some((id, play.now + Duration::from_millis(takes)));
                    pauses.extend(ends.map(|ends| (play.now - ends).as_secs()));
                }
                Some((id, _)) => {
                    play.updated(PLUG, &json!(true));
                    play.result(id, &json!({"value": true}));
                }
                None => {}
            }
        }
        let (first, others) = pauses.split_first().unwrap();
        assert_eq!(*first, 10, "{reason}");
        assert!(others.iter().all(|it| *it >= 60), "{reason}: {others:?}");
    }
}

/// It says at once where it goes, and is asked while it still is where it was.
#[test]
fn a_light_that_only_begins_to_change_is_asked_again() {
    let lights = [
        ("hall", HALL, json!(0), json!(99)),
        ("plug", PLUG, json!(true), json!(false)),
        ("plug", PLUG, json!(false), json!(true)),
    ];
    for (name, node, old, new) in lights {
        // The word during a question, and the radio program's own word about an answer after that.
        for (during, after) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut play = Play::new();
            let others = if node == HALL { json!(true) } else { json!(0) };
            play.updated(node, &old);
            match node {
                HALL => play.settle(old.clone(), others),
                _ => play.settle(others, old.clone()),
            }
            if during {
                play.ask(name);
            } else {
                play.updated(node, &new);
            }
            let (begins, mut asked) = (play.now, 0);
            while play.now - begins < Duration::from_secs(500) {
                if let Some((id, text)) = play.sent() {
                    assert_eq!(text["nodeId"], node);
                    asked += 1;
                    if during && asked == 1 {
                        play.updated(node, &new);
                    }
                    let begun = play.now - begins > Duration::from_secs(1);
                    let is = if begun { &new } else { &old };
                    if !after {
                        play.updated(node, is);
                    }
                    play.result(id, &json!({"value": is}));
                    if after {
                        play.updated(node, is);
                    }
                }
                play.pass(50);
                if play.now - begins == Duration::from_secs(3) {
                    let kind = if node == HALL {
                        Kind::Dimmer
                    } else {
                        Kind::Switch
                    };
                    let new = is(
                        name,
                        state(kind, serde_json::from_value(new.clone()).unwrap()),
                    );
                    assert_eq!(play.words().last(), Some(&new), "{during} {after}");
                }
            }
            assert!(asked < 8, "{asked}");
        }
    }
    // It said so, and never does it. Nobody asks for ever.
    let mut play = Play::new();
    play.updated(HALL, &json!(99));
    let (begins, mut asked) = (play.now, 0);
    while play.now - begins < Duration::from_secs(500) {
        if play.lights.ready(play.now, true) {
            play.answer(&json!(0));
            asked += 1;
        }
        play.pass(50);
    }
    assert_eq!(asked, 7);
}

/// Ten minutes of a plug that goes on and off all the time.
#[test]
fn one_light_leaves_enough_for_orders() {
    let (mut play, mut gate) = (Play::new(), Gate::default());
    for step in 0..12_000 {
        play.pass(50);
        let on = json!(step % 8 < 4);
        play.updated(PLUG, &on);
        play.spare = gate.has_spare(play.now);
        if gate.is_free(play.now)
            && let Some((id, text)) = play.sent()
        {
            takes(&mut gate, play.now);
            let value = if text["nodeId"] == PLUG { on } else { json!(0) };
            play.result(id, &json!({"value": value}));
        }
    }
    play.spare = gate.has_spare(play.now);
    let order = play.order("hall", State::Off);
    let (_, text, waited) = play.next();
    assert_eq!((&text["nodeId"], waited), (&json!(HALL), Duration::ZERO));
    assert!(!play.words().contains(&came(order, Came::NotSent)));
    for _ in 0..30 {
        play.pass(100);
        takes(&mut gate, play.now);
    }
}

/// The stick is away, or something hangs there. An answer from then may be an old one.
#[test]
fn no_answer_counts_until_the_radio_works_again() {
    for stuck in [false, true] {
        let mut play = Play::new();
        let hangs = stuck.then(|| {
            play.order("plug", State::Off);
            play.next().0
        });
        play.ask("hall");
        let (id, ..) = play.next();
        if stuck {
            play.pass(15_100);
        } else {
            play.stick(1);
        }
        assert!(play.words().contains(&is("hall", None)));
        play.updated(HALL, &json!(50));
        play.result(id, &json!({"value": 50}));
        assert_eq!(play.words(), []);
        let order = play.order("hall", State::Off);
        assert_eq!(play.words(), [came(order, Came::NotSent)]);
        assert_eq!(play.sent(), None);
        if let Some(hangs) = hangs {
            play.result(hangs, &json!({"result": {"status": 255}}));
            play.pass(50);
        } else {
            play.stick(0);
        }
        assert_eq!(play.answer(&json!(50)), Duration::ZERO);
        assert!(play.words().contains(&is("hall", Some(level(50)))));
    }
}

#[test]
fn no_old_order_leaves() {
    let mut play = Play::new();
    let set = |play: &mut Play, leave_by| {
        let (light, to) = ("plug".into(), State::Off);
        let order = FromHouse::Set {
            id: 99,
            light,
            to,
            leave_by,
        };
        play.lights.house_said(order, play.now);
    };
    let now = play.lights.clock(play.now);
    // Too late, and later than anybody waits.
    for leave_by in [0, now - 1, now, now + 5001, u64::MAX] {
        set(&mut play, leave_by);
        assert_eq!(play.words(), [came(99, Came::NotSent)], "{leave_by}");
    }
    // While it waits: too late, then our service gone, then the radio program.
    set(&mut play, now + 1000);
    play.pass(1000);
    assert_eq!(play.words(), [came(99, Came::NotSent)]);
    assert_eq!(play.sent(), None);
    set(&mut play, now + 2000);
    play.now += Duration::from_millis(1000);
    assert_eq!(play.sent(), None, "nobody looked in between");
    play.order("plug", State::Off);
    play.lights.house_gone();
    play.lights.house_came();
    assert_eq!(play.sent(), None);
    play.order("plug", State::Off);
    play.lights.radio_gone();
    play.start();
    play.settle(json!(0), json!(true));
    let orders = play.words().into_iter();
    let orders: Vec<_> = (orders)
        .filter(|it| matches!(it, FromLights::Order { .. }))
        .collect();
    assert_eq!(orders, [came(play.orders, Came::NotSent)]);
}

#[test]
fn only_the_newest_order_waits() {
    let mut play = Play::new();
    let first = play.order("hall", level(10));
    let (id, ..) = play.next();
    let second = play.order("hall", level(20));
    let third = play.order("hall", level(30));
    assert_eq!(play.words(), [came(second, Came::Replaced)]);
    // One at a time for each light.
    play.pass(1000);
    assert_eq!(play.sent(), None);
    play.result(id, &json!({"result": {"status": 255}}));
    let (id, text, _) = play.next();
    assert_eq!(text["value"], 30);
    assert_eq!(play.words(), [came(first, Came::Replaced)]);
    play.result(id, &json!({"result": {"status": 255}}));
    play.answer(&json!(30));
    assert!(play.words().contains(&came(third, Came::Done)));
}

/// Our service is broken or in the wrong hands, and a light never sits still. The limit for each second is in
/// the guard.
#[test]
fn little_is_open_at_the_radio() {
    let mut play = Play::new();
    let mut open: Vec<u64> = Vec::new();
    for step in 0..5000_u64 {
        play.pass(20);
        for light in ["hall", "plug"] {
            play.order(light, if step % 2 == 0 { State::Off } else { level(50) });
            play.order(light, State::On);
            play.ask(light);
        }
        play.updated(HALL, &json!(step % 100));
        open.extend(play.sent().map(|(id, _)| id));
        assert!(open.len() <= 2);
        if step % 5 == 0 && !open.is_empty() {
            let id = open.remove(0);
            play.result(id, &json!({"result": {"status": 255}, "value": 0}));
        }
        play.words();
    }
}

/// Whatever our service says, it can't choose a node.
#[test]
fn our_service_only_knows_names() {
    let mut play = Play::new();
    for name in [
        "12",
        "300",
        "5",
        "node 5",
        "harbor-door",
        "",
        "hall\",\"nodeId\":5",
        "HALL",
    ] {
        play.order(name, State::Off);
        play.ask(name);
        play.pass(1000);
        assert_eq!(play.sent(), None, "{name}");
    }
    for more in [
        r#"{"set":{"id":1,"light":"hall","to":"off","leave_by":9,"node":5}}"#,
        r#"{"set":{"id":1,"light":"hall","to":{"level":0},"leave_by":9}}"#,
        r#"{"set":{"id":1,"light":"hall","to":{"level":100},"leave_by":9}}"#,
        r#"{"set":{"id":1,"light":"hall","to":{"code":"0000"},"leave_by":9}}"#,
        r#"{"ask":{"light":"hall","property":"userCode"}}"#,
        r#"{"command":"node.set_value"}"#,
    ] {
        assert!(serde_json::from_str::<FromHouse>(more).is_err(), "{more}");
    }
}

#[test]
fn a_node_that_becomes_something_else_is_nobody() {
    let mut play = Play::new();
    let mut lock = light(HALL, Kind::Dimmer);
    lock["endpoints"][0]["commandClasses"][1]["id"] = json!(0x62);
    let ready = json!({"source": "node", "event": "ready", "nodeId": HALL, "nodeState": lock});
    let added = json!({"source": "controller", "event": "node added", "node": lock});
    let removed =
        json!({"source": "controller", "event": "node removed", "node": {"nodeId": HALL}});
    let asked = json!({"source": "node", "event": "interview started", "nodeId": HALL});
    // Only a value of a lock, which nobody knew of before.
    let value = json!({"source": "node", "event": "value added", "nodeId": HALL,
        "args": {"commandClass": 0x62, "endpoint": 0, "property": "targetMode", "newValue": 255}});
    for event in [ready, added, removed, asked, value] {
        // An order waits, and the answer to a question is on its way.
        let light_again = json!({"source": "node", "event": "ready", "nodeId": HALL, "nodeState": light(HALL, Kind::Dimmer)});
        play.event(light_again);
        play.settle(json!(0), json!(true));
        play.ask("hall");
        let (question, ..) = play.next();
        let order = play.order("hall", State::Off);
        play.words();
        play.event(event);
        assert_eq!(play.words(), [is("hall", None), came(order, Came::NotSent)]);
        play.result(question, &json!({"value": 50}));
        play.updated(HALL, &json!(50));
        assert_eq!(play.words(), []);
        for _ in 0..2000 {
            play.pass(1000);
            if let Some((id, text)) = play.sent() {
                assert_eq!(text["nodeId"], PLUG);
                play.updated(PLUG, &json!(true));
                play.result(id, &json!({"value": true}));
            }
        }
    }
}

#[test]
fn unknown_is_told_at_once() {
    let dead = json!({"source": "node", "event": "dead", "nodeId": HALL});
    let gone = json!({"source": "node", "event": "value removed", "nodeId": HALL,
        "args": {"commandClass": 38, "endpoint": 0, "property": "currentValue"}});
    let stick = json!({"source": "controller", "event": "status changed", "status": 1});
    for event in [dead, gone, stick] {
        let mut play = Play::new();
        play.event(event);
        assert_eq!(play.words().first(), Some(&is("hall", None)));
    }
    // What makes no sense, and what it says when it doesn't know.
    for odd in [json!(null), json!(100), json!(254), json!(true), json!("0")] {
        let mut play = Play::new();
        play.updated(HALL, &odd);
        play.answer(&odd);
        assert_eq!(play.words(), [is("hall", None)], "{odd}");
        play.updated(HALL, &odd);
        assert!(!play.lights.ready(play.now, true), "no end of questions");
    }
    // A switch that doesn't know is answered as "off".
    let mut play = Play::new();
    let own_words = [Some(json!(null)), None, Some(json!(false))];
    // Once more, with somebody at the wall before the answer.
    let all = own_words.iter().flat_map(|it| [(it, false), (it, true)]);
    for (own_word, used) in all {
        play.settle(json!(0), json!(true));
        play.words();
        play.ask("plug");
        let (id, ..) = play.next();
        if used {
            play.updated(PLUG, &json!(true));
        }
        play.result(id, &json!({"value": false}));
        assert_eq!(play.words(), []);
        match own_word {
            Some(word) => play.updated(PLUG, word),
            None => play.pass(1000),
        }
        let off = (own_word.as_ref()).filter(|word| !word.is_null());
        let off = off.map(|_| State::Off);
        assert_eq!(play.words().last(), Some(&is("plug", off)));
    }
}

/// The stick takes everything and answers nothing. Nothing piles up there.
#[test]
fn a_radio_that_is_stuck_is_noticed() {
    let mut play = Play::new();
    play.order("plug", State::Off);
    let (id, ..) = play.next();
    play.ask("hall");
    play.next();
    play.pass(15_000);
    let words = play.words();
    assert!(words.contains(&is("hall", None)) && words.contains(&is("plug", None)));
    play.result(id, &json!({"result": {"status": 255}}));
    play.pass(60_000);
    assert_eq!(play.sent(), None, "the other one is still open");
    play.now += Duration::from_secs(300);
    assert_eq!(play.lights.tick(play.now), Err(Problem::Silent));
}
