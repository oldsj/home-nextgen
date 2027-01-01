//! What a phone is told and what it never is, and what happens when nobody can be reached.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use rules::timed::LocalTime;
use rules::{Bolt, Command, Door, Fan, Kind, Leak, Level, Light, State, Turn};
use tokio::time::{advance, timeout};

use super::*;
use crate::apple::{Absence, HomeHub};
use crate::hub::{Driver, Job, drive};
use crate::pretend::{LeakMove, Pretend};
use crate::{Front, Settings};
use pretend_phone::{Mood, PretendPhone};

#[path = "../../examples/pretend-phone.rs"]
mod pretend_phone;

const HOUSE: &str = r#"
    listen = "127.0.0.1:0"
    devices = [
        { name = "sea-fan", kind = "fan", silent_after_minutes = 60 },
        { name = "sea-door", kind = "door", silent_after_minutes = 60 },
        { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 60, alert_after_minutes = 600, pretend = true },
        { name = "kelp-sink", kind = "leak", silent_after_minutes = 120 },
    ]
    auto_lock = [{ lock = "sea-bolt", delay_minutes = 10 }]
    time_zone = "UTC"
    timed = [{ name = "sea-morning", at = "10:30", turn = "off", devices = ["sea-fan"] }]
    callers = [{ name = "captain", devices = "all", may = ["read", "control", "lock", "unlock"] }]
"#;
const MINUTE: Duration = Duration::from_secs(60);

/// The test plays the drivers, and reads what goes to the phone.
struct House {
    hub: Hub,
    front: Front,
    unread: Arc<Unread>,
    fan: Driver,
    door: Driver,
    bolt: Driver,
    sink: Driver,
    second: u32,
}

impl House {
    fn new() -> Self {
        let (hub, drivers) = Hub::new(Settings::parse(HOUSE).unwrap());
        let [fan, door, bolt, sink] = drivers.try_into().ok().unwrap();
        Self {
            front: hub.front("captain").unwrap(),
            unread: hub.warn(),
            hub,
            fan,
            door,
            bolt,
            sink,
            second: 0,
        }
    }

    /// Lets time pass, from midnight on.
    async fn wait(&mut self, time: Duration) {
        for _ in 0..time.as_secs() {
            advance(Duration::from_secs(1)).await;
            self.second += 1;
            self.hub.tick(LocalTime {
                day: 1,
                second: self.second,
            });
        }
    }

    /// The news since the last time, such as `Water kelp-sink`, and `over` for what ended.
    fn told(&self) -> Vec<String> {
        let news = self.unread.take().into_iter();
        news.map(|News { what, device, over }| {
            let over = if over { " over" } else { "" };
            format!("{what:?} {device}{over}")
        })
        .collect()
    }

    fn all_is_well(&self) {
        let speed = Level::new(40).unwrap();
        let fan = Fan { on: false, speed };
        self.fan.link.report(State::Fan(Some(fan)));
        self.door.link.report(State::Door(Door::Closed));
        self.bolt.link.report(State::Lock(Bolt::Locked));
        self.sink.link.report(State::Leak(Leak::Dry));
    }
}

#[tokio::test(start_paused = true)]
async fn water_is_told_each_time_it_comes() {
    let mut house = House::new();
    house.all_is_well();
    let mut times = 0;
    for state in [Leak::Wet, Leak::Wet, Leak::Dry, Leak::Wet] {
        house.wait(MINUTE).await;
        house.sink.link.report(State::Leak(state));
        times += house.told().len();
    }
    assert_eq!(times, 2);

    // Wet from the first word on, such as after a restart.
    let house = House::new();
    house.sink.link.report(State::Leak(Leak::Wet));
    assert_eq!(house.told(), ["Water kelp-sink"]);

    // It was cut off, and passes on late what it saw.
    let mut house = House::new();
    house.sink.link.report(State::Leak(Leak::Dry));
    house.wait(MINUTE).await;
    let earlier = Instant::now();
    house.wait(MINUTE).await;
    house.sink.link.lost();
    let wet = State::Leak(Leak::Wet);
    house.sink.link.report_at(wet, Some(earlier));
    assert_eq!(house.told(), ["Water kelp-sink"]);
}

