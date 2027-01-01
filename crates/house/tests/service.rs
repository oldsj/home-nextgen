//! The service from the outside, with the example house.

#![allow(clippy::panic, clippy::unwrap_used)]

use std::io::Write as _;
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use house::keys::{KeyHash, new_key};
use house::pretend::Pretend;
use house::{Hub, SendError, Settings, http};
use rules::{Command as Order, Goal, Kind, Setting, State};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const EXAMPLE: &str = include_str!("../../../examples/tide-cottage.toml");
const TWO_DOORS: &str = include_str!("../../../examples/two-doors.toml");

struct Service {
    address: SocketAddr,
    hub: Hub,
}

impl Service {
    /// The example, with each caller's name, key, permissions and devices.
    async fn start(callers: &[(&str, &str, &str, &str)]) -> Self {
        Self::start_in(EXAMPLE, callers).await
    }

    async fn start_in(house: &str, callers: &[(&str, &str, &str, &str)]) -> Self {
        let mut settings = house.to_owned();
        for (name, key, may, devices) in callers {
            let hash = KeyHash::of(key).to_hex();
            settings += &format!(
                "\n[[callers]]\nname = \"{name}\"\nkey_hash = \"{hash}\"\nmay = {may}\ndevices = {devices}\n"
            );
        }
        let hub = Hub::start(Settings::parse(&settings).unwrap()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(http::serve(listener, hub.clone()));
        let running = hub.clone();
        tokio::spawn(async move { running.run().await });
        Self { address, hub }
    }

    /// Returns the whole answer, without its date.
    async fn ask(&self, key: &str, request: &str, body: &str) -> String {
        let mut stream = TcpStream::connect(self.address).await.unwrap();
        let length = body.len();
        let text = format!(
            "{request} HTTP/1.1\r\nhost: house\r\nauthorization: Bearer {key}\r\n\
             content-length: {length}\r\n\r\n{body}"
        );
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let lines = answer.lines().filter(|line| !line.starts_with("date:"));
        lines.collect::<Vec<_>>().join("\n")
    }

    /// Waits until every device has said how it is.
    async fn ready(&self) {
        let mut changes = self.hub.front("captain").unwrap().changes();
        let mut left = self.hub.front("captain").unwrap().devices().len();
        while left > 0 {
            left -= usize::from(!changes.next().await.state.is_unknown());
        }
    }
}

fn status(answer: &str) -> &str {
    answer.split(' ').nth(1).unwrap()
}

const EVERYTHING: &str = r#"["read", "control", "lock", "unlock", "pretend"]"#;
const ALL: &str = r#""all""#;

#[tokio::test]
async fn starts_from_the_example_and_answers() {
    let key = new_key().unwrap();
    let service = Service::start(&[("captain", &key, EVERYTHING, ALL)]).await;
    service.ready().await;
    let sure = r#"{"fails_percent": 0}"#;
    for device in ["gull-fan", "barnacle-bolt"] {
        let request = format!("POST /pretend/{device}");
        assert_eq!(status(&service.ask(&key, &request, sure).await), "204");
    }

    let all = service.ask(&key, "GET /devices", "").await;
    assert_eq!(status(&all), "200");
    assert!(all.contains(r#""name":"barnacle-bolt""#), "{all}");

    let change = r#"{"state": {"on": false, "speed": 25}}"#;
    let (fan, bolt) = tokio::join!(
        service.ask(&key, "PATCH /devices/gull-fan", change),
        service.ask(
            &key,
            "PATCH /devices/barnacle-bolt",
            r#"{"state": "unlocked"}"#
        ),
    );
    assert_eq!((status(&fan), status(&bolt)), ("204", "204"));
    let fan = service.ask(&key, "GET /devices/gull-fan", "").await;
    assert!(fan.contains(r#""state":{"on":false,"speed":25}"#), "{fan}");
    let bolt = service.ask(&key, "GET /devices/barnacle-bolt", "").await;
    assert!(bolt.contains(r#""state":"unlocked""#), "{bolt}");
    assert!(!bolt.contains("may_not_hold_door"), "{bolt}");

    // Somebody opens the door, and turns the bolt by hand.
    for (request, body) in [
        ("POST /pretend/driftwood-door", r#"{"door": "open"}"#),
        ("POST /pretend/barnacle-bolt", r#"{"bolt": "locked"}"#),
    ] {
        assert_eq!(status(&service.ask(&key, request, body).await), "204");
    }
    let is_out = r#""bolt":"may_not_hold_door""#;
    let mut bolt = String::new();
    for _ in 0..50 {
        bolt = service.ask(&key, "GET /devices/barnacle-bolt", "").await;
        if bolt.contains(is_out) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(bolt.contains(is_out), "{bolt}");
    assert!(bolt.contains(r#""state":"unlocked""#), "{bolt}");
}

#[tokio::test]
async fn only_a_key_opens_the_api_and_only_as_far_as_it_may() {
    let [captain, guest, mate, button, keeper] = std::array::from_fn(|_| new_key().unwrap());
    let service = Service::start(&[
        ("captain", &captain, EVERYTHING, ALL),
        ("guest", &guest, r#"["read", "control", "pretend"]"#, ALL),
        ("mate", &mate, r#"["read", "lock"]"#, ALL),
        ("button", &button, r#"["control"]"#, ALL),
        ("keeper", &keeper, EVERYTHING, r#"["barnacle-bolt"]"#),
    ])
    .await;
    service.ready().await;

    // No key, a wrong one, and a hash instead of a key.
    for key in ["", "house_0000", &KeyHash::of(&captain).to_hex()] {
        for request in [
            "GET /devices",
            "GET /changes",
            "PATCH /devices/barnacle-bolt",
            "GET /nothing",
        ] {
            let answer = service.ask(key, request, "").await;
            assert_eq!(status(&answer), "401", "{request}");
        }
    }

    // Neither the permissions nor the list can be bypassed, even with a bad body.
    for (key, hidden) in [
        (&guest, "barnacle-bolt"),
        (&keeper, "driftwood-door"),
        (&keeper, "gull-fan"),
    ] {
        for method in ["GET /devices", "PATCH /devices", "POST /pretend"] {
            for body in [
                "",
                "nonsense",
                r#"{"state": "unlocked"}"#,
                r#"{"jams": true}"#,
                r#"{"state":{"on":true}}"#,
                r#"{"door":"open"}"#,
            ] {
                let answer = service.ask(key, &format!("{method}/{hidden}"), body).await;
                let nothing = service
                    .ask(key, &format!("{method}/nothing-here"), body)
                    .await;
                assert_eq!(status(&answer), "404");
                assert_eq!(answer, nothing);
            }
        }
    }
    let listed = service.ask(&keeper, "GET /devices", "").await;
    let lock = service.ask(&keeper, "GET /devices/barnacle-bolt", "").await;
    assert_eq!(status(&lock), "200");
    assert_eq!(
        listed.lines().last().unwrap(),
        format!(r#"{{"devices":[{}]}}"#, lock.lines().last().unwrap())
    );
    assert!(!listed.contains("driftwood-door"));
    // A front end that skips the HTTP kind check still can't reach either device.
    let front = service.hub.front("keeper").unwrap();
    let fan = Order::Set(Setting::Fan {
        on: Some(true),
        speed: None,
    });
    assert_eq!(
        front.send("gull-fan", fan).await,
        Err(SendError::NoSuchDevice)
    );
    assert_eq!(
        front.pretend("driftwood-door", Pretend::Silent(true)),
        Err(SendError::NoSuchDevice)
    );
    let all = service.ask(&guest, "GET /devices", "").await;
    assert!(all.contains("gull-fan") && !all.contains("lock"), "{all}");
    let front = service.hub.front("guest").unwrap();
    assert!(
        front
            .devices()
            .iter()
            .all(|device| device.kind() != Kind::Lock)
    );
    let mut changes = front.changes();
    for _ in front.devices() {
        assert!(!matches!(changes.next().await.state, State::Lock(_)));
    }

    // Locking doesn't include unlocking or anything else.
    for (key, path, body, expected) in [
        (
            &mate,
            "PATCH /devices/barnacle-bolt",
            r#"{"state": "unlocked"}"#,
            "403",
        ),
        (
            &mate,
            "PATCH /devices/gull-fan",
            r#"{"state": {"on": true}}"#,
            "403",
        ),
        (
            &mate,
            "POST /pretend/barnacle-bolt",
            r#"{"bolt": "unlocked"}"#,
            "403",
        ),
        (&button, "GET /devices/gull-fan", "", "404"),
        (&button, "GET /changes", "", "403"),
        (
            &button,
            "PATCH /devices/barnacle-bolt",
            r#"{"state": "locked"}"#,
            "404",
        ),
    ] {
        assert_eq!(
            status(&service.ask(key, path, body).await),
            expected,
            "{path} {body}"
        );
    }

    let large = format!(r#"{{"state": "{}"}}"#, "x".repeat(5000));
    let answer = service
        .ask(&captain, "PATCH /devices/gull-fan", &large)
        .await;
    assert_eq!(status(&answer), "413");
}

#[test]
fn each_key_needs_a_list_of_known_devices() {
    let hash = KeyHash::of(&new_key().unwrap()).to_hex();
    let caller = format!("{EXAMPLE}\n[[callers]]\nname = \"guest\"\nkey_hash = \"{hash}\"\n");
    let accepts = |setting: &str| Settings::parse(&format!("{caller}{setting}")).is_ok();
    assert!(!accepts(""));
    assert!(!accepts(r#"devices = "everything""#));
    assert!(!accepts(r#"devices = ["gull-fan", "nothing-here"]"#));
    assert!(accepts("devices = []"));
}

#[test]
fn only_a_screen_with_a_key_can_unlock_with_a_pin() {
    let screen = |name: &str, may: &str| {
        let hash = KeyHash::of(name).to_hex();
        format!(
            "\n[[callers]]\nname = \"{name}\"\ndevices = \"all\"\nkey_hash = \"{hash}\"\nmay = [{may}]\n"
        )
    };
    let accepts = |settings: &str| Settings::parse(settings).is_ok();
    let good = r#""read", "lock", "unlock_with_pin""#;
    let house = EXAMPLE.to_owned() + &screen("wall", good);
    assert!(accepts(&house));
    assert!(!accepts(&house.replacen(
        "key_hash = ",
        "# key_hash = ",
        99
    )));
    let without = house.replacen("[pins]", "[[rooms]]", 1);
    assert!(without != house && !accepts(&without));
    for may in [
        r#""read", "unlock_with_pin""#,
        r#""read", "see_lock", "unlock_with_pin""#,
        r#""read", "lock", "unlock", "unlock_with_pin""#,
    ] {
        assert!(!accepts(&(EXAMPLE.to_owned() + &screen("wall", may))));
    }
    // The same for a garage door and an alarm. Each right is enough by itself.
    for own in ["open_garage_with_pin", "set_alarm"] {
        let house = EXAMPLE.to_owned() + &screen("wall", &format!(r#""read", "{own}""#));
        assert!(accepts(&house));
        assert!(!accepts(&house.replacen("[pins]", "[[rooms]]", 1)));
        assert!(!accepts(&house.replacen(
            "key_hash = ",
            "# key_hash = ",
            99
        )));
        for other in [r#""lock", "unlock""#, r#""check_passes""#] {
            let may = format!(r#""read", "{own}", {other}"#);
            assert!(!accepts(&(EXAMPLE.to_owned() + &screen("wall", &may))));
        }
        // Never for Apple Home.
        let apple = EXAMPLE.replacen(
            r#"may = ["read", "control", "lock"]"#,
            &format!(r#"may = ["read", "control", "lock", "{own}"]"#),
            1,
        );
        assert!(apple != EXAMPLE && !accepts(&apple));
    }
    let many = |many: usize| {
        let screens = (0..many).map(|it| screen(&format!("wall-{it}"), good));
        EXAMPLE.to_owned() + &screens.collect::<String>()
    };
    assert!(accepts(&many(16)) && !accepts(&many(17)));
}

/// Whoever types PINs never says whether a pass is good, and whoever says so can't get one.
#[test]
fn passes_are_for_screens_and_asking_about_them_is_for_somebody_else() {
    let accepts = |may: &str, more: &str| {
        let hash = KeyHash::of("den").to_hex();
        let key = format!("key_hash = \"{hash}\"");
        let house = |key: &str| {
            format!(
                "{EXAMPLE}\n[[callers]]\nname = \"den\"\ndevices = []\n{key}\nmay = [{may}{more}]\n"
            )
        };
        let with_key = house(&key);
        // Neither works without a key, or without PINs.
        let without_pins = with_key.replacen("[pins]", "[[rooms]]", 1);
        assert!(without_pins != with_key);
        for settings in [house(""), without_pins] {
            assert!(Settings::parse(&settings).is_err(), "{may}{more}");
        }
        Settings::parse(&with_key).is_ok()
    };
    let checks = r#""read", "lock", "check_passes""#;
    assert!(accepts(checks, "") && !accepts(checks, r#", "unlock""#));
    for right in ["cameras_with_pin", "wall_with_pin", "family_with_pin"] {
        let right = format!("\"{right}\"");
        // It needs no lock.
        assert!(accepts(&right, ""));
        assert!(!accepts(&right, r#", "check_passes""#));
        assert!(!accepts(&right, r#", "read", "lock", "unlock""#));
    }
    let with_pin = r#""read", "lock", "unlock_with_pin""#;
    assert!(accepts(with_pin, "") && !accepts(with_pin, r#", "check_passes""#));

    // They have the same places as those who unlock.
    let screens = |many: usize| {
        let screens = (0..many).map(|it| {
            let hash = KeyHash::of(&format!("den-{it}")).to_hex();
            let may = [with_pin, r#""cameras_with_pin""#][it % 2];
            format!("\n[[callers]]\nname = \"den-{it}\"\ndevices = []\nkey_hash = \"{hash}\"\nmay = [{may}]\n")
        });
        Settings::parse(&(EXAMPLE.to_owned() + &screens.collect::<String>())).is_ok()
    };
    assert!(screens(16) && !screens(17));
}

#[tokio::test]
async fn a_lock_names_its_own_sensor_and_only_to_whoever_may_see_it() {
    let [captain, bolts, porter] = std::array::from_fn(|_| new_key().unwrap());
    let service = Service::start_in(
        TWO_DOORS,
        &[
            ("captain", &captain, EVERYTHING, ALL),
            (
                "bolts",
                &bolts,
                r#"["read", "lock"]"#,
                r#"["mussel-bolt", "urchin-bolt"]"#,
            ),
            (
                "porter",
                &porter,
                r#"["read", "see_lock"]"#,
                r#"["mussel-bolt", "urchin-bolt", "urchin-door"]"#,
            ),
        ],
    )
    .await;
    for (name, key, mussel, urchin) in [
        (
            "captain",
            &captain,
            Some("mussel-door"),
            Some("urchin-door"),
        ),
        ("bolts", &bolts, None, None),
        ("porter", &porter, None, Some("urchin-door")),
    ] {
        let own = |lock: &str| {
            if lock == "mussel-bolt" {
                mussel
            } else {
                urchin
            }
        };
        // In the first list, where both locks are known, and in each change after it.
        service.ready().await;
        let front = service.hub.front(name).unwrap();
        let mut changes = front.changes();
        for lock in ["mussel-bolt", "urchin-bolt"] {
            let captain = service.hub.front("captain").unwrap();
            captain.pretend(lock, Pretend::Connected(false)).unwrap();
        }
        let mut lost = [false; 2];
        while lost != [true; 2] {
            let device = changes.next().await;
            let is_lock = device.kind() == Kind::Lock;
            let door = if is_lock { own(&device.name) } else { None };
            assert_eq!(device.door.as_deref(), door, "{name}: {device:?}");
            if is_lock && device.state.is_unknown() {
                lost[usize::from(&*device.name == "urchin-bolt")] = true;
            }
        }
        // Over the network, in the list and one by one.
        let all = service.ask(key, "GET /devices", "").await;
        for lock in ["mussel-bolt", "urchin-bolt"] {
            let one = service.ask(key, &format!("GET /devices/{lock}"), "").await;
            let one = one.lines().last().unwrap();
            assert!(all.contains(one), "{name}: {one} {all}");
            match own(lock) {
                Some(door) => assert!(one.contains(&format!(r#""door":"{door}""#)), "{one}"),
                None => assert!(!one.contains("-door"), "{name}: {one}"),
            }
        }
        for lock in ["mussel-bolt", "urchin-bolt"] {
            let captain = service.hub.front("captain").unwrap();
            captain.pretend(lock, Pretend::Connected(true)).unwrap();
        }
    }

    // With one sensor for two locks, a door could look closed that isn't.
    assert!(Settings::parse(TWO_DOORS).is_ok());
    let shared = TWO_DOORS.replace("door = \"urchin-door\"", "door = \"mussel-door\"");
    assert!(shared != TWO_DOORS && Settings::parse(&shared).is_err());
}

#[test]
fn refuses_settings_that_make_no_sense() {
    assert!(Settings::parse(EXAMPLE).is_ok());
    for (from, to) in [
        ("127.0.0.1:7117", "0.0.0.0:7117"),
        ("127.0.0.1:7117", "192.0.2.7:7117"),
        ("delay_minutes = 10", "delay_minutes = 0"),
        ("delay_minutes = 10", "delay_minutes = 100000"),
        ("delay_minutes = 10", "delay_minutes = 10\ndelay_hours = 1"),
        // With a lock, somebody has to hear that it isn't locked, and in time.
        ("alert_after_minutes = 130", "alert_after_minutes = 19"),
        ("alert_after_minutes = 130", "alert_after_minutes = 716"),
        ("kind = \"fan\"", "kind = \"fan\"\npretend = true"),
        // Nobody is to think that a garage door is closed or an alarm off when it only says nothing.
        (
            "kind = \"garage\"\nsilent_after_minutes = 5",
            "kind = \"garage\"",
        ),
        (
            "kind = \"alarm\"\nsilent_after_minutes = 5",
            "kind = \"alarm\"",
        ),
        // Apple Home shows neither.
        ("kind = \"garage\"", "kind = \"garage\"\nhomekit_id = 20"),
        ("kind = \"alarm\"", "kind = \"alarm\"\nhomekit_id = 20"),
        // No rule gives them an order.
        ("lock = \"barnacle-bolt\"", "lock = \"pelican-garage\""),
        ("plug = \"whale-kettle\"", "plug = \"foghorn-alarm\""),
        ("devices = [\"gull-fan\"", "devices = [\"pelican-garage\""),
        ("devices = [\"gull-fan\"", "devices = [\"foghorn-alarm\""),
        (
            "devices = [\"whale-kettle\"",
            "devices = [\"foghorn-alarm\"",
        ),
        ("lock = \"barnacle-bolt\"", "lock = \"barnacle-blot\""),
        ("lock = \"barnacle-bolt\"", "lock = \"driftwood-door\""),
        ("door = \"driftwood-door\"", "door = \"gull-fan\""),
        ("silent_after_minutes = 5", "silent_after_minutes = 0"),
        ("devices = [\"gull-fan\"", "devices = [\"seagull-fan\""),
        ("at = \"10:30\"", "at = \"25:30\""),
        // Never a lock or a sensor.
        (
            "devices = [\"whale-kettle\"",
            "devices = [\"barnacle-bolt\"",
        ),
        ("devices = [\"gull-fan\"", "devices = [\"barnacle-bolt\""),
        ("devices = [\"gull-fan\"", "devices = [\"driftwood-door\""),
        ("devices = [\"gull-fan\"", "devices = [\"kelp-sink\""),
        ("days = [\"mon\"", "days = [\"mon\", \"mon\""),
        (
            "days = [\"mon\", \"tue\", \"wed\", \"thu\", \"fri\"]",
            "days = []",
        ),
        // On and off at the same time, or nearly.
        ("at = \"07:20\"", "at = \"06:40\""),
        ("at = \"07:20\"", "at = \"06:49\""),
        // A plug that heats again.
        ("plug = \"whale-kettle\"", "plug = \"gull-fan\""),
        ("plug = \"whale-kettle\"", "plug = \"barnacle-bolt\""),
        ("plug = \"whale-kettle\"", "plug = \"nothing-here\""),
        ("has_meter = true\n\n", "\n"),
        ("homekit_id = 6\n", "homekit_id = 6\nhas_meter = true\n"),
        ("watts = 700", "watts = 0"),
        ("watts = 700", "watts = 70000"),
        ("seconds = 20", "seconds = 0"),
        ("after_minutes = 25", "after_minutes = 0"),
        ("name = \"kettle-again\"", "name = \"kettle-on\""),
        (
            "[[heats_again]]\n",
            "[[heats_again]]\nname = \"kettle-more\"\nplug = \"whale-kettle\"\nwatts = 700\nseconds = 20\nafter_minutes = 25\n[[heats_again]]\n",
        ),
        // On for too long.
        ("device = \"whale-kettle\"", "device = \"barnacle-bolt\""),
        ("device = \"whale-kettle\"", "device = \"pelican-garage\""),
        ("device = \"whale-kettle\"", "device = \"foghorn-alarm\""),
        ("device = \"whale-kettle\"", "device = \"kelp-sink\""),
        ("device = \"whale-kettle\"", "device = \"nothing-here\""),
        ("after_minutes = 90", "after_minutes = 4"),
        ("after_minutes = 90", "after_minutes = 1441"),
        ("name = \"kettle-forgotten\"", "name = \"kettle-again\""),
        (
            "[[on_too_long]]\n",
            "[[on_too_long]]\nname = \"kettle-more\"\ndevice = \"whale-kettle\"\nafter_minutes = 90\n[[on_too_long]]\n",
        ),
        // On without an off later that day.
        ("at = \"07:20\"", "at = \"06:20\""),
        (
            "at = \"07:20\"",
            "at = \"07:20\"\ndays = [\"mon\", \"tue\", \"wed\", \"thu\"]",
        ),
        (
            "at = \"07:20\"\nturn = \"off\"",
            "at = \"07:20\"\nturn = \"on\"",
        ),
        ("Atlantic/Azores", "Atlantic/Atlantis"),
        ("time_zone = \"Atlantic/Azores\"\n", ""),
        ("at = \"10:30\"", "at = \"23:51\""),
        ("name = \"mermaid-fan\"", "name = \"gull-fan\""),
        ("name = \"mermaid-fan\"", "name = \"Mermaid Fan\""),
        ("label = \"Ceiling fan\"", r#"label = "Fan\nLamp""#),
        ("room = \"Hall\"", r#"room = "Hall\u0007""#),
        ("127.0.0.1:7118", "0.0.0.0:7118"),
        ("127.0.0.1:7118", "192.0.2.7:7118"),
        ("kind = \"fan\"", "kind = \"fan\"\ndimmable = false"),
        ("homekit_id = 3", "homekit_id = 2"),
        ("homekit_id = 2", "homekit_id = 1"),
        ("caller = \"homekit\"", "caller = \"nobody\""),
        ("silent_after_minutes = 60", ""),
        // A key never crosses a network in the clear.
        (
            "# [warnings]\n# send_to = \"http://127.0.0.1:7140/tide-cottage\"\n# key_file = \"data/warnings-key\"\n# still_here_file",
            "[warnings]\nsend_to = \"http://192.0.2.7/tide-cottage\"\nkey_file = \"data/warnings-key\"\nstill_here_file",
        ),
        (
            "may = [\"read\", \"control\", \"lock\"]",
            "may = [\"read\", \"control\"]",
        ),
        (
            "may = [\"read\", \"control\", \"lock\"]",
            "may = [\"read\", \"unlock\"]",
        ),
        (
            "may = [\"read\", \"control\", \"lock\"]",
            "may = [\"read\", \"control\", \"lock\"]\ndevices = \"all\"\nkey_hash = \"captain\"",
        ),
    ] {
        let changed = EXAMPLE.replacen(from, to, 1);
        assert_ne!(changed, EXAMPLE, "{from}");
        assert!(Settings::parse(&changed).is_err(), "{to}");
    }
}

/// A real lock would quietly be a pretend one, because there is no driver for it.
#[test]
fn only_a_pretend_lock_works_with_warnings_or_without() {
    let warnings = "[warnings]\nsend_to = \"https://phone.example/tide-cottage\"\nkey_file = \"key\"\nstill_here_file = \"here\"\n";
    let why = |settings: &str| Settings::parse(settings).err().map(|why| why.to_string());
    let real = EXAMPLE.replace("pretend = true\n", "");
    assert!(why(&real).unwrap().contains("[warnings]"));
    let real = format!("{real}\n{warnings}");
    assert!(why(&real).unwrap().contains("no driver"));
    assert_eq!(why(&format!("{EXAMPLE}\n{warnings}")), None);
}

/// The same for a garage door and an alarm: not without `pretend`, and not on a radio or a Bond.
#[test]
fn only_a_pretend_garage_door_and_a_pretend_alarm_work() {
    let house = |kind: &str, more: &str, rest: &str| {
        Settings::parse(&format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [{{ name = "sea-thing", kind = "{kind}", silent_after_minutes = 5{more} }}]
            {rest}
            "#
        ))
    };
    let mqtt = |program: &str| {
        format!(
            "[mqtt]\naddress = \"192.0.2.20\"\nuser = \"house\"\npassword_file = \"here\"\n{program}\n"
        )
    };
    let radios = [
        (
            r#", zigbee = "sea-thing""#,
            mqtt(r#"zigbee2mqtt = "zigbee2mqtt""#),
        ),
        (
            r#", zwave = "sea-thing/value""#,
            mqtt(r#"zwave = { prefix = "zwave", name = "cottage" }"#),
        ),
    ];
    let bond = |what: &str| {
        format!(
            "[[bonds]]\nname = \"sea-bond\"\naddress = \"192.0.2.10\"\ndevice = \"0123abcd\"\n\
             token_file = \"here\"\n{what} = \"sea-thing\"\n"
        )
    };
    for kind in ["garage", "alarm"] {
        let pretend = ", pretend = true";
        assert!(house(kind, pretend, "").is_ok());
        let real = house(kind, "", "").err().unwrap().to_string();
        assert!(real.contains("no driver"), "{real}");
        for (radio, mqtt) in &radios {
            for pretend in ["", pretend] {
                assert!(house(kind, &format!("{pretend}{radio}"), mqtt).is_err());
            }
        }
        for what in ["fan", "light"] {
            assert!(house(kind, pretend, &bond(what)).is_err());
        }
        let alert = format!("{pretend}, alert_after_minutes = 130");
        assert!(house(kind, &alert, "").is_err());
    }
    // The same radio and the same Bond work for what they are for.
    for works in [
        house("plug", radios[0].0, &radios[0].1),
        house("plug", radios[1].0, &radios[1].1),
        house("fan", "", &bond("fan")),
    ] {
        assert_eq!(works.err().map(|why| why.to_string()), None);
    }
}

/// Neither is there for a key without the right to see it, on any way.
#[tokio::test]
async fn a_garage_door_and_an_alarm_are_hidden_like_the_lock() {
    let [captain, watch, mate] = std::array::from_fn(|_| new_key().unwrap());
    let service = Service::start(&[
        ("captain", &captain, EVERYTHING, ALL),
        (
            "watch",
            &watch,
            r#"["read", "see_garage", "see_alarm", "pretend"]"#,
            ALL,
        ),
        ("mate", &mate, r#"["read", "see_garage"]"#, ALL),
    ])
    .await;
    service.ready().await;
    let names = ["pelican-garage", "foghorn-alarm"];
    for (name, key) in [
        (names[0], &captain),
        (names[1], &captain),
        (names[1], &mate),
    ] {
        for (request, body) in [
            ("GET /devices/{}", ""),
            ("PATCH /devices/{}", ""),
            ("PATCH /devices/{}", r#"{"state": "open"}"#),
            ("PATCH /devices/{}", r#"{"state": "on"}"#),
            ("PATCH /devices/{}", r#"{"state": "off"}"#),
            (
                "PATCH /devices/{}",
                r#"{"state": "open", "ticket": "0123456789abcdef0123456789abcdef", "pin": "407162"}"#,
            ),
            ("POST /devices/{}/ticket", ""),
            ("POST /pretend/{}", r#"{"garage": "closed"}"#),
            ("POST /pretend/{}", r#"{"alarm": "ringing"}"#),
        ] {
            let hidden = service.ask(key, &request.replace("{}", name), body).await;
            let nothing = request.replace("{}", "nothing-here");
            assert_eq!(hidden, service.ask(key, &nothing, body).await);
            assert_eq!(status(&hidden), "404", "{request} {body}");
        }
    }
    let listed = service.ask(&captain, "GET /devices", "").await;
    assert!(names.iter().all(|name| !listed.contains(name)), "{listed}");
    let listed = service.ask(&mate, "GET /devices", "").await;
    assert!(listed.contains(names[0]) && !listed.contains(names[1]));
    // Nor does anybody hear that something changed there.
    let mut hears = service.hub.front("captain").unwrap().changes();
    for _ in service.hub.front("captain").unwrap().devices() {
        hears.next().await;
    }
    let mut sees = service.hub.front("watch").unwrap().changes();
    for _ in service.hub.front("watch").unwrap().devices() {
        sees.next().await;
    }
    for name in names {
        // Unplugged, it is unknown at once.
        let path = format!("POST /pretend/{name}");
        let answer = service.ask(&watch, &path, r#"{"connected": false}"#).await;
        assert_eq!(status(&answer), "204", "{answer}");
        while &*sees.next().await.name != name {}
        let shown = service
            .ask(&watch, &format!("GET /devices/{name}"), "")
            .await;
        assert!(shown.contains(r#""state":"unknown""#), "{shown}");
    }
    let heard = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            let name = hears.next().await.name;
            if names.contains(&&*name) {
                return name;
            }
        }
    });
    assert!(heard.await.is_err());

    // Whoever only sees them gives no order, and playing the world opens nothing and turns nothing off.
    for (name, body) in [
        (names[0], r#"{"state": "open"}"#),
        (names[1], r#"{"state": "on"}"#),
        (names[1], r#"{"state": "off"}"#),
    ] {
        let path = format!("PATCH /devices/{name}");
        let answer = service.ask(&watch, &path, body).await;
        assert_eq!(status(&answer), "403", "{answer}");
    }
    for (name, body) in [
        (names[0], r#"{"garage": "open"}"#),
        (names[1], r#"{"alarm": "off"}"#),
        (names[1], r#"{"alarm": "on"}"#),
    ] {
        let path = format!("POST /pretend/{name}");
        let answer = service.ask(&watch, &path, body).await;
        assert_eq!(status(&answer), "400", "{answer}");
    }
    // A slow driver is only for these two.
    let slow = r#"{"slow_seconds": 5}"#;
    let answer = service.ask(&captain, "POST /pretend/barnacle-bolt", slow);
    assert_eq!(status(&answer.await), "400");
    let front = service.hub.front("captain").unwrap();
    for (name, goal) in [(names[0], Goal::GarageOpen), (names[1], Goal::AlarmOff)] {
        let sent = front.send(name, Order::Reach(goal)).await;
        assert_eq!(sent, Err(SendError::NoSuchDevice));
    }
}

/// A lock or a sensor that is silent is believed for a while, and that counts too.
#[test]
fn the_longest_time_until_somebody_hears_is_twelve_hours() {
    let is_fine = |alert: &str, delay: u32, lock: u32, door: u32| {
        Settings::parse(&format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [
                {{ name = "sea-door", kind = "door", silent_after_minutes = {door} }},
                {{ name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = {lock}, pretend = true{alert} }},
            ]
            auto_lock = [{{ lock = "sea-bolt", delay_minutes = {delay} }}]
            "#
        ))
        .is_ok()
    };
    let after_700 = ", alert_after_minutes = 700";
    assert!(is_fine(after_700, 10, 20, 20));
    assert!(!is_fine(after_700, 10, 21, 20) && !is_fine(after_700, 10, 20, 21));
    // Without it, it is the delay and two hours.
    assert!(is_fine("", 240, 5, 360) && !is_fine("", 240, 5, 361));
}

/// So no order waits.
#[tokio::test]
async fn a_connection_too_many_is_closed_at_once() {
    let captain = new_key().unwrap();
    let service = Service::start(&[("captain", &captain, r#"["read"]"#, ALL)]).await;
    let mut idle = Vec::new();
    for _ in 0..32 {
        idle.push(TcpStream::connect(service.address).await.unwrap());
    }
    let mut one_more = TcpStream::connect(service.address).await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(2), one_more.read_u8()).await;
    assert!(closed.unwrap().is_err());
    // As soon as there is room, it answers again.
    drop(idle);
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut stream = TcpStream::connect(service.address).await.unwrap();
        let _ = stream
            .write_all(b"GET /devices HTTP/1.1\r\nhost: house\r\n\r\n")
            .await;
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        if status(&answer) == "401" {
            return;
        }
    }
    panic!("it never answered again");
}

#[test]
fn a_mistake_about_a_tv_is_refused() {
    let part = EXAMPLE.split_once("# [screen_time]\n").unwrap().1;
    let part = part.split_once("\n\n").unwrap().0.replace("# ", "");
    let part = part.replace("\n#\n", "\n");
    let is_fine =
        |part: &str| Settings::parse(&format!("{EXAMPLE}\n[screen_time]\n{part}")).is_ok();
    assert!(is_fine(&part));
    let no_tvs = part.split_once("[[").unwrap().0;
    assert!(!is_fine(no_tvs));
    for (from, to) in [
        // The key never crosses a network in the clear.
        ("http://127.0.0.1:7160", "http://192.0.2.7"),
        ("grotto-tv\"\nid", "lagoon-tv\"\nid"),
        // Two with one `id` could overtake each other.
        ("media_player.grotto", "media_player.lagoon"),
        ("media_player.grotto", " "),
        ("name = \"grotto-tv\"", "name = \"Grotto TV\""),
        ("pretend_file = \"data/grotto-tv\"", ""),
        ("pretend_file = \"data/grotto-tv\"", "homekit_id = 20"),
    ] {
        let changed = part.replacen(from, to, 1);
        assert_ne!(changed, part, "{from}");
        assert!(!is_fine(&changed), "{to}");
    }

    let apple = "apple_tv = '192.0.2.20'\nkeys_file = 'data/tv-keys'";
    let google = "google_tv = '192.0.2.21'";
    let pair = part.replace("pretend_file = \"data/lagoon-tv\"", apple);
    let works = |source: &str| is_fine(&pair.replace("pretend_file = \"data/grotto-tv\"", source));
    assert!(works(google));
    for source in [
        "keys_file = 'keys'",
        "apple_tv = '192.0.2.21'",
        "pretend_file = 'tv'\nkeys_file = 'keys'",
        "google_tv = '192.0.2.21'\nkeys_file = 'keys'",
        "pretend_file = 'tv'\ngoogle_tv = '192.0.2.21'",
        "pretend_file = 'tv'\napple_tv = '192.0.2.21'\nkeys_file = 'keys'",
        "google_tv = '192.0.2.21'\napple_tv = '192.0.2.22'\nkeys_file = 'keys'",
        "google_tv = '192.0.2.20'",
        "google_tv = '::ffff:192.0.2.20'",
        "google_tv = 'tv.example'",
        "apple_tv = '127.0.0.1:1234'\nkeys_file = 'keys'",
        "google_tv = '127.0.0.1:8009'",
        "google_tv = '0.0.0.0'",
        "google_tv = '::'",
        "google_tv = 'ff02::1'",
        "google_tv = '224.0.0.1'",
        "google_tv = '255.255.255.255'",
        "google_tv = '::ffff:255.255.255.255'",
    ] {
        assert!(!works(source), "{source}");
    }
}

#[test]
fn a_plug_that_goes_on_needs_an_off_that_always_comes() {
    let is_fine = |zone: &str, off: &str, kind: &str| {
        let settings = format!(
            r#"
            listen = "127.0.0.1:0"
            time_zone = "{zone}"
            devices = [{{ name = "sea-heater", kind = "{kind}" }}]
            timed = [
                {{ name = "sea-on", at = "00:00", turn = "on", devices = ["sea-heater"] }},
                {{ name = "sea-off", at = "{off}", turn = "off", devices = ["sea-heater"] }},
            ]
            "#
        );
        Settings::parse(&settings).is_ok()
    };
    // In spring, the clock there goes from 2:00 to 3:00.
    for (off, fine) in [
        ("01:59", true),
        ("02:00", false),
        ("02:50", false),
        ("02:51", true),
        ("03:00", true),
    ] {
        assert_eq!(is_fine("America/Halifax", off, "plug"), fine, "{off}");
        assert!(is_fine("America/Halifax", off, "fan"));
        assert!(is_fine("UTC", off, "plug"));
    }
}

#[test]
fn files_count_from_the_folder_of_the_settings() {
    let folder = std::env::temp_dir().join(format!("house-settings-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("house.toml");
    std::fs::write(&path, EXAMPLE).unwrap();
    let apple = Settings::read(&path).unwrap().apple.unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(apple.setup_code_file(), folder.join("data/setup-code"));
}

#[test]
fn others_reach_the_bridge_only_on_purpose_and_never_a_lock() {
    let reach = |listen: &str, without: &[&str]| {
        let on = format!("listen = \"{listen}\"\nannounce_on = \"eth0\"");
        let mut settings = EXAMPLE.replacen("listen = \"127.0.0.1:7118\"", &on, 1);
        for line in without {
            settings = settings.replacen(line, "", 1);
        }
        assert_ne!(settings, EXAMPLE);
        Settings::parse(&settings).is_ok()
    };
    let others = [7, 8, 9, 10].map(|id| format!("homekit_id = {id}\n"));
    let [plug, door, lock, leak] = others.each_ref().map(String::as_str);
    assert!(reach("192.0.2.7:7118", &[plug, door, lock, leak]));
    assert!(!reach("192.0.2.7:7118", &[plug, door, leak]));
    assert!(!reach("192.0.2.7:7118", &[plug, lock, leak]));
    assert!(!reach("192.0.2.7:7118", &[door, lock, leak]));
    assert!(!reach("192.0.2.7:7118", &[plug, door, lock]));
    for listen in [
        "0.0.0.0:7118",
        "127.0.0.1:7118",
        "9.9.9.9:7118",
        "[::]:7118",
    ] {
        assert!(!reach(listen, &[plug, door, lock, leak]), "{listen}");
    }
}

/// Only this computer hears it.
#[test]
fn the_announcer_has_little_memory_and_ends_with_the_service() {
    let network = if cfg!(target_os = "linux") {
        "lo"
    } else {
        "lo0"
    };
    let mut announcer = Command::new(env!("CARGO_BIN_EXE_house"))
        .args(["announce", network])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let bridge = r#"{"name":"Tide Cottage","address":"127.0.0.1","port":7118,
        "device_id":"02:00:00:00:00:07","config_number":1,"paired":false}"#;
    let mut to = announcer.stdin.take().unwrap();
    writeln!(to, "{}", bridge.replace('\n', "")).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(announcer.try_wait().unwrap().is_none());
    if cfg!(target_os = "linux") {
        let limits = std::fs::read_to_string(format!("/proc/{}/limits", announcer.id())).unwrap();
        let data = limits
            .lines()
            .find(|line| line.starts_with("Max data size"));
        assert!(data.unwrap().contains(" 33554432 "), "{data:?}");
    }
    drop(to);
    let asked = Instant::now();
    while announcer.try_wait().unwrap().is_none() {
        assert!(asked.elapsed() < Duration::from_secs(5), "it doesn't end");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(announcer.wait().unwrap().success());
}
