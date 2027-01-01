//! The driver against the pretend broker and the pretend Zigbee2MQTT in `examples/`, over this
//! computer's own network.

use std::fs::{self, Permissions};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use rules::{Command, Door, Level, Light, Setting};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::*;
use crate::warnings::What;
use crate::{Front, Hub, Settings, bond};
use pretend_radio::{Mood, PretendRadio, Way};

#[path = "../../examples/pretend-radio.rs"]
mod pretend_radio;

const FAST: Pace = Pace {
    look_every: Duration::from_millis(400),
    first_look: Duration::from_millis(50),
    ask_again: Duration::from_millis(100),
    confirm_within: Duration::from_millis(2500),
    try_again: Duration::from_millis(50),
    answer_within: Duration::from_secs(4),
};

struct House {
    radio: PretendRadio,
    hub: Hub,
    front: Front,
}

impl House {
    async fn new() -> Self {
        let radio = PretendRadio::start(0, "sea", "made-up").await;
        radio.add("sea lamp", json!({ "state": "OFF", "brightness": 127 }));
        radio.add("sea plug", json!({ "state": "OFF" }));
        radio.add("sea-window", json!({ "contact": true }));
        radio.add("sea-sink", json!({ "water_leak": false }));
        Self::with(radio)
    }

    fn with(radio: PretendRadio) -> Self {
        let devices = r#"
            { name = "sea-lamp", kind = "light", dimmable = true, zigbee = "sea lamp" },
            { name = "sea-plug", kind = "plug", zigbee = "sea plug" },
            { name = "sea-window", kind = "door", silent_after_minutes = 5, zigbee = "sea-window" },
            { name = "sea-sink", kind = "leak", silent_after_minutes = 60, zigbee = "sea-sink" },
        "#;
        Self::start(radio, devices, "")
    }

    /// Everything on Z-Wave, except for the plug. Nobody has heard anything yet.
    async fn on_z_wave() -> Self {
        let radio = PretendRadio::start(0, "sea", "made-up").await;
        radio.add("sea plug", json!({ "state": "OFF" }));
        radio.add_wave("sea lamp/level", json!(0));
        radio.add_wave("sea-wall/on", json!(false));
        radio.add_wave("sea-sink/water", json!(0));
        radio.add_wave("sea-window/open", json!(23));
        let devices = r#"
            { name = "sea-lamp", kind = "light", dimmable = true, zwave = "sea lamp/level" },
            { name = "sea-wall", kind = "light", dimmable = false, zwave = "sea-wall/on" },
            { name = "sea-plug", kind = "plug", zigbee = "sea plug" },
            { name = "sea-sink", kind = "leak", silent_after_minutes = 60, zwave = "sea-sink/water" },
            { name = "sea-window", kind = "door", silent_after_minutes = 5, zwave = "sea-window/open" },
        "#;
        let program = r#"zwave = { prefix = "zwave", name = "sea" }"#;
        let house = Self::start(radio, devices, program);
        until(|| house.radio.topics().len() >= 11).await;
        until(|| house.state("sea-plug") == State::Plug(Some(false))).await;
        house
    }

    fn start(radio: PretendRadio, devices: &str, program: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("house-radio-{}-{count}", std::process::id());
        let file = std::env::temp_dir().join(name);
        fs::write(&file, "made-up\n").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        let settings = format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [{devices}]
            callers = [{{ name = "captain", devices = "all", may = ["read", "control"] }}]
            [mqtt]
            address = "{}"
            user = "sea"
            password_file = "{}"
            zigbee2mqtt = "zigbee2mqtt"
            {program}
            "#,
            radio.address,
            file.display(),
        );
        let settings = Settings::parse(&settings).unwrap();
        let hub = Hub::start_at(settings, bond::PACE, FAST).unwrap();
        fs::remove_file(file).unwrap();
        let front = hub.front("captain").unwrap();
        Self { radio, hub, front }
    }

    /// The light and the plug have answered, and the sensors have said something themselves.
    async fn ready() -> Self {
        let house = Self::new().await;
        house.light_is(false, 50).await;
        until(|| house.state("sea-plug") == State::Plug(Some(false))).await;
        house.radio.say("sea-window", json!({ "contact": true }));
        house.radio.say("sea-sink", json!({ "water_leak": false }));
        until(|| house.state("sea-sink") == State::Leak(Leak::Dry)).await;
        house
    }

    fn state(&self, name: &str) -> State {
        self.front.device(name).unwrap().state
    }

    async fn light_is(&self, on: bool, brightness: u8) {
        let brightness = Level::new(brightness);
        let wanted = State::Light(Some(Light { on, brightness }));
        until(|| self.state("sea-lamp") == wanted).await;
    }

    async fn all_unknown(&self) {
        until(|| self.front.devices().iter().all(|it| it.state.is_unknown())).await;
    }

    async fn light(&self, on: Option<bool>, brightness: Option<u8>) -> Result<(), SendError> {
        let brightness = brightness.and_then(Level::new);
        let setting = Setting::Light { on, brightness };
        self.front.send("sea-lamp", Command::Set(setting)).await
    }

    async fn plug(&self, on: bool) -> Result<(), SendError> {
        let command = Command::Set(Setting::Plug { on });
        self.front.send("sea-plug", command).await
    }

    /// The orders that arrived, without the device.
    fn orders(&self) -> Vec<Value> {
        let orders = self.radio.orders();
        let order = |text: &String| serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
        orders.iter().map(order).collect()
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
        // Messages count whole milliseconds. What is sent in the same one as the last looks older than it.
        sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test]