#[tokio::test(start_paused = true)]
async fn a_leak_sensor_that_says_nothing_is_told_once() {
    // It never spoke at all.
    let mut house = House::new();
    house.wait(120 * MINUTE).await;
    assert_eq!(house.told(), [""; 0]);
    house.wait(MINUTE).await;
    assert_eq!(house.told(), ["QuietSensor kelp-sink"]);
    house.wait(300 * MINUTE).await;
    assert_eq!(house.told(), [""; 0]);

    // It is back, and then lost. A connection that breaks isn't told at once: it may come back.
    house.sink.link.report(State::Leak(Leak::Dry));
    assert_eq!(house.told(), ["QuietSensor kelp-sink over"]);
    house.wait(MINUTE).await;
    house.sink.link.lost();
    house.wait(119 * MINUTE).await;
    assert_eq!(house.told(), [""; 0]);
    house.wait(MINUTE).await;
    assert_eq!(house.told(), ["QuietSensor kelp-sink"]);
}

#[tokio::test(start_paused = true)]
async fn apple_home_that_stays_away_is_told_once_and_a_restart_isnt() {
    let house = House::new();
    let mut absence = Absence::default();
    // Whether it is there, for how many minutes, and what is told by then.
    for (is_there, minutes, told) in [
        (false, 10, None),
        (true, 1, None),
        (false, 10, None),
        (false, 1, Some("NoAppleHome apple-home")),
        (false, 60, None),
        (true, 1, Some("NoAppleHome apple-home over")),
        (true, 60, None),
        (false, 10, None),
        (false, 1, Some("NoAppleHome apple-home")),
    ] {
        for _ in 0..minutes {
            absence.look(&house.hub, is_there);
            advance(MINUTE).await;
        }
        assert_eq!(house.told(), Vec::from_iter(told));
    }
}

#[tokio::test(start_paused = true)]
async fn a_home_hub_that_stays_away_is_told_once_and_a_visit_isnt_its_return() {
    let house = House::new();
    let mut home_hub = HomeHub::default();
    let (there, away, nobody_can) = (Some(true), Some(false), None);
    // Whether somebody gets in, for how many minutes, and what is told by then.
    for (gets_in, minutes, told) in [
        (away, 30, None),
        (nobody_can, 1, None),
        (away, 30, None),
        (there, 1, None),
        (away, 30, None),
        (away, 1, Some("NoHomeHub home-hub")),
        (away, 300, None),
        // Phones that come by. Another text after each would say when they left.
        (there, 30, None),
        (away, 300, None),
        (nobody_can, 300, None),
        (there, 30, None),
        (there, 1, Some("NoHomeHub home-hub over")),
        (there, 300, None),
        (away, 30, None),
        (away, 1, Some("NoHomeHub home-hub")),
    ] {
        for _ in 0..minutes {
            home_hub.look(&house.hub, gets_in);
            advance(MINUTE).await;
        }
        assert_eq!(house.told(), Vec::from_iter(told));
    }

    // From the start on, and a sleep begins the time again.
    let (house, mut home_hub) = (House::new(), HomeHub::default());
    for minute in 0..=50 {
        if minute == 20 {
            house.hub.sleeps_for(60 * MINUTE);
        }
        home_hub.look(&house.hub, away);
        assert_eq!(house.told(), [""; 0], "{minute}");
        advance(MINUTE).await;
    }
    home_hub.look(&house.hub, away);
    assert_eq!(house.told(), ["NoHomeHub home-hub"]);
}

