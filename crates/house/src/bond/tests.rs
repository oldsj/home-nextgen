//! The driver against the pretend Bond in `examples/`, over this computer's own network.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use rules::Command;
use rules::timed::LocalTime;
use tokio::net::UdpSocket;
use tokio::time::timeout;

use super::*;
use crate::{Front, Hub, Settings, radio};
use pretend_bond::{Mood, PretendBond};

#[path = "../../examples/pretend-bond.rs"]
mod pretend_bond;

const TOKEN: &str = "made-up-token";
/// It never asks by itself in the time a test takes.
const ONLY_PUSH: Pace = Pace {
    look_every: Duration::from_secs(60),
    try_again: Duration::from_millis(50),
    answer_within: Duration::from_secs(5),
};
const NO_PUSH_NEEDED: Pace = Pace {
    look_every: Duration::from_millis(50),
    answer_within: Duration::from_millis(300),
    ..ONLY_PUSH
};

fn token_file(token: &str) -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!("house-bond-{}-{count}", std::process::id());
    let file = std::env::temp_dir().join(name);
    fs::write(&file, token).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    file
}

struct House {
    bond: PretendBond,
    hub: Hub,
    front: Front,
}

impl House {
    async fn new(pace: Pace, token: &str, dimmable: bool) -> Self {
        let bond = PretendBond::start(0, "0123abcd", TOKEN).await;
        let file = token_file(token);
        let settings = format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [
                {{ name = "sea-fan", kind = "fan" }},
                {{ name = "sea-lamp", kind = "light", dimmable = {dimmable} }},
            ]
            time_zone = "UTC"
            timed = [{{ name = "sea-morning", at = "10:30", turn = "off", devices = ["sea-fan"] }}]
            callers = [{{ name = "captain", devices = "all", may = ["read", "control"] }}]
            [[bonds]]
            name = "sea-bond"
            address = "{}"
            device = "123ABCD"
            token_file = "{}"
            fan = "sea-fan"
            light = "sea-lamp"
            "#,
            bond.address,
            file.display(),
        );
        let hub = Hub::start_at(Settings::parse(&settings).unwrap(), pace, radio::PACE).unwrap();
        fs::remove_file(file).unwrap();
        let front = hub.front("captain").unwrap();
        Self { bond, hub, front }
    }

    /// Connected, and the Bond knows where to push.
    async fn ready(pace: Pace) -> Self {
        let house = Self::new(pace, TOKEN, true).await;
        house.fan_is(Some((false, 50))).await;
        until(|| !house.bond.listeners().is_empty()).await;
        house
    }

    fn state(&self, name: &str) -> State {
        self.front.device(name).unwrap().state
    }

    async fn fan_is(&self, wanted: Option<(bool, u8)>) {
        let wanted = State::Fan(wanted.map(|(on, speed)| Fan {
            on,
            speed: Level::new(speed).unwrap(),
        }));
        until(|| self.state("sea-fan") == wanted).await;
    }

    async fn fan(&self, on: Option<bool>, speed: Option<u8>) -> Result<(), SendError> {
        let speed = speed.and_then(Level::new);
        let command = Command::Set(Setting::Fan { on, speed });
        self.front.send("sea-fan", command).await
    }

    async fn light(&self, on: Option<bool>, brightness: Option<u8>) -> Result<(), SendError> {
        let brightness = brightness.and_then(Level::new);
        let command = Command::Set(Setting::Light { on, brightness });
        self.front.send("sea-lamp", command).await
    }
}

#[track_caller]
fn until(mut true_now: impl FnMut() -> bool) -> impl Future<Output = ()> {
    let place = std::panic::Location::caller();
    async move {
        let waiting = async {
            while !true_now() {
                sleep(Duration::from_millis(5)).await;
            }
        };
        let done = timeout(Duration::from_secs(5), waiting).await;
        assert!(done.is_ok(), "it never came: {place}");
    }
}

#[test]
fn a_speed_survives_the_way_to_apple_home_and_back() {
    for max in 1..=100 {
        for speed in 1..=max {
            assert_eq!(to_speed(to_level(speed, max).unwrap(), max), speed);
        }
        assert_eq!(to_level(0, max), None);
        assert_eq!(to_level(max + 1, max), None);
        assert_eq!(to_speed(Level::new(1).unwrap(), max), 1);
        assert_eq!(to_speed(Level::new(100).unwrap(), max), max);
    }
}

#[tokio::test]
async fn a_fan_does_what_it_is_told_and_shows_what_the_remote_did() {
    let house = House::ready(ONLY_PUSH).await;
    assert_eq!(house.fan(Some(true), Some(40)).await, Ok(()));
    // Its own number, not the 50 that this speed is.
    house.fan_is(Some((true, 40))).await;
    house.bond.change("speed", 5);
    house.fan_is(Some((true, 83))).await;
    assert_eq!(house.fan(Some(false), None).await, Ok(()));

    // A speed for a fan that is off doesn't turn it on, and isn't forgotten.
    assert_eq!(house.fan(None, Some(20)).await, Ok(()));
    house.fan_is(Some((false, 20))).await;
    assert_eq!(house.bond.orders(), ["SetSpeed 3", "TurnOff"]);
    assert_eq!(house.fan(Some(true), None).await, Ok(()));
    house.fan_is(Some((true, 20))).await;
    assert_eq!(house.bond.orders()[2..], ["SetSpeed 2"]);
}