async fn a_light_does_what_it_is_told_and_keeps_the_number_that_was_asked_for() {
    let house = House::ready().await;
    assert_eq!(house.light(Some(true), Some(40)).await, Ok(()));
    house.light_is(true, 40).await;
    // It rounds, and somebody else changes it.
    house.radio.say("sea lamp", json!({ "brightness": 103 }));
    house.radio.say("sea lamp", json!({ "brightness": 200 }));
    house.light_is(true, 79).await;
    assert_eq!(house.light(Some(false), None).await, Ok(()));
    // A brightness for a light that is off doesn't turn it on, and isn't forgotten.
    assert_eq!(house.light(None, Some(20)).await, Ok(()));
    house.light_is(false, 20).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    house.light_is(true, 20).await;
    // For one that is on, the order says that it mustn't turn it on.
    assert_eq!(house.light(None, Some(100)).await, Ok(()));
    house.light_is(true, 100).await;
    // One question about each is enough when it answers in time.
    let before = house.radio.questions().len();
    assert_eq!(house.light(Some(true), Some(40)).await, Ok(()));
    let mut asked = house.radio.questions().split_off(before);
    // Its regular question is about both, and the plug has one too.
    asked.retain(|it| it.starts_with("sea lamp") && !it.contains(','));
    let once = [r#"sea lamp {"state":""}"#, r#"sea lamp {"brightness":""}"#];
    assert_eq!(asked, once);
    let orders = [
        json!({ "state": "ON", "brightness": 102 }),
        json!({ "state": "OFF" }),
        json!({ "state": "ON", "brightness": 51 }),
        json!({ "state": null, "brightness": 254 }),
        json!({ "state": "ON", "brightness": 102 }),
    ];
    assert_eq!(house.orders(), orders);
}

#[tokio::test]
async fn nothing_but_the_topics_from_the_settings_is_used() {
    let house = House::ready().await;
    assert_eq!(house.plug(true).await, Ok(()));
    let mut topics = house.radio.topics();
    topics.sort();
    topics.dedup();
    let expected = [
        "zigbee2mqtt/bridge/state",
        "zigbee2mqtt/sea lamp",
        "zigbee2mqtt/sea lamp/get",
        "zigbee2mqtt/sea plug",
        "zigbee2mqtt/sea plug/get",
        "zigbee2mqtt/sea plug/set",
        "zigbee2mqtt/sea-sink",
        "zigbee2mqtt/sea-window",
    ];
    assert_eq!(topics, expected);

    let house = House::on_z_wave().await;
    house.radio.poll("sea lamp/level");
    house.light_is(false, 100).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    let mut topics = house.radio.topics();
    topics.retain(|topic| !topic.starts_with("zigbee2mqtt/"));
    topics.sort();
    let expected = [
        "zwave/_CLIENTS/ZWAVE_GATEWAY-sea/status",
        "zwave/driver/status",
        "zwave/sea lamp/level",
        "zwave/sea lamp/level/set",
        "zwave/sea lamp/status",
        "zwave/sea-sink/status",
        "zwave/sea-sink/water",
        "zwave/sea-wall/on",
        "zwave/sea-wall/status",
        "zwave/sea-window/open",
        "zwave/sea-window/status",
    ];
    assert_eq!(topics, expected);
}

#[tokio::test]
async fn a_sensor_counts_only_from_what_it_says_itself() {
    let radio = PretendRadio::start(0, "sea", "made-up").await;
    radio.add("sea-window", json!({ "contact": true }));
    radio.add("sea-sink", json!({ "water_leak": false }));
    // The broker kept both from just before we came.
    radio.say("sea-window", json!({}));
    radio.say("sea-sink", json!({}));
    for name in ["sea-window", "sea-sink"] {
        radio.keep(&format!("zigbee2mqtt/{name}"), &radio.message(name));
    }
    let house = House::with(radio);
    until(|| house.radio.topics().len() >= 5).await;
    // Zigbee2MQTT starts, and sends what it remembers.
    house.radio.there(true);
    house.radio.remember();
    // Nor does it count when it doesn't say when that was.
    let send = |text| house.radio.send("zigbee2mqtt/sea-window", text);
    send(r#"{"contact":true}"#);
    send(r#"{"contact":true,"last_seen":"yesterday"}"#);
    sleep(Duration::from_millis(200)).await;
    house.all_unknown().await;

    house.radio.say("sea-window", json!({ "contact": true }));
    house.radio.say("sea-sink", json!({ "water_leak": false }));
    until(|| house.state("sea-sink") == State::Leak(Leak::Dry)).await;
    assert_eq!(house.state("sea-window"), State::Door(Door::Closed));

    // Zigbee2MQTT was away. It may have missed something, and it doesn't know that.
    house.radio.there(false);
    house.all_unknown().await;
    house.radio.there(true);
    house.radio.remember();
    sleep(Duration::from_millis(200)).await;
    house.all_unknown().await;
    house.radio.say("sea-window", json!({ "contact": false }));
    until(|| house.state("sea-window") == State::Door(Door::Open)).await;
}

#[tokio::test]
async fn water_from_some_time_ago_is_told_and_isnt_the_state() {
    for kept in [true, false] {
        let radio = PretendRadio::start(0, "sea", "made-up").await;
        radio.add("sea-sink", json!({ "water_leak": true }));
        if kept {
            radio.keep("zigbee2mqtt/sea-sink", &radio.message("sea-sink"));
        }
        let house = House::with(radio);
        let warnings = house.hub.warn();
        until(|| house.radio.topics().len() >= 5).await;
        if !kept {
            house.radio.remember();
        }
        until(|| warnings.take().iter().any(|news| news.what == What::Water)).await;
        assert!(house.state("sea-sink").is_unknown());
        // Dry again is only what the sensor says.
        house.radio.say("sea-sink", json!({ "water_leak": false }));
        until(|| house.state("sea-sink") == State::Leak(Leak::Dry)).await;
    }
}

#[tokio::test]
async fn nothing_is_known_and_nothing_is_kept_while_the_way_is_gone() {
    let house = House::ready().await;
    for back in [true, false] {
        // First the broker, then only Zigbee2MQTT.
        if back {
            house.radio.mood(Mood::Gone);
        } else {
            house.radio.there(false);
        }
        house.all_unknown().await;
        assert_eq!(house.light(Some(true), None).await, Err(SendError::Offline));
        assert_eq!(house.plug(true).await, Err(SendError::Offline));
        house.radio.mood(Mood::Fine);
        house.radio.there(true);
        house.light_is(false, 50).await;
        until(|| house.state("sea-plug") == State::Plug(Some(false))).await;
    }
    assert!(house.radio.orders().is_empty());
}

#[tokio::test]
async fn it_is_back_even_when_the_broker_says_late_that_it_was_gone() {
    let house = House::ready().await;
    // Zigbee2MQTT lost its connection, has a new one, and now the old one runs out.
    let status = "zigbee2mqtt/bridge/state";
    house.radio.send(status, r#"{"state":"offline"}"#);
    house.all_unknown().await;
    house.light_is(false, 50).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
}

#[tokio::test]
async fn what_makes_no_sense_is_unknown_and_gets_no_order() {
    let house = House::ready().await;
    let long = format!(r#"{{"state":"ON","x":"{}"}}"#, "x".repeat(20_000));
    let seen = Timestamp::now().as_millisecond();
    let lock = format!(r#"{{"state":"LOCK","last_seen":{seen}}}"#);
    for odd in ["", "ON", "[]", r#"{"state":1}"#, &lock, &long] {
        // From here on it doesn't answer.
        house.radio.way("sea plug", Way::Deaf);
        house.radio.send("zigbee2mqtt/sea plug", odd);
        until(|| house.state("sea-plug").is_unknown()).await;
        assert_eq!(house.plug(true).await, Err(SendError::Offline), "{odd:.30}");
        house.radio.way("sea plug", Way::Fine);
        until(|| house.state("sea-plug") == State::Plug(Some(false))).await;
    }
    for odd in ["{}", "null", r#"{"water_leak":"no"}"#] {
        house.radio.send("zigbee2mqtt/sea-sink", odd);
        until(|| house.state("sea-sink").is_unknown()).await;
        house.radio.say("sea-sink", json!({}));
        until(|| house.state("sea-sink") == State::Leak(Leak::Dry)).await;
    }
    assert!(house.radio.orders().is_empty());
}

#[tokio::test]
async fn what_is_only_assumed_isnt_done() {
    let house = House::ready().await;
    // It takes the order and stays off. Zigbee2MQTT says "ON" all the same.
    house.radio.way("sea plug", Way::Stubborn);
    house.radio.way("sea lamp", Way::Stubborn);
    let (plug, light) = tokio::join!(house.plug(true), house.light(Some(true), Some(10)));
    assert_eq!(plug, Err(SendError::NotConfirmed));
    assert_eq!(light, Err(SendError::NotConfirmed));
    until(|| house.state("sea-plug") == State::Plug(Some(false))).await;
    house.light_is(false, 50).await;
    assert_eq!(house.orders().len(), 2, "once each");
}

#[tokio::test]
async fn an_order_that_nobody_answers_leaves_the_state_unknown_and_holds_up_nobody_else() {
    let house = House::ready().await;
    house.radio.way("sea lamp", Way::Deaf);
    let light = async {
        let sent = house.light(Some(true), None).await;
        assert!(house.state("sea-lamp").is_unknown());
        sent
    };
    let plug = async {
        let sent = timeout(Duration::from_secs(1), house.plug(true)).await;
        sent.unwrap()
    };
    let (light, plug) = tokio::join!(light, plug);
    assert_eq!(light, Err(SendError::NotConfirmed));
    assert_eq!(plug, Ok(()));
    assert_eq!(house.orders().len(), 2);
}

#[tokio::test]
async fn a_light_that_fades_is_done_when_it_is_there() {
    let house = House::ready().await;
    house.radio.way("sea lamp", Way::Fades);
    let start = Instant::now();
    assert_eq!(house.light(Some(true), Some(90)).await, Ok(()));
    assert!(start.elapsed() > Duration::from_millis(600));
    assert_eq!(house.orders().len(), 1);
}

#[tokio::test]
async fn an_order_that_waits_for_a_light_too_long_never_leaves() {
    let house = House::ready().await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    house.radio.way("sea lamp", Way::Deaf);
    let (sent, ()) = tokio::join!(house.light(None, Some(90)), async {
        sleep(Duration::from_millis(4100)).await;
        house.radio.way("sea lamp", Way::Fine);
    });
    assert_eq!(sent, Err(SendError::Offline));
    house.light_is(true, 50).await;
    assert_eq!(house.orders().len(), 1);
}

#[tokio::test]
async fn a_light_on_z_wave_gets_only_levels_that_it_knows() {
    let house = House::on_z_wave().await;
    house.radio.poll("sea lamp/level");
    // It was never on, so it comes on fully.
    house.light_is(false, 100).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    house.light_is(true, 100).await;
    assert_eq!(house.light(None, Some(60)).await, Ok(()));
    assert_eq!(house.light(Some(false), None).await, Ok(()));
    house.light_is(false, 60).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    assert_eq!(house.light(Some(false), None).await, Ok(()));
    // Every level would turn it on, so this one waits.
    assert_eq!(house.light(None, Some(20)).await, Ok(()));
    house.light_is(false, 20).await;
    assert_eq!(house.light(Some(true), None).await, Ok(()));
    house.light_is(true, 20).await;

    house.radio.poll("sea-wall/on");
    until(|| !house.state("sea-wall").is_unknown()).await;
    let on = Command::Set(Setting::Light {
        on: Some(true),
        brightness: None,
    });
    assert_eq!(house.front.send("sea-wall", on).await, Ok(()));
    let orders = [99, 60, 0, 60, 0, 20].map(|level| json!({ "value": level }));
    let expected = [&orders[..], &[json!({ "value": true })]].concat();
    assert_eq!(house.orders(), expected);
}

#[tokio::test]
async fn an_order_on_z_wave_is_done_when_the_device_says_so_and_not_before() {
    let house = House::on_z_wave().await;
    house.radio.wave("sea lamp/level", json!(10));
    house.light_is(true, 10).await;
    house.radio.way("sea lamp/level", Way::Fades);
    let start = Instant::now();
    assert_eq!(house.light(None, Some(80)).await, Ok(()));
    assert!(start.elapsed() > Duration::from_millis(600));

    house.radio.way("sea lamp/level", Way::Stubborn);
    let sent = house.light(Some(false), None).await;
    assert_eq!(sent, Err(SendError::NotConfirmed));
    house.light_is(true, 80).await;

    // Out of reach. Nothing more goes to it until it is heard again.
    house.radio.way("sea lamp/level", Way::Deaf);
    let (light, plug) = tokio::join!(house.light(Some(false), None), house.plug(true));
    assert_eq!(light, Err(SendError::NotConfirmed));
    assert_eq!(plug, Ok(()));
    assert!(house.state("sea-lamp").is_unknown());
    let before = house.orders().len();
    let sent = house.light(Some(false), None).await;
    assert_eq!(sent, Err(SendError::Offline));
    assert_eq!(house.orders().len(), before);
    house.radio.way("sea lamp/level", Way::Fine);
    house.radio.poll("sea lamp/level");
    house.light_is(true, 80).await;
}

#[tokio::test]
async fn an_order_on_z_wave_that_is_lost_without_a_word_leaves_the_state_unknown() {
    let house = House::on_z_wave().await;
    house.radio.wave("sea lamp/level", json!(80));
    house.light_is(true, 80).await;
    // What was collected before the order isn't an answer to it, and what was known before it isn't
    // known any more.
    house.radio.way("sea lamp/level", Way::Lost);
    let (sent, ()) = tokio::join!(house.light(Some(true), Some(30)), async {
        sleep(Duration::from_millis(200)).await;
        // Newer than anything we have.
        let time = Timestamp::now().as_millisecond() - 100;
        let message = json!({ "time": time, "value": 80 }).to_string();
        house.radio.send("zwave/sea lamp/level", &message);
    });
    assert_eq!(sent, Err(SendError::NotConfirmed));
    house.light_is(true, 80).await;
    let sent = house.light(Some(true), Some(30)).await;
    assert_eq!(sent, Err(SendError::NotConfirmed));
    assert!(house.state("sea-lamp").is_unknown());
    // The times have only whole milliseconds.
    sleep(Duration::from_millis(5)).await;
    house.radio.way("sea lamp/level", Way::Fine);
    house.radio.wave("sea lamp/level", json!(80));
    house.light_is(true, 80).await;
}

#[tokio::test]
async fn what_z_wave_js_ui_remembers_is_as_old_as_it_says() {
    let house = House::on_z_wave().await;
    let minutes_ago = |minutes: i64| Timestamp::now().as_millisecond() - minutes * 60_000;
    let send = |value: Value| {
        let message = value.to_string();
        house.radio.send("zwave/sea lamp/level", &message);
        let sink = message.replace("50", "0");
        house.radio.send("zwave/sea-sink/water", &sink);
    };
    let unknown = async |why: &str| {
        sleep(Duration::from_millis(100)).await;
        assert!(house.state("sea-lamp").is_unknown(), "{why}");
        assert!(house.state("sea-sink").is_unknown(), "{why}");
        let sent = house.light(Some(true), None).await;
        assert_eq!(sent, Err(SendError::Offline), "{why}");
    };
    // Without a broker it collects what it hears. So the second isn't new because the first came before.
    send(json!({ "time": minutes_ago(90), "value": 50 }));
    send(json!({ "time": minutes_ago(80), "value": 50 }));
    unknown("collected").await;
    send(json!({ "time": minutes_ago(-1), "value": 50 }));
    unknown("its clock is ahead").await;
    send(json!({ "value": 50 }));
    unknown("it doesn't say when").await;

    // Its clock is right again.
    let news = || {
        house.radio.wave("sea lamp/level", json!(50));
        house.radio.poll("sea-sink/water");
    };
    for (topic, message) in [
        ("_CLIENTS/ZWAVE_GATEWAY-sea/status", r#"{"value":false}"#),
        ("driver/status", "false"),
    ] {
        news();
        house.light_is(true, 50).await;
        until(|| house.state("sea-sink") == State::Leak(Leak::Dry)).await;
        house.radio.send(&format!("zwave/{topic}"), message);
        until(|| house.state("sea-lamp").is_unknown()).await;
        // What it heard a moment ago is no sign that it is back.
        for name in ["sea lamp/level", "sea-sink/water"] {
            let message = house.radio.wave_message(name);
            house.radio.send(&format!("zwave/{name}"), &message);
        }
        unknown(topic).await;
        // Zigbee2MQTT is still there.
        assert_eq!(house.state("sea-plug"), State::Plug(Some(false)));
    }
    news();
    house.light_is(true, 50).await;
    // Nobody reaches the lamp, and that is said with a time that hasn't come yet.
    let dead = json!({ "time": minutes_ago(-60), "status": "Dead" }).to_string();
    house.radio.send("zwave/sea lamp/status", &dead);
    until(|| house.state("sea-lamp").is_unknown()).await;
    news();
    house.light_is(true, 50).await;
    for odd in ["", "50", r#"{"value":100}"#, r#"{"value":null}"#] {
        house.radio.send("zwave/sea lamp/level", odd);
        until(|| house.state("sea-lamp").is_unknown()).await;
        news();
        house.light_is(true, 50).await;
    }
    assert!(house.radio.orders().is_empty());
}

#[tokio::test]
async fn water_that_z_wave_js_ui_remembers_is_told_once() {
    let house = House::on_z_wave().await;
    let warnings = house.hub.warn();
    let hour_ago = Timestamp::now().as_millisecond() - 3_600_000;
    let wet = json!({ "time": hour_ago, "value": 2 }).to_string();
    let mut told = Vec::new();
    for _ in 0..3 {
        house.radio.send("zwave/sea-sink/water", &wet);
        house.radio.send("zwave/driver/status", "false");
        sleep(Duration::from_millis(50)).await;
        told.extend(warnings.take().into_iter().map(|news| news.what));
    }
    assert_eq!(told, [What::Water]);
    assert!(house.state("sea-sink").is_unknown());
}

#[tokio::test]
async fn an_order_to_a_broker_that_hangs_isnt_done_and_isnt_sent_again() {
    let house = House::ready().await;
    house.radio.mood(Mood::Stuck);
    let sent = house.plug(true).await;
    assert_eq!(sent, Err(SendError::NotConfirmed));
    house.all_unknown().await;
    house.radio.mood(Mood::Fine);
    until(|| !house.state("sea-plug").is_unknown()).await;
    // It left this computer, so the broker may still find it.
    assert!(house.radio.orders().len() <= 1);
}

/// A connection without a house around it.
fn alone(broker: &PretendRadio, pace: Pace) -> (Radio, mpsc::Sender<Outgoing>) {
    let SocketAddr::V4(address) = broker.address else {
        panic!("not IPv4")
    };
    let (out, outgoing) = mpsc::channel(1);
    let settings = settings::Mqtt {
        address,
        user: "sea".into(),
        password_file: "/nowhere".into(),
        zigbee2mqtt: Some("zigbee2mqtt".into()),
        zwave: None,
        devices: Vec::new(),
    };
    let radio = Radio {
        programs: Program::all(&settings),
        settings,
        password: Password::made_up("made-up"),
        pace,
        things: Vec::new(),
        outgoing,
        sessions: 0,
        told: None,
    };
    (radio, out)
}

fn order(session: Option<Session>, by: Instant) -> (Outgoing, oneshot::Receiver<Sent>) {
    let (sent, answer) = oneshot::channel();
    let order = Outgoing {
        session,
        topic: "zigbee2mqtt/sea-plug/set".into(),
        payload: "{}".into(),
        by,
        sent: Some(sent),
    };
    (order, answer)
}

type Sent = Result<(), SendError>;

#[tokio::test]
async fn an_order_from_before_a_reconnect_or_too_late_doesnt_leave() {
    let broker = PretendRadio::start(0, "sea", "made-up").await;
    let (mut radio, _out) = alone(&broker, FAST);
    let address = radio.settings.address;
    let connect = Client::connect(address, "sea", &radio.password, FAST.answer_within);
    let mut client = connect.await.unwrap();
    radio.begin(0, None);
    let before = radio.programs[0].session;
    radio.begin(0, None);
    let session = radio.programs[0].session;
    let (now, later) = (Instant::now(), Instant::now() + FAST.answer_within);
    for (session, by, leaves) in [
        (before, later, false),
        (None, later, false),
        (session, now, false),
        (session, later, true),
    ] {
        let (order, answer) = order(session, by);
        radio.send(&mut client, order).await.unwrap();
        let result = if leaves {
            Ok(())
        } else {
            Err(SendError::Offline)
        };
        assert_eq!(answer.await, Ok(result));
    }
    until(|| !broker.orders().is_empty()).await;
    assert_eq!(broker.orders().len(), 1);
}

#[tokio::test]
async fn a_connection_stays_when_it_is_quiet_after_an_answer() {
    let broker = PretendRadio::start(0, "sea", "made-up").await;
    let pace = Pace {
        answer_within: Duration::from_millis(200),
        ..FAST
    };
    let (mut radio, out) = alone(&broker, pace);
    // The first session.
    let (mut question, _) = order(Some(Session(1)), Instant::now() + FAST.answer_within);
    question.sent = None;
    let quiet = LAST_MOMENT + pace.answer_within * 2;
    let (ended, ()) = tokio::join!(timeout(quiet, radio.connection()), async {
        sleep(pace.answer_within / 4).await;
        assert!(out.send(question).await.is_ok());
    });
    assert!(ended.is_err(), "{ended:?}");
}

#[test]
fn a_message_counts_from_when_the_device_was_heard() {
    let second = Duration::from_secs(1);
    let (start, clock) = (Instant::now(), Timestamp::now());
    let mut heard = Heard::default();
    let mut take = |on, seen: i64, passed: u32| {
        let said = heard::Said {
            on: Some(on),
            heard: Some(clock + jiff::SignedDuration::from_secs(seen)),
            ..heard::Said::default()
        };
        let passed = second * passed;
        let result = heard.take(&said, Speech::Zigbee, start + passed, clock + passed);
        (result, heard.on, heard.at())
    };
    // Something remembered is as old as it is.
    let old = start.checked_sub(second * 60);
    assert_eq!(take(true, -60, 0), (Ok(()), Some(true), old));
    // The same from even earlier changes nothing.
    assert_eq!(take(true, -90, 1), (Ok(()), Some(true), old));
    // A clock that is behind: the device was heard after the message before.
    assert_eq!(take(false, -50, 9), (Ok(()), Some(false), Some(start)));
    // More about the same moment doesn't make it later.
    assert_eq!(take(true, -50, 20), (Ok(()), Some(true), Some(start)));
    // Something else from earlier is old, or the clock was set back. Nobody can tell.
    assert_eq!(take(false, -51, 21), (Err(Trouble::Back), None, None));
    let at = start.checked_sub(second * 50);
    assert_eq!(take(false, -50, 22), (Ok(()), Some(false), at));
    let mut ahead = Heard::default();
    let said = heard::Said {
        on: Some(true),
        heard: Some(clock + second * 60),
        ..heard::Said::default()
    };
    assert_eq!(
        ahead.take(&said, Speech::Zigbee, start, clock),
        Err(Trouble::Ahead)
    );
    assert_eq!(ahead.at(), None);
}

#[tokio::test]
async fn thermometers_use_their_own_units_and_only_send_changes_of_a_whole_degree() {
    let radio = PretendRadio::start(0, "sea", "made-up").await;
    let devices = r#"
        { name = "den-air", kind = "temperature", silent_after_minutes = 5, zigbee = "den-air", unit = "celsius" },
        { name = "kitchen-air", kind = "temperature", silent_after_minutes = 5, zwave = "kitchen-air/air", unit = "fahrenheit" },
    "#;
    radio.add_wave("kitchen-air/air", json!(69));
    let program = r#"zwave = { prefix = "zwave", name = "sea" }"#;
    let house = House::start(radio, devices, program);
    let topic = String::from("zwave/kitchen-air/air");
    until(|| house.radio.topics().contains(&topic)).await;
    let mut stream = house.front.stream().unwrap();
    let known = |f| State::Temperature(Some(f));
    let say = |value| house.radio.wave("kitchen-air/air", value);
    for f in [69.0, 69.6, 69.4, 69.75, 69.4, 69.6, 69.25, -60.0] {
        say(json!(f));
    }
    until(|| house.state("kitchen-air") == known(-60)).await;
    for f in [69, 70, 69, -60] {
        assert_eq!(stream.changes.try_recv().unwrap().state, known(f));
    }
    assert!(stream.changes.is_empty());
    for odd in [json!(-60.1), json!(160.1), json!("70"), Value::Null] {
        say(odd);
        until(|| house.state("kitchen-air").is_unknown()).await;
        say(json!(160));
        until(|| house.state("kitchen-air") == known(160)).await;
    }
    for (c, unit, expected) in [
        (20.5, "°C", Some(69)),
        (20.5, "°F", None),
        (20.0, "°C", Some(68)),
        (72.0, "°C", None),
    ] {
        let message = json!({"last_seen": millis(), "temperature": c, "unit": unit});
        house
            .radio
            .send("zigbee2mqtt/den-air", &message.to_string());
        until(|| house.state("den-air") == State::Temperature(expected)).await;
    }
    // One about the battery alone leaves the temperature as it was.
    let den = |message: Value| {
        house
            .radio
            .send("zigbee2mqtt/den-air", &message.to_string());
    };
    den(json!({"last_seen": millis(), "temperature": 20.0}));
    until(|| house.state("den-air") == known(68)).await;
    den(json!({"last_seen": millis(), "battery": 90}));
    say(json!(70));
    until(|| house.state("kitchen-air") == known(70)).await;
    assert_eq!(house.state("den-air"), known(68));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_thermometer_forgets_the_last_degree_without_a_warning() {
    let settings = r#"
        listen = "127.0.0.1:0"
        devices = [{ name = "den-air", kind = "temperature", silent_after_minutes = 1 }]
        callers = []
    "#;
    let (hub, drivers) = Hub::new(Settings::parse(settings).unwrap());
    let warnings = hub.warn();
    let link = &drivers[0].link;
    for _ in 0..2 {
        link.report(State::Temperature(Some(69)));
        tokio::time::advance(Duration::from_secs(40)).await;
        assert_eq!(link.temperature(), Some(69));
    }
    tokio::time::advance(Duration::from_secs(21)).await;
    hub.tick(None);
    assert_eq!(link.temperature(), None);
    assert!(warnings.take().is_empty());
}

#[test]
fn odd_watts_are_unknown_and_say_nothing_against_the_plug() {
    let read = |kind, power: &str| {
        let message = format!(r#"{{"state":"ON","last_seen":1000{power}}}"#);
        let said = zigbee::read(kind, false, message.as_bytes(), None).unwrap();
        assert_eq!(said.on, Some(true));
        said.watts
    };
    for (power, watts) in [
        ("0", Watts::Known(0)),
        ("799.6", Watts::Known(800)),
        ("null", Watts::Odd),
        ("\"900\"", Watts::Odd),
        ("-3276.8", Watts::Odd),
        ("65535", Watts::Odd),
        ("1e300", Watts::Odd),
    ] {
        let power = format!(r#","power":{power}"#);
        assert_eq!(read(Kind::Plug, &power), Some(watts), "{power}");
        assert_eq!(read(Kind::Light, &power), None);
    }
    assert_eq!(read(Kind::Plug, ""), None);
}

#[test]
fn a_sensor_on_z_wave_says_it_in_numbers() {
    let read = |kind, value: Value| {
        let message = json!({ "time": 1, "value": value }).to_string();
        zwave::read(kind, false, message.as_bytes(), None).and_then(|said| said.sensor)
    };
    for value in [json!(22), json!(5632), json!(5633), json!(true)] {
        assert_eq!(read(Kind::Door, value), Some(State::Door(Door::Open)));
    }
    for value in [json!(23), json!(false)] {
        assert_eq!(read(Kind::Door, value), Some(State::Door(Door::Closed)));
    }
    for value in [json!(1), json!(2), json!(true)] {
        assert_eq!(read(Kind::Leak, value), Some(State::Leak(Leak::Wet)));
    }
    for value in [json!(0), json!(false)] {
        assert_eq!(read(Kind::Leak, value), Some(State::Leak(Leak::Dry)));
    }
    for value in [json!(0), json!(24), json!("23"), json!(23.5), Value::Null] {
        assert_eq!(read(Kind::Door, value), None);
    }
    for value in [json!(3), json!(254), json!("0"), Value::Null] {
        assert_eq!(read(Kind::Leak, value), None);
    }
}

#[test]
fn every_way_to_say_when_is_understood_and_a_brightness_survives_the_way() {
    let seen = |text: &str| {
        let message = format!(r#"{{"state":"ON","last_seen":{text}}}"#);
        let said = zigbee::read(Kind::Plug, false, message.as_bytes(), None).unwrap();
        said.heard.map(Timestamp::as_millisecond)
    };
    let moment = 1_551_454_365_000;
    assert_eq!(seen(r#""2019-03-01T15:32:45.000Z""#), Some(moment));
    assert_eq!(seen(r#""2019-03-01T16:32:45+01:00""#), Some(moment));
    assert_eq!(seen("1551454365000"), Some(moment));
    assert_eq!(seen(r#""5 minutes ago""#), None);

    for percent in 1..=100 {
        let level = Level::new(percent);
        let order: Value = serde_json::from_str(&zigbee::order(Some(true), level)).unwrap();
        let said = zigbee::read(Kind::Light, true, order.to_string().as_bytes(), None);
        assert_eq!(said.unwrap().brightness, level);
    }
}

fn millis() -> i64 {
    Timestamp::now().as_millisecond()
}

/// A house with a door and a leak sensor, both known, on Zigbee or on Z-Wave.
async fn closed_and_dry(speech: Speech) -> House {
    let house = match speech {
        Speech::Zigbee => House::ready().await,
        Speech::ZWave => House::on_z_wave().await,
    };
    if speech == Speech::ZWave {
        house.radio.poll("sea-window/open");
        house.radio.poll("sea-sink/water");
    }
    until(|| house.state("sea-window") == State::Door(Door::Closed)).await;
    until(|| house.state("sea-sink") == State::Leak(Leak::Dry)).await;
    house
}

impl House {
    fn door_says(&self, speech: Speech, open: bool, time: i64) {
        let (topic, message) = match speech {
            Speech::Zigbee => (
                "zigbee2mqtt/sea-window",
                json!({ "contact": !open, "last_seen": time }),
            ),
            Speech::ZWave => (
                "zwave/sea-window/open",
                json!({ "value": if open { 22 } else { 23 }, "time": time }),
            ),
        };
        self.radio.send(topic, &message.to_string());
    }

    fn sink_says(&self, speech: Speech, wet: bool, time: Option<i64>) {
        let (topic, mut message, key) = match speech {
            Speech::Zigbee => (
                "zigbee2mqtt/sea-sink",
                json!({ "water_leak": wet }),
                "last_seen",
            ),
            Speech::ZWave => (
                "zwave/sea-sink/water",
                json!({ "value": if wet { 2 } else { 0 } }),
                "time",
            ),
        };
        if let Some(time) = time {
            message[key] = json!(time);
        }
        self.radio.send(topic, &message.to_string());
    }
}

#[tokio::test]
async fn a_door_that_opens_after_a_clock_was_set_back_isnt_closed() {
    for speech in [Speech::Zigbee, Speech::ZWave] {
        let house = closed_and_dry(speech).await;
        house.door_says(speech, true, millis() - 2000);
        until(|| house.state("sea-window").is_unknown()).await;
        // Its clock goes on from there, and at some time that is newer than what we knew.
        for _ in 0..3 {
            house.door_says(speech, true, millis());
            sleep(Duration::from_millis(5)).await;
        }
        until(|| house.state("sea-window") == State::Door(Door::Open)).await;
    }

    // An hour ahead, and then right.
    let house = closed_and_dry(Speech::Zigbee).await;
    for _ in 0..3 {
        house.door_says(Speech::Zigbee, false, millis() + 3_600_000);
        sleep(Duration::from_millis(5)).await;
    }
    until(|| house.state("sea-window") == State::Door(Door::Closed)).await;
    house.door_says(Speech::Zigbee, true, millis());
    until(|| house.state("sea-window").is_unknown()).await;
}

#[test]
fn a_dead_device_and_a_clock_that_was_set_back_leave_nothing_known() {
    let (now, clock) = (Instant::now(), Timestamp::now());
    let second = Duration::from_secs(1);
    let said = |on, ago: u32| heard::Said {
        on: Some(on),
        heard: Some(clock - second * ago),
        ..heard::Said::default()
    };
    let mut heard = Heard::default();
    let take = |heard: &mut Heard, said| heard.take(&said, Speech::ZWave, now, clock);
    heard.died(Some(clock - second * 20), clock);
    assert_eq!(take(&mut heard, said(true, 10)), Ok(()));
    assert_eq!(heard.on, Some(true));
    // Set back to before the device was dead.
    assert_eq!(take(&mut heard, said(false, 30)), Err(Trouble::Back));
    assert_eq!(heard.on, None);

    assert_eq!(take(&mut heard, said(true, 10)), Ok(()));
    heard.died(Some(clock - second * 15), clock);
    assert_eq!(heard.on, None);
    // What was known before is no sign that it is back.
    assert_eq!(take(&mut heard, said(true, 10)), Ok(()));
    assert_eq!(heard.on, None);
    assert_eq!(take(&mut heard, said(true, 9)), Ok(()));
    assert_eq!(heard.on, Some(true));
}

#[test]
fn a_newer_message_never_counts_as_earlier_when_our_clock_is_set_forward() {
    let second = Duration::from_secs(1);
    let (start, clock) = (Instant::now(), Timestamp::now());
    let mut heard = Heard::default();
    let mut latest = rules::lock::Latest::new(second * 3600, Duration::ZERO);
    // The hub notices a jump only when it is longer than this.
    let jump = Duration::from_millis(1500);
    for (value, at, jump) in [
        (Door::Closed, second * 5, Duration::ZERO),
        (Door::Open, second * 6, jump),
    ] {
        let said = heard::Said {
            sensor: Some(State::Door(value)),
            heard: Some(clock + at),
            ..heard::Said::default()
        };
        let taken = heard.take(&said, Speech::ZWave, start + at, clock + at + jump);
        assert_eq!(taken, Ok(()));
        let report = rules::lock::Report {
            value,
            at: heard.at().unwrap().duration_since(start),
        };
        latest.take(at, report);
        assert_eq!(latest.get(at), value);
    }
}

#[tokio::test]
async fn water_after_dry_is_always_told_and_water_from_before_only_once() {
    let told = |warnings: &crate::warnings::Unread| {
        let mut told = 0;
        for news in warnings.take() {
            told += u32::from(news.what == What::Water && !news.over);
        }
        told
    };
    for speech in [Speech::Zigbee, Speech::ZWave] {
        // Its clock was set back.
        let house = closed_and_dry(speech).await;
        let warnings = house.hub.warn();
        house.sink_says(speech, true, Some(millis() - 2000));
        until(|| house.state("sea-sink").is_unknown()).await;
        assert_eq!(told(&warnings), 1, "{speech:?}");
        // It was wet, and now it was wet at another time, or nobody knows when.
        house.sink_says(speech, false, Some(millis()));
        house.sink_says(speech, true, Some(millis() + 1));
        until(|| house.state("sea-sink") == State::Leak(Leak::Wet)).await;
        assert_eq!(told(&warnings), 1, "{speech:?}");
        let mut count = 0;
        for _ in 0..3 {
            house.sink_says(speech, true, None);
            sleep(Duration::from_millis(20)).await;
            count += told(&warnings);
        }
        assert!(house.state("sea-sink").is_unknown());
        assert_eq!(count, 1, "{speech:?}");

        // A minute ahead, without a time, and all in the same second when it counts only seconds.
        for (ahead, one_second) in [(Some(60_000), false), (None, false), (Some(0), true)] {
            let house = closed_and_dry(speech).await;
            let warnings = house.hub.warn();
            let start = millis();
            for wet in [true, false, true, false, true] {
                let now = if one_second { start } else { millis() };
                let time = ahead.map(|ahead| now + ahead);
                // The same again isn't new.
                let mut count = 0;
                for _ in 0..2 {
                    house.sink_says(speech, wet, time);
                    sleep(Duration::from_millis(25)).await;
                    count += told(&warnings);
                }
                assert_eq!(count, u32::from(wet), "{speech:?} {ahead:?}");
            }
        }
    }

    // The broker kept a "wet" from an hour ago, and gives it to us each time that we come.
    let radio = PretendRadio::start(0, "sea", "made-up").await;
    radio.add("sea-sink", json!({ "water_leak": true }));
    radio.keep("zigbee2mqtt/sea-sink", &radio.message("sea-sink"));
    let house = House::with(radio);
    let warnings = house.hub.warn();
    let mut count = 0;
    for _ in 0..3 {
        until(|| {
            house.radio.say("sea-sink", json!({ "water_leak": false }));
            house.state("sea-sink") == State::Leak(Leak::Dry)
        })
        .await;
        house.radio.mood(Mood::Gone);
        until(|| house.state("sea-sink").is_unknown()).await;
        house.radio.mood(Mood::Fine);
        count += told(&warnings);
    }
    assert_eq!(count, 1);
}

/// The plug is off, and we believe that it is on.
async fn believed_on(way: Way) -> House {
    let house = House::ready().await;
    house.radio.say("sea plug", json!({ "state": "ON" }));
    until(|| house.state("sea-plug") == State::Plug(Some(true))).await;
    // The questions of the driver itself are answered.
    sleep(Duration::from_millis(150)).await;
    let off = json!({ "state": "OFF" });
    house.radio.change_quietly("sea plug", off);
    house.radio.way("sea plug", way);
    house
}

#[tokio::test]
async fn an_order_for_what_is_believed_already_isnt_done_by_an_echo() {
    // Zigbee2MQTT says once or twice how the plug should be, and the plug says nothing.
    let echoes = async |after: &[u64]| {
        let house = believed_on(Way::Deaf).await;
        let (sent, ()) = tokio::join!(house.plug(true), async {
            until(|| !house.radio.orders().is_empty()).await;
            for &pause in after {
                sleep(Duration::from_millis(pause)).await;
                let echo = json!({ "state": "ON", "last_seen": millis() }).to_string();
                house.radio.send("zigbee2mqtt/sea plug", &echo);
            }
        });
        assert_eq!(sent, Err(SendError::NotConfirmed), "{after:?}");
        assert!(house.state("sea-plug").is_unknown(), "{after:?}");
    };
    tokio::join!(echoes(&[60]), echoes(&[60, 60]), echoes(&[60, 2000]));

    // When it does work, nobody waits for that.
    let house = believed_on(Way::Fine).await;
    assert_eq!(house.plug(true).await, Ok(()));
    assert_eq!(house.state("sea-plug"), State::Plug(Some(true)));
}

#[tokio::test]
async fn a_late_answer_about_the_state_says_nothing_about_the_brightness() {
    let house = House::ready().await;
    house.radio.way("sea lamp", Way::Deaf);
    let before = house.radio.questions().len();
    let assumed = || json!({ "state": "ON", "brightness": 229, "last_seen": millis() }).to_string();
    let light = async {
        until(|| !house.radio.orders().is_empty()).await;
        sleep(Duration::from_millis(30)).await;
        house.radio.send("zigbee2mqtt/sea lamp", &assumed());
        // It takes 150 ms for each question about its state, and never says a brightness.
        let mut seen = before;
        loop {
            let questions = house.radio.questions();
            for question in questions.iter().skip(seen) {
                if question.starts_with("sea lamp") && question.contains("state") {
                    let radio = house.radio.clone();
                    tokio::spawn(async move {
                        sleep(Duration::from_millis(150)).await;
                        let message =
                            json!({ "state": "ON", "brightness": 229, "last_seen": millis() });
                        radio.send("zigbee2mqtt/sea lamp", &message.to_string());
                    });
                }
            }
            seen = questions.len();
            sleep(Duration::from_millis(5)).await;
        }
    };
    let sent = tokio::select! {
        sent = house.light(Some(true), Some(90)) => sent,
        () = light => unreachable!(),
    };
    assert_eq!(sent, Err(SendError::NotConfirmed));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_sensor_is_told_once_however_often_its_last_word_is_sent_again() {
    let settings = r#"
        listen = "127.0.0.1:0"
        devices = [{ name = "sea-sink", kind = "leak", silent_after_minutes = 10 }]
        callers = []
    "#;
    let (hub, drivers) = Hub::new(Settings::parse(settings).unwrap());
    let warnings = hub.warn();
    let link = &drivers[0].link;
    let noon = rules::timed::LocalTime {
        day: 1,
        second: 43_200,
    };
    let hour = async |heard: Option<Instant>| {
        let mut told = Vec::new();
        for minute in 0..60 {
            tokio::time::advance(Duration::from_secs(60)).await;
            if minute % 15 == 14 {
                link.report_at(State::Leak(Leak::Dry), heard);
            }
            hub.tick(noon);
            for news in warnings.take() {
                told.push((news.what, news.over));
            }
        }
        told
    };
    let old = Instant::now();
    link.report_at(State::Leak(Leak::Dry), Some(old));
    let quiet = (What::QuietSensor, false);
    assert_eq!(hour(Some(old)).await, [quiet]);
    // It says something itself, and is quiet again in between.
    let back = (What::QuietSensor, true);
    assert_eq!(hour(None).await[..3], [back, quiet, back]);
}

/// A door on Z-Wave, as the hub sees it, with a clock that can be set.
struct Set {
    start: Instant,
    clock: Timestamp,
    heard: Heard,
    hub: rules::lock::Latest<Door>,
}

impl Set {
    const MINUTE: Duration = Duration::from_secs(60);

    fn new() -> Self {
        Self {
            start: Instant::now(),
            clock: Timestamp::now(),
            heard: Heard::default(),
            hub: rules::lock::Latest::new(Self::MINUTE * 60, Duration::ZERO),
        }
    }

    /// The door says this so many minutes after the start, with a time that is `by_its_clock`
    /// minutes after it. Our own clock is `back` minutes behind by then.
    fn says(&mut self, door: Door, after: u32, by_its_clock: i64, back: u32) -> Door {
        let passed = Self::MINUTE * after;
        let said = heard::Said {
            sensor: Some(State::Door(door)),
            heard: Some(self.clock + jiff::SignedDuration::from_mins(by_its_clock)),
            ..heard::Said::default()
        };
        let clock = self.clock + passed - Self::MINUTE * back;
        let _ = (self.heard).take(&said, Speech::ZWave, self.start + passed, clock);
        let state = self.heard.sensor.zip(self.heard.at());
        if let Some((State::Door(value), at)) = state {
            let at = at.duration_since(self.start);
            self.hub.take(passed, rules::lock::Report { value, at });
        } else {
            self.hub.forget(passed);
        }
        self.hub.get(passed)
    }
}

#[test]
fn a_door_from_before_it_was_dead_isnt_closed_after_the_clocks_went_back() {
    let mut set = Set::new();
    assert_eq!(set.says(Door::Closed, 30, 30, 0), Door::Closed);
    // Nobody reaches it any more, and then the clocks of both are set back by an hour.
    let clock = set.clock + Set::MINUTE * 40;
    set.heard.died(Some(clock), clock);
    set.hub.forget(Set::MINUTE * 40);
    set.hub.forget(Set::MINUTE * 41);
    // The program sends what it remembers. By the new clock, that was a minute ago.
    assert_eq!(set.says(Door::Closed, 91, 30, 60), Door::Unknown);
    // The door itself is believed at once.
    assert_eq!(set.says(Door::Open, 92, 32, 60), Door::Open);
    assert_eq!(set.says(Door::Closed, 93, 33, 60), Door::Closed);
}

#[test]
fn a_time_from_the_future_doesnt_count_until_then() {
    let minute = Duration::from_secs(60);
    let (start, clock) = (Instant::now(), Timestamp::now());
    // The program's clock was ahead, or that of both, and is right again from the third minute on. In
    // the last one, the device was dead in between.
    for (speech, ours, dies) in [
        (Speech::Zigbee, 0, false),
        (Speech::Zigbee, 60, false),
        (Speech::ZWave, 0, false),
        (Speech::ZWave, 60, false),
        (Speech::ZWave, 60, true),
    ] {
        let mut heard = Heard::default();
        let mut unknown = Vec::new();
        for at in 0..10 {
            let wrong = at < 3;
            let program = clock + minute * if wrong { at + 60 } else { at };
            let clock = clock + minute * if wrong { at + ours } else { at };
            let said = heard::Said {
                on: Some(true),
                heard: Some(program),
                ..heard::Said::default()
            };
            let now = start + minute * at;
            let _ = heard.take(&said, speech, now, clock);
            if !wrong && !heard.at().is_some_and(|it| now - it < minute) {
                unknown.push(at);
            }
            if dies && at == 2 {
                heard.died(Some(clock), clock);
            }
        }
        let first = if dies || (speech, ours) == (Speech::ZWave, 0) {
            vec![]
        } else {
            vec![3]
        };
        assert_eq!(unknown, first, "{speech:?} {ours} {dies}");
    }
}

#[tokio::test]
async fn new_water_while_nobody_was_connected_is_told() {
    for (speech, topic) in [
        (Speech::Zigbee, "zigbee2mqtt/sea-sink"),
        (Speech::ZWave, "zwave/sea-sink/water"),
    ] {
        let house = closed_and_dry(speech).await;
        let warnings = house.hub.warn();
        // On Z-Wave the clock is ahead, so that nobody knows when it was.
        let ahead = if speech == Speech::ZWave { 60_000 } else { 0 };
        let mut told = Vec::new();
        for is_new in [true, true, false, true] {
            house.radio.mood(Mood::Gone);
            until(|| house.state("sea-sink").is_unknown()).await;
            if is_new {
                // It got dry and wet again, and only the broker heard that.
                let time = millis() + ahead;
                let wet = match speech {
                    Speech::Zigbee => json!({ "water_leak": true, "last_seen": time }),
                    Speech::ZWave => json!({ "value": 2, "time": time }),
                };
                house.radio.keep(topic, &wet.to_string());
            }
            let before = house.radio.topics().len();
            house.radio.mood(Mood::Fine);
            until(|| house.radio.topics()[before..].iter().any(|it| it == topic)).await;
            // What the broker kept comes first. So when the door is known, the sink's message was read.
            until(|| {
                house.door_says(speech, true, millis());
                house.state("sea-window") == State::Door(Door::Open)
            })
            .await;
            told.push(!warnings.take().is_empty());
        }
        assert_eq!(told, [true, true, false, true], "{speech:?}");
    }
}

/// How Zigbee2MQTT and a lamp take an order for 90 percent, in milliseconds.
#[derive(Clone, Copy, Debug)]
struct Slow {
    /// So many messages come right after the order, because the lamp says something else.
    others: usize,
    /// After this, two messages come: how the lamp was, and how it should be now.
    echoes: u64,
    /// Each question about the state is answered after this.
    answers: u64,
    /// What we believe before the order.
    on: bool,
    percent: u8,
}

/// The lamp never says how bright it is. What Zigbee2MQTT says about that is what it knew or assumes.
async fn brightness_that_nobody_said(slow: Slow) -> Sent {
    let house = House::ready().await;
    let level = if slow.percent == 90 { 229 } else { 127 };
    let old = json!({ "state": if slow.on { "ON" } else { "OFF" }, "brightness": level });
    house.radio.say("sea lamp", old.clone());
    house.light_is(slow.on, slow.percent).await;
    sleep(Duration::from_millis(150)).await;
    house.radio.way("sea lamp", Way::Deaf);
    let mut seen = house.radio.questions().len();

    let known = Mutex::new(old.as_object().unwrap().clone());
    let say = |what: Value| {
        let mut known = known.lock().unwrap();
        known.extend(what.as_object().unwrap().clone());
        let mut message = known.clone();
        message.insert("last_seen".into(), millis().into());
        let message = Value::Object(message).to_string();
        house.radio.send("zigbee2mqtt/sea lamp", &message);
    };
    let device = async {
        until(|| !house.radio.orders().is_empty()).await;
        let start = Instant::now();
        let mut echoes = vec![(start, json!({})); slow.others];
        let should = json!({ "state": "ON", "brightness": 229 });
        let echo = start + Duration::from_millis(slow.echoes);
        echoes.push((echo, json!({})));
        echoes.push((echo + Duration::from_millis(3), should));
        let mut answers = Vec::new();
        loop {
            let questions = house.radio.questions();
            for question in &questions[seen..] {
                if question.starts_with("sea lamp") && question.contains("state") {
                    answers.push(Instant::now() + Duration::from_millis(slow.answers));
                }
            }
            seen = questions.len();
            if echoes.first().is_some_and(|(at, _)| *at <= Instant::now()) {
                say(echoes.remove(0).1);
            }
            if answers.first().is_some_and(|at| *at <= Instant::now()) {
                answers.remove(0);
                say(json!({ "state": "ON" }));
            }
            sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        sent = house.light(Some(true), Some(90)) => sent,
        () = device => unreachable!(),
    }
}

#[tokio::test]
async fn a_brightness_is_done_only_when_the_light_said_it() {
    // The first wait is 100 ms.
    let slow = |others, echoes, answers, on, percent| async move {
        let slow = Slow {
            others,
            echoes,
            answers,
            on,
            percent,
        };
        (slow, brightness_that_nobody_said(slow).await)
    };
    let new = async {
        tokio::join!(
            slow(0, 20, 150, false, 50),
            slow(0, 110, 60, false, 50),
            slow(0, 130, 250, false, 50),
            slow(0, 250, 700, false, 50),
            slow(0, 350, 400, false, 50),
            slow(3, 20, 150, false, 50),
        )
    };
    // What is known already looks like what is assumed.
    let known = async {
        tokio::join!(
            slow(0, 20, 40, true, 90),
            slow(0, 700, 40, true, 90),
            slow(0, 20, 40, false, 90),
            slow(0, 700, 40, false, 90),
        )
    };
    let (new, known) = tokio::join!(new, known);
    let all = [
        new.0, new.1, new.2, new.3, new.4, new.5, known.0, known.1, known.2, known.3,
    ];
    let wrong: Vec<_> = all.iter().filter(|(_, sent)| sent.is_ok()).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