#[tokio::test(start_paused = true)]
async fn a_jam_and_a_rule_that_gave_up_are_told() {
    let mut house = House::new();
    house.all_is_well();
    house.bolt.link.report(State::Lock(Bolt::Jammed));
    assert_eq!(house.told(), ["Lock sea-bolt"]);
    house.bolt.link.report(State::Lock(Bolt::Locked));
    assert_eq!(house.told(), ["Lock sea-bolt over"]);

    // Auto-lock tries three times, and the lock never answers.
    house.bolt.link.report(State::Lock(Bolt::Unlocked));
    for _ in 0..40 {
        house.wait(MINUTE).await;
        house.door.link.report(State::Door(Door::Closed));
        if let Ok(Job::Bolt(job)) = house.bolt.jobs.try_recv() {
            job.take(&house.bolt.link);
        }
    }
    assert_eq!(house.told(), ["Lock sea-bolt"]);

    // The fan hears the order and stays on.
    house.second = 10 * 3600 + 29 * 60;
    let speed = Level::new(40).unwrap();
    for _ in 0..13 {
        let fan = Fan { on: true, speed };
        house.fan.link.report(State::Fan(Some(fan)));
        house.wait(MINUTE).await;
        while house.fan.jobs.try_recv().is_ok() {}
    }
    assert_eq!(house.told(), ["StillOn sea-fan"]);
}

#[tokio::test(start_paused = true)]
async fn a_door_that_isnt_known_to_be_locked_is_told() {
    // Nobody hears from the door or the bolt at all, and the settings say 600 minutes.
    let mut house = House::new();
    house.sink.link.report(State::Leak(Leak::Dry));
    house.wait(599 * MINUTE).await;
    house.told();
    house.wait(MINUTE).await;
    assert_eq!(house.told(), ["Lock sea-bolt"]);
    // One report isn't enough, but a minute without a doubt is.
    house.all_is_well();
    house.wait(MINUTE - Duration::from_secs(1)).await;
    assert_eq!(house.told(), ["QuietSensor kelp-sink over"]);
    house.wait(Duration::from_secs(1)).await;
    assert_eq!(house.told(), ["Lock sea-bolt over"]);

    // At once, when a person asked for it and the lock says nothing.
    house.bolt.link.report(State::Lock(Bolt::Unlocked));
    let front = house.front.clone();
    let lock = Command::Turn(Turn::Lock);
    let sent = tokio::spawn(async move { front.send("sea-bolt", lock).await });
    house.wait(Duration::from_secs(19)).await;
    assert_eq!(house.told(), [""; 0]);
    house.wait(Duration::from_secs(2)).await;
    assert!(sent.await.unwrap().is_err());
    assert_eq!(house.told(), ["Lock sea-bolt"]);
}

/// The door is open all day. What goes wrong then is told all the same, each time.
#[tokio::test(start_paused = true)]
async fn nothing_that_stands_hides_what_comes_later() {
    let mut house = House::new();
    house.wait(600 * MINUTE).await;
    let told = |house: &House| {
        let mut told = house.told();
        told.retain(|it| it.starts_with("Lock"));
        told
    };
    assert_eq!(told(&house), ["Lock sea-bolt"]);
    house.bolt.link.report(State::Lock(Bolt::Jammed));
    assert_eq!(told(&house), ["Lock sea-bolt"]);
    house.bolt.link.report(State::Lock(Bolt::Jammed));
    house.wait(MINUTE).await;
    assert_eq!(told(&house), [""; 0]);
    // The jam is over, and the rest isn't.
    house.bolt.link.report(State::Lock(Bolt::Unlocked));
    house.door.link.report(State::Door(Door::Open));
    house.door.link.report(State::Door(Door::Closed));
    assert_eq!(told(&house), [""; 0]);
    for _ in 0..2 {
        let front = house.front.clone();
        let lock = Command::Turn(Turn::Lock);
        let sent = tokio::spawn(async move { front.send("sea-bolt", lock).await });
        house.wait(Duration::from_secs(21)).await;
        assert!(sent.await.unwrap().is_err());
        assert_eq!(told(&house), ["Lock sea-bolt"]);
    }
    // Auto-lock tries three times, and gives up.
    for _ in 0..40 {
        house.door.link.report(State::Door(Door::Closed));
        house.bolt.link.report(State::Lock(Bolt::Unlocked));
        house.wait(MINUTE).await;
    }
    assert_eq!(told(&house), ["Lock sea-bolt"]);
    // And then it comes again every 12 hours, until the door is known to be locked.
    house.wait(11 * 60 * MINUTE).await;
    assert_eq!(told(&house), [""; 0]);
    house.wait(60 * MINUTE).await;
    assert_eq!(told(&house), ["Lock sea-bolt"]);
    house.wait(12 * 60 * MINUTE).await;
    assert_eq!(told(&house), ["Lock sea-bolt"]);
    house.all_is_well();
    house.wait(MINUTE).await;
    assert_eq!(told(&house), ["Lock sea-bolt over"]);
    house.wait(MINUTE).await;
    assert_eq!(told(&house), [""; 0]);
}