#[tokio::test]
async fn a_light_shows_a_brightness_only_if_it_can_dim() {
    for dimmable in [true, false] {
        let house = House::new(ONLY_PUSH, TOKEN, dimmable).await;
        house.fan_is(Some((false, 50))).await;
        let light = |on, brightness: u8| {
            let brightness = Level::new(brightness).filter(|_| dimmable);
            State::Light(Some(Light { on, brightness }))
        };
        assert_eq!(house.state("sea-lamp"), light(false, 80));
        let sent = house.light(Some(true), Some(30)).await;
        if dimmable {
            assert_eq!(sent, Ok(()));
            assert_eq!(house.bond.orders(), ["SetBrightness 30", "TurnLightOn"]);
            assert_eq!(house.state("sea-lamp"), light(true, 30));
        } else {
            assert_eq!(sent, Err(SendError::WrongKind));
            assert_eq!(house.light(Some(true), None).await, Ok(()));
            assert_eq!(house.bond.orders(), ["TurnLightOn"]);
            assert_eq!(house.state("sea-lamp"), light(true, 80));
        }
        assert_eq!(house.light(Some(false), None).await, Ok(()));
        assert!(matches!(house.state("sea-lamp"), State::Light(Some(light)) if !light.on));
    }
}

#[tokio::test]
async fn a_light_at_brightness_0_is_known() {
    let house = House::ready(ONLY_PUSH).await;
    let light = |on| {
        let brightness = Level::new(1);
        State::Light(Some(Light { on, brightness }))
    };
    house.bond.change("brightness", 0);
    until(|| house.state("sea-lamp") == light(false)).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    assert_eq!(house.state("sea-lamp"), light(true));
    assert_eq!(house.bond.orders(), ["TurnLightOn"]);
}

#[tokio::test]
async fn nothing_is_known_while_a_bond_is_gone_silent_or_odd() {
    let house = House::ready(NO_PUSH_NEEDED).await;
    for mood in [Mood::Gone, Mood::Stuck, Mood::Refuses, Mood::Nonsense] {
        house.bond.mood(mood);
        house.fan_is(None).await;
        until(|| house.state("sea-lamp").is_unknown()).await;
        if mood == Mood::Gone {
            let sent = house.fan(Some(true), None).await;
            assert_eq!(sent, Err(SendError::Offline));
        }
        if mood == Mood::Refuses {
            let sent = house.fan(Some(true), None).await;
            assert_eq!(sent, Err(SendError::Failed));
        }
        house.bond.mood(Mood::Fine);
        house.fan_is(Some((false, 50))).await;
    }
    // No order was kept for later.
    assert!(house.bond.orders().is_empty());
}

#[tokio::test]
async fn a_change_is_found_when_its_push_got_lost() {
    let house = House::ready(NO_PUSH_NEEDED).await;
    house.bond.change_quietly("power", 1);
    house.fan_is(Some((true, 50))).await;
}

#[tokio::test]
async fn a_token_works_with_and_without_a_line_end() {
    for token in [TOKEN.to_owned(), format!("{TOKEN}\n")] {
        let house = House::new(ONLY_PUSH, &token, true).await;
        house.fan_is(Some((false, 50))).await;
    }
}

#[tokio::test]
async fn a_wrong_token_opens_nothing() {
    let house = House::new(ONLY_PUSH, "some-other-token", true).await;
    assert_eq!(house.fan(Some(true), None).await, Err(SendError::Failed));
    assert!(house.state("sea-fan").is_unknown());
    assert!(house.bond.orders().is_empty());
}

#[tokio::test]
async fn an_old_answer_never_replaces_a_newer_one() {
    let house = House::ready(ONLY_PUSH).await;
    // The answer that says speed 1 is held back, and meanwhile it changes again.
    let looks = house.bond.looks();
    house.bond.mood(Mood::Stuck);
    house.bond.change("power", 1);
    until(|| house.bond.looks() > looks).await;
    house.bond.change("speed", 6);
    sleep(Duration::from_millis(20)).await;
    house.bond.mood(Mood::Fine);
    house.fan_is(Some((true, 100))).await;

    // The same, and then somebody turns it off here.
    let looks = house.bond.looks();
    house.bond.mood(Mood::Stuck);
    house.bond.change("speed", 1);
    until(|| house.bond.looks() > looks).await;
    let free = async {
        until(|| !house.bond.orders().is_empty()).await;
        house.bond.mood(Mood::Fine);
    };
    let (sent, ()) = tokio::join!(house.fan(Some(false), None), free);
    assert_eq!(sent, Ok(()));
    let mut changes = house.front.changes();
    while let Ok(device) = timeout(Duration::from_millis(400), changes.next()).await {
        assert!(!matches!(device.state, State::Fan(Some(fan)) if fan.on));
    }
}