/// A sensor that is wet and dry all the time, and ends as wet.
fn flood(sink: &crate::hub::Link) {
    for _ in 0..500 {
        sink.report(State::Leak(Leak::Dry));
        sink.report(State::Leak(Leak::Wet));
    }
}

#[tokio::test(start_paused = true)]
async fn whatever_one_device_does_the_others_are_told() {
    let mut house = House::new();
    house.all_is_well();
    // Nobody reads yet, as during a call to the message service.
    flood(&house.sink.link);
    house.bolt.link.report(State::Lock(Bolt::Jammed));
    flood(&house.sink.link);
    // The rule gives up on the fan.
    house.second = 10 * 3600 + 29 * 60;
    let speed = Level::new(40).unwrap();
    for _ in 0..13 {
        let fan = Fan { on: true, speed };
        house.fan.link.report(State::Fan(Some(fan)));
        house.wait(MINUTE).await;
        flood(&house.sink.link);
        while house.fan.jobs.try_recv().is_ok() {}
    }
    // Once each, the most urgent first.
    let all = ["Water kelp-sink", "Lock sea-bolt", "StillOn sea-fan"];
    assert_eq!(house.told(), all);

    // How it ends is what counts.
    let (jammed, locked) = (State::Lock(Bolt::Jammed), State::Lock(Bolt::Locked));
    for (other, last, told) in [
        (jammed, locked, "Lock sea-bolt over"),
        (locked, jammed, "Lock sea-bolt"),
    ] {
        house.bolt.link.report(last);
        house.told();
        for state in [other, last].repeat(500) {
            house.bolt.link.report(state);
        }
        assert_eq!(house.told(), [told]);
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_tells_who_is_home() {
    let mut house = House::new();
    house.all_is_well();
    // Somebody comes home, turns things on, and leaves again.
    for turn in [Turn::Unlock, Turn::Lock] {
        let front = house.front.clone();
        let sent = tokio::spawn(async move { front.send("sea-bolt", Command::Turn(turn)).await });
        house.wait(Duration::from_secs(1)).await;
        let Ok(Job::Bolt(job)) = house.bolt.jobs.try_recv() else {
            panic!("no order");
        };
        assert_eq!(job.take(&house.bolt.link), Some(turn));
        house.wait(Duration::from_secs(1)).await;
        house.bolt.link.report(State::Lock(match turn {
            Turn::Lock => Bolt::Locked,
            Turn::Unlock => Bolt::Unlocked,
        }));
        assert_eq!(sent.await.unwrap(), Ok(()));
        let speed = Level::new(40).unwrap();
        for (door, on) in [(Door::Open, true), (Door::Closed, false)] {
            house.door.link.report(State::Door(door));
            house.fan.link.report(State::Fan(Some(Fan { on, speed })));
            house.wait(MINUTE).await;
        }
    }
    for driver in [&house.fan, &house.door, &house.bolt] {
        driver.link.lost();
    }
    house.wait(MINUTE).await;
    assert_eq!(house.told(), [""; 0]);

    // What does go out about the lock is the same, whatever it is that is wrong.
    let all = [
        What::Water,
        What::Lock,
        What::QuietSensor,
        What::StillOn,
        What::NoAppleHome,
        What::NoHomeHub,
        What::ScreenTime,
        What::Gone(24),
    ];
    let texts = all.map(|it| it.text("sea-bolt"));
    let [_, lock, ..] = &texts;
    assert_eq!(lock, "Sea bolt needs a look.");
    for text in &texts {
        assert!(text.len() < 80, "{text}");
        let text = text.replace("Apple Home", "");
        for word in [
            "lock", "open", "close", "home", "away", "door", "tv", "watch",
        ] {
            assert!(!text.to_lowercase().contains(word), "{text}");
        }
    }
}

/// Devices that nobody heard from yet. The lamp and the plug can be silent for longer than the fan before they are unknown.
const GONE: &str = r#"
    listen = "127.0.0.1:0"
    devices = [
        { name = "sea-fan", kind = "fan", silent_after_minutes = 1 },
        { name = "sea-lamp", kind = "light", silent_after_minutes = 5 },
        { name = "sea-plug", kind = "plug", silent_after_minutes = 5 },
        { name = "sea-door", kind = "door", silent_after_minutes = 1 },
        { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 1, pretend = true },
        { name = "sea-garage", kind = "garage", silent_after_minutes = 1, pretend = true },
        { name = "kelp-sink", kind = "leak", silent_after_minutes = 1 },
    ]
    callers = []
    [warnings]
    send_to = "https://phone.example/tide-cottage"
    key_file = "key"
    still_here_file = "here"
    gone_after_hours = 2
"#;

#[tokio::test(start_paused = true)]
async fn what_is_gone_for_too_long_is_told_once_and_all_together() {
    for hours in ["0", "169"] {
        let wrong = GONE.replace("hours = 2", &format!("hours = {hours}"));
        assert!(Settings::parse(&wrong).is_err());
    }
    let (hub, drivers) = Hub::new(Settings::parse(GONE).unwrap());
    let [fan, lamp, plug, ..] = &drivers[..] else {
        panic!("no devices");
    };
    let unread = hub.warn();
    let level = Level::new(40).unwrap();
    let hear = |driver: &Driver| {
        driver.link.report(match driver.kind {
            Kind::Fan => State::Fan(Some(Fan {
                on: false,
                speed: level,
            })),
            Kind::Light => State::Light(Some(Light {
                on: false,
                brightness: Some(level),
            })),
            _ => State::Plug(Some(false)),
        });
    };
    // What is told by the end of so many minutes, and who speaks in each of them.
    let pass = async |minutes: u32, heard: &[&Driver]| {
        let mut told = Vec::new();
        for _ in 0..minutes {
            heard.iter().for_each(|driver| hear(driver));
            for _ in 0..60 {
                advance(Duration::from_secs(1)).await;
                hub.tick(None);
            }
            let news = unread.take().into_iter();
            let gone = news.filter(|news| matches!(news.what, What::Gone(2)));
            let gone = gone.map(|News { device, over, .. }| (device.to_string(), over));
            told.push(gone.collect::<Vec<_>>());
        }
        told.retain(|told| !told.is_empty());
        told
    };
    let gone = |names: &[&str]| {
        let all = names.iter().map(|name| ((*name).to_owned(), false));
        vec![all.collect::<Vec<_>>()]
    };
    let nothing: [Vec<(String, bool)>; 0] = [];

    // One word from each begins the time again, and so does a sleep.
    assert_eq!(pass(100, &[]).await, nothing);
    assert_eq!(pass(1, &[fan, lamp, plug]).await, nothing);
    assert_eq!(pass(100, &[]).await, nothing);
    hub.sleeps_for(60 * MINUTE);
    assert_eq!(pass(110, &[]).await, nothing);
    // They weren't unknown at the same time, and are one text. Nobody hears of the door, the bolt, the garage
    // door or the leak sensor in this way.
    for driver in [fan, lamp, plug] {
        hear(driver);
    }
    assert_eq!(pass(130, &[]).await, nothing);
    let all = gone(&["sea-fan", "sea-lamp", "sea-plug"]);
    assert_eq!(pass(2, &[]).await, all);
    assert_eq!(pass(600, &[]).await, nothing);

    // It is back, so a text that still waits is over. In the same week there is no other.
    let over = vec![vec![("sea-fan".to_owned(), true)]];
    assert_eq!(pass(1, &[fan]).await, over);
    assert_eq!(pass(600, &[]).await, nothing);
}

#[tokio::test(start_paused = true)]
async fn what_is_gone_is_one_text_after_all_others() {
    let mut queue = Queue::new(PACE);
    let start = Instant::now();
    for device in ["sea-fan", "sea-lamp", "sea-plug"] {
        queue.take(start, news(What::Gone(24), device, false));
    }
    queue.take(start, news(What::Water, "kelp-sink", false));
    let texts = |queue: &Queue| {
        let texts = queue.texts(start).into_iter();
        texts.map(|(_, text, _)| text).collect::<Vec<_>>()
    };
    let water = "Kelp sink: there is water.";
    let three = "Sea fan and 2 others haven't answered for a day.";
    assert_eq!(texts(&queue), [water, three]);
    // One of them is known again before the text went out.
    queue.take(start, news(What::Gone(24), "sea-fan", true));
    let two = "Sea lamp and 1 other haven't answered for a day.";
    assert_eq!(texts(&queue), [water, two]);
    queue.take(start, news(What::Gone(24), "sea-plug", true));
    let one = "Sea lamp hasn't answered for a day.";
    assert_eq!(texts(&queue), [water, one]);
}

fn news(what: What, device: &str, over: bool) -> News {
    let device = device.into();
    News { what, device, over }
}

#[tokio::test(start_paused = true)]
async fn a_text_waits_until_it_is_sent_or_over() {
    let mut queue = Queue::new(PACE);
    let start = Instant::now();
    queue.take(start, news(What::StillOn, "sea-fan", false));
    queue.take(start, news(What::Lock, "sea-bolt", false));
    queue.take(start, news(What::Water, "kelp-sink", false));
    queue.take(start, news(What::Water, "kelp-sink", false));
    let names = |queue: &Queue, now| {
        let due = queue.due(now).into_iter();
        due.map(|(_, device)| device.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&queue, start), ["kelp-sink", "sea-bolt", "sea-fan"]);

    // Somebody looked after the lock before the text could go out.
    queue.take(start, news(What::Lock, "sea-bolt", true));
    assert_eq!(names(&queue, start), ["kelp-sink", "sea-fan"]);

    // The same again soon after isn't lost, only later.
    let water = queue.due(start).remove(0);
    queue.sent(start, water.0, &water.1);
    queue.take(start + MINUTE, news(What::Water, "kelp-sink", false));
    assert_eq!(names(&queue, start + MINUTE), ["sea-fan"]);
    let later = start + AGAIN_AFTER;
    assert_eq!(names(&queue, later), ["kelp-sink", "sea-fan"]);
    // Another sensor doesn't wait for it.
    queue.take(start + MINUTE, news(What::Water, "kelp-tub", false));
    assert_eq!(names(&queue, start + MINUTE), ["kelp-tub", "sea-fan"]);
}

#[tokio::test(start_paused = true)]
async fn a_broken_way_to_the_phone_is_noticed_even_when_each_warning_ends() {
    let mut queue = Queue::new(PACE);
    let start = Instant::now();
    for minute in 0..15 {
        let now = start + minute * MINUTE;
        queue.take(now, news(What::Lock, "sea-bolt", false));
        queue.failed(now);
        queue.take(now, news(What::Lock, "sea-bolt", true));
        assert!(!queue.is_stuck(now), "{minute}");
    }
    let later = start + PACE.stuck_after;
    queue.failed(later);
    assert!(queue.is_stuck(later));
    // Nothing was tried for a while, so nobody knows whether it still is.
    assert!(!queue.is_stuck(later + PACE.stuck_after));
    queue.failed(later);
    queue.sent(later, What::Lock, &"sea-bolt".into());
    assert!(!queue.is_stuck(later));

    // One is always refused, and others get through.
    queue.take(later, news(What::Water, "kelp-sink", false));
    let much_later = later + PACE.stuck_after;
    queue.sent(much_later - MINUTE, What::StillOn, &"sea-fan".into());
    assert!(!queue.is_stuck(much_later - MINUTE));
    assert!(queue.is_stuck(much_later));
}

const KEY: &str = "made-up-key";
const FAST: Pace = Pace {
    still_here: Duration::from_millis(100),
    try_again: Duration::from_millis(50),
    answer_within: Duration::from_millis(500),
    stuck_after: Duration::from_millis(300),
};

fn secret(text: &str) -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!("house-warnings-{}-{count}", std::process::id());
    let file = std::env::temp_dir().join(name);
    fs::write(&file, format!("{text}\n")).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    file
}

/// A house whose warnings go to this phone.
fn start(phone: &PretendPhone, key: &str) -> (House, tokio::task::JoinHandle<()>) {
    let house = House::new();
    let settings = settings::Warnings {
        send_to: Address::parse(&format!("http://{}/tide-cottage", phone.address)).unwrap(),
        key_file: secret(key),
        still_here_file: secret(&format!("http://{}/still-here", phone.address)),
    };
    let ready = Phone::open_at(&settings, FAST).unwrap();
    fs::remove_file(settings.key_file).unwrap();
    fs::remove_file(settings.still_here_file).unwrap();
    let unread = Arc::clone(&house.unread);
    let running = tokio::spawn(run(ready, unread, house.hub.clone(), FAST));
    (house, running)
}

const NOON: LocalTime = LocalTime {
    day: 1,
    second: 12 * 3600,
};

async fn soon<T>(what: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(5), what).await.unwrap()
}

#[tokio::test]
async fn a_text_arrives_once_and_even_after_trouble() {
    let phone = PretendPhone::start(0, KEY).await;
    let (house, _running) = start(&phone, KEY);
    house.all_is_well();
    house.sink.link.report(State::Leak(Leak::Wet));
    let heard = soon(phone.until(|heard| !heard.texts.is_empty())).await;
    assert_eq!(heard.texts, ["5 Kelp sink: there is water."]);

    phone.mood(Mood::Busy);
    house.bolt.link.report(State::Lock(Bolt::Jammed));
    for mood in [Mood::Busy, Mood::Refuses, Mood::Moved, Mood::Stuck] {
        phone.mood(mood);
        let before = phone.heard();
        if mood == Mood::Stuck {
            tokio::time::sleep(FAST.answer_within * 2).await;
        } else {
            soon(phone.until(|heard| heard.turned_away >= before.turned_away + 2)).await;
        }
        assert_eq!(phone.heard().texts.len(), 1, "{mood:?}");
    }
    phone.mood(Mood::Fine);
    let heard = soon(phone.until(|heard| heard.texts.len() > 1)).await;
    assert_eq!(heard.texts[1..], ["4 Sea bolt needs a look."]);
    tokio::time::sleep(FAST.try_again * 4).await;
    assert_eq!(phone.heard().texts.len(), 2);
}