#[tokio::test]
async fn an_order_that_may_have_arrived_is_not_sent_again() {
    let house = House::ready(ONLY_PUSH).await;
    house.bond.mood(Mood::HangsUp);
    let sent = house.fan(Some(true), None).await;
    assert_eq!(sent, Err(SendError::NotConfirmed));
    // Whoever asked and everybody else know at once that nothing is certain now.
    assert!(house.state("sea-fan").is_unknown());
    house.bond.mood(Mood::Fine);
    // It did arrive, and that comes out.
    house.fan_is(Some((true, 50))).await;
    assert_eq!(house.bond.orders(), ["TurnOn"]);
}

#[tokio::test]
async fn a_refused_level_is_forgotten() {
    let house = House::ready(NO_PUSH_NEEDED).await;
    house.bond.mood(Mood::Refuses);
    for sent in [
        house.fan(Some(true), Some(100)).await,
        house.light(Some(true), Some(10)).await,
    ] {
        assert_eq!(sent, Err(SendError::Failed));
    }
    house.bond.mood(Mood::Fine);
    house.fan_is(Some((false, 50))).await;
    assert_eq!(house.fan(Some(true), None).await, Ok(()));
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    assert_eq!(house.bond.orders(), ["TurnOn", "TurnLightOn"]);
}

#[tokio::test]
async fn a_brightness_that_never_came_isnt_done() {
    let house = House::ready(ONLY_PUSH).await;
    house.bond.mood(Mood::NoDim);
    let sent = house.light(Some(true), Some(30)).await;
    assert_eq!(sent, Err(SendError::NotConfirmed));
    let brightness = Level::new(80);
    let real = Light {
        on: true,
        brightness,
    };
    assert_eq!(house.state("sea-lamp"), State::Light(Some(real)));
}

#[tokio::test]
async fn an_order_that_waits_for_the_bond_too_long_never_leaves() {
    let house = House::ready(ONLY_PUSH).await;
    house.bond.change("power", 1);
    house.fan_is(Some((true, 50))).await;
    // Before a speed alone it asks whether the fan is on, and gets no answer for a while.
    house.bond.mood(Mood::Stuck);
    let (sent, ()) = tokio::join!(house.fan(None, Some(100)), async {
        sleep(Duration::from_millis(4100)).await;
        house.bond.mood(Mood::Fine);
    });
    assert_eq!(sent, Err(SendError::Offline));
    assert!(house.bond.orders().is_empty());
}

#[tokio::test]
async fn a_light_never_comes_on_late() {
    let house = House::ready(ONLY_PUSH).await;
    // The brightness arrives, and its answer takes too long.
    house.bond.mood(Mood::Stuck);
    let (sent, ()) = tokio::join!(house.light(Some(true), Some(30)), async {
        sleep(Duration::from_millis(4100)).await;
        house.bond.mood(Mood::Fine);
    });
    assert_eq!(sent, Err(SendError::NotConfirmed));
    assert_eq!(house.bond.orders(), ["SetBrightness 30"]);
}

#[tokio::test]
async fn something_that_is_no_fan_gets_no_order() {
    let house = House::ready(NO_PUSH_NEEDED).await;
    // The next time it is there, it is something else.
    house.bond.mood(Mood::Gone);
    house.fan_is(None).await;
    house.bond.mood(Mood::NoFan);
    until(|| !house.state("sea-lamp").is_unknown()).await;
    for (on, speed) in [(true, None), (true, Some(50)), (false, None)] {
        assert_eq!(house.fan(Some(on), speed).await, Err(SendError::Failed));
    }
    assert!(house.bond.orders().is_empty());
}

#[tokio::test]
async fn a_push_counts_only_from_the_bond_and_about_this_device() {
    let house = House::ready(ONLY_PUSH).await;
    // Pushes from the start may still be on their way.
    sleep(Duration::from_millis(300)).await;
    let looks = house.bond.looks();
    let packet = house.bond.packet();
    let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for listener in house.bond.listeners() {
        let sent = stranger.send_to(packet.as_bytes(), listener).await;
        sent.unwrap();
    }
    for odd in [&*packet.replace("0123abcd", "0123abce"), "{", "\n"] {
        house.bond.send(odd);
    }
    sleep(Duration::from_millis(400)).await;
    assert_eq!(house.bond.looks(), looks);
    // The same packet from the Bond itself does count.
    house.bond.send(&packet);
    until(|| house.bond.looks() > looks).await;
}

#[tokio::test]
async fn a_rule_at_a_set_time_turns_off_a_bond_fan() {
    let house = House::ready(ONLY_PUSH).await;
    house.bond.change("power", 1);
    house.fan_is(Some((true, 50))).await;
    let second = 10 * 3600 + 30 * 60;
    house.hub.tick(LocalTime { day: 1, second });
    house.fan_is(Some((false, 50))).await;
    assert_eq!(house.bond.orders(), ["TurnOff"]);
}