#[tokio::test]
async fn texts_and_still_here_go_out_during_a_flood() {
    let phone = PretendPhone::start(0, KEY).await;
    let (house, _running) = start(&phone, KEY);
    house.all_is_well();
    let sink = house.sink.link.clone();
    let flooding = tokio::spawn(async move {
        loop {
            flood(&sink);
            tokio::task::yield_now().await;
        }
    });
    soon(phone.until(|heard| !heard.texts.is_empty())).await;
    house.bolt.link.report(State::Lock(Bolt::Jammed));
    soon(phone.until(|heard| heard.texts.len() > 1)).await;
    house.hub.tick(NOON);
    let before = phone.heard().still_here;
    soon(phone.until(|heard| heard.still_here > before)).await;
    flooding.abort();
    let texts = ["5 Kelp sink: there is water.", "4 Sea bolt needs a look."];
    assert_eq!(phone.heard().texts, texts);
}

#[tokio::test]
async fn the_watcher_hears_nothing_when_the_rules_stand_still() {
    let phone = PretendPhone::start(0, KEY).await;
    let (house, _running) = start(&phone, KEY);
    // It never ticked.
    tokio::time::sleep(FAST.still_here * 3).await;
    assert_eq!(phone.heard().still_here, 0);
    house.hub.tick(NOON);
    soon(phone.until(|heard| heard.still_here >= 2)).await;

    // Nor while no text gets through.
    phone.mood(Mood::Refuses);
    house.sink.link.report(State::Leak(Leak::Wet));
    tokio::time::sleep(FAST.stuck_after * 2).await;
    let before = phone.heard();
    tokio::time::sleep(FAST.still_here * 3).await;
    assert_eq!(phone.heard().still_here, before.still_here);
    phone.mood(Mood::Fine);
    soon(phone.until(|heard| heard.still_here > before.still_here)).await;

    // Nor right after a start, or one that starts again and again would sound healthy.
    let phone = PretendPhone::start(0, KEY).await;
    let before = Instant::now();
    let (house, _running) = start(&phone, KEY);
    house.hub.tick(NOON);
    soon(phone.until(|heard| heard.still_here > 0)).await;
    assert!(before.elapsed() >= FAST.still_here);
}

/// The whole way, as the service itself starts it.
#[tokio::test]
async fn a_house_with_warnings_in_its_settings_sends_them() {
    let phone = PretendPhone::start(0, KEY).await;
    let address = phone.address;
    let (key, still_here) = (secret(KEY), secret(&format!("http://{address}/still-here")));
    let settings = format!(
        r#"{HOUSE}
        callers = [{{ name = "tester", devices = "all", may = ["read", "pretend"] }}]
        [warnings]
        send_to = "http://{address}/tide-cottage"
        key_file = {key:?}
        still_here_file = {still_here:?}
        "#
    );
    let callers = HOUSE.lines().find(|line| line.contains("callers")).unwrap();
    let settings = settings.replacen(callers, "", 1);
    let hub = Hub::start(Settings::parse(&settings).unwrap()).unwrap();
    let wet = Pretend::Leak(LeakMove::Wet);
    hub.front("tester")
        .unwrap()
        .pretend("kelp-sink", wet)
        .unwrap();
    let heard = soon(phone.until(|heard| !heard.texts.is_empty())).await;
    assert_eq!(heard.texts, ["5 Kelp sink: there is water."]);
    for file in [key, still_here] {
        fs::remove_file(file).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn it_is_not_well_when_a_text_is_stuck_or_the_rules_are_or_a_driver_broke() {
    let mut house = House::new();
    let mut queue = Queue::new(PACE);
    let why = |house: &House, queue: &Queue| not_well(&house.hub, queue).map(|it| it.to_string());
    assert!(why(&house, &queue).unwrap().contains("rules"));
    house.wait(MINUTE).await;
    assert_eq!(why(&house, &queue), None);
    queue.failed(Instant::now());
    house.wait(PACE.stuck_after - MINUTE).await;
    queue.failed(Instant::now());
    assert_eq!(why(&house, &queue), None);
    house.wait(MINUTE).await;
    assert!(why(&house, &queue).unwrap().contains("delivered"));
    queue.sent(Instant::now(), What::StillOn, &"sea-fan".into());
    assert_eq!(why(&house, &queue), None);
    advance(Duration::from_secs(11)).await;
    assert!(why(&house, &queue).unwrap().contains("rules"));
    house.wait(MINUTE).await;
    assert_eq!(why(&house, &queue), None);
    drive(vec![house.fan.link.clone()], async {}).await;
    assert!(why(&house, &queue).unwrap().contains("driver"));
}

#[test]
fn a_file_that_others_may_read_is_refused_and_no_error_quotes_it() {
    let address = secret("https://watcher.example/pearl-7");
    let open = |key: &PathBuf, still_here: &PathBuf| {
        let settings = settings::Warnings {
            send_to: Address::parse("https://phone.example/tide-cottage").unwrap(),
            key_file: key.clone(),
            still_here_file: still_here.clone(),
        };
        Phone::open(&settings).err().map(|error| error.to_string())
    };
    let good = secret(KEY);
    assert_eq!(open(&good, &address), None);
    let two = secret("pearl-7 pearl-8");
    let plain = secret("http://watcher.example/pearl-7");
    let public = secret(KEY);
    fs::set_permissions(&public, Permissions::from_mode(0o644)).unwrap();
    let missing = std::env::temp_dir().join("house-warnings-nothing-here");
    for (key, still_here) in [
        (&two, &address),
        (&public, &address),
        (&missing, &address),
        (&good, &plain),
        (&good, &good),
    ] {
        let error = open(key, still_here).unwrap();
        assert!(!error.contains("pearl") && !error.contains(KEY), "{error}");
    }
    for file in [address, good, two, plain, public] {
        fs::remove_file(file).unwrap();
    }
}
