//! The program itself with a radio: which settings it refuses, and that the password stays secret.

#![allow(clippy::indexing_slicing, clippy::unwrap_used)]

use std::fs::{self, Permissions};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::time::Duration;

use house::{Hub, Settings};
use pretend_radio::PretendRadio;

#[path = "../examples/pretend-radio.rs"]
mod pretend_radio;

const SETTINGS: &str = r#"
listen = "127.0.0.1:0"
devices = [
    { name = "sea-lamp", kind = "light", dimmable = true, zigbee = "sea lamp" },
    { name = "sea-plug", kind = "plug", zigbee = "sea plug" },
    { name = "sea-window", kind = "door", silent_after_minutes = 60, zigbee = "sea-window" },
    { name = "sea-sink", kind = "leak", silent_after_minutes = 60, zigbee = "sea-sink" },
    { name = "sea-door", kind = "door", silent_after_minutes = 5 },
    { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true },
    { name = "sea-fan", kind = "fan" },
]
[mqtt]
address = "192.0.2.20"
user = "house"
password_file = "/nowhere/password"
zigbee2mqtt = "zigbee2mqtt"
"#;

#[test]
fn refuses_settings_that_make_no_sense_or_reach_too_far() {
    assert!(Settings::parse(SETTINGS).is_ok());
    let changed = |from: &str, to: &str| {
        let changed = SETTINGS.replacen(from, to, 1);
        assert_ne!(changed, SETTINGS, "{from}");
        assert!(Settings::parse(&changed).is_err(), "{to}");
    };
    // A lock, and the door that it depends on.
    changed(
        "silent_after_minutes = 5 }",
        "silent_after_minutes = 5, zigbee = \"door\" }",
    );
    changed(
        "door = \"sea-door\", silent_after_minutes = 5",
        "door = \"sea-door\", silent_after_minutes = 5, zigbee = \"bolt\"",
    );
    changed("door = \"sea-door\"", "door = \"sea-window\"");
    // More than one device, or something that isn't one.
    let names = [
        "+",
        "#",
        "hall/+",
        "hall/#",
        "hall/plug",
        "$SYS",
        "$SYS/x",
        "",
        "/",
        "/hall",
        "hall/",
        "bridge",
        "bridge/request/restart",
        "bridge/state",
        "hall/bridge/x",
        "_CLIENTS",
        "_CLIENTS/x",
        "driver",
        "x/_CLIENTS/y",
        "bolt/set",
        "bolt/set/state",
        "bolt/get",
        "availability",
        "a\\u0000b",
        "a\\nb",
    ];
    for name in names {
        changed("zigbee = \"sea plug\"", &format!("zigbee = \"{name}\""));
    }
    for base in names.into_iter().filter(|name| *name != "hall/plug") {
        let base = format!("zigbee2mqtt = \"{base}\"");
        changed("zigbee2mqtt = \"zigbee2mqtt\"", &base);
    }
    changed("sea plug", &"x".repeat(300));
    changed("sea plug", "sea lamp");
    changed("kind = \"fan\"", "kind = \"fan\", zigbee = \"fan\"");
    changed("dimmable = true, ", "");
    changed(
        "zigbee = \"sea plug\"",
        "zigbee = \"plug\", zwave = \"plug/on\"",
    );
    changed("zigbee = \"sea plug\"", "zwave = \"plug/on\"");
    changed("192.0.2.20", "8.8.8.8");
    changed("192.0.2.20", "sea-broker.local");
    changed("user = \"house\"", "user = \"\"");
    changed(
        "password_file = \"/nowhere/password\"",
        "password = \"secret\"",
    );
    changed("[mqtt]", "[warnings]");
    let none = SETTINGS.lines().filter(|line| !line.contains("zigbee ="));
    assert!(Settings::parse(&none.collect::<Vec<_>>().join("\n")).is_err());
}

#[test]
fn refuses_what_isnt_one_value_of_one_device_on_z_wave() {
    let settings = SETTINGS
        .replace("zigbee = \"sea plug\"", "zwave = \"sea-plug/on\"")
        .replace("zigbee = \"sea-sink\"", "zwave = \"sea-sink/water\"");
    let settings = format!("{settings}zwave = {{ prefix = \"zwave\", name = \"sea\" }}\n");
    assert!(Settings::parse(&settings).is_ok());
    let changed = |from: &str, to: &str| {
        let changed = settings.replacen(from, to, 1);
        assert_ne!(changed, settings, "{from}");
        assert!(Settings::parse(&changed).is_err(), "{to}");
    };
    for topic in [
        "sea-plug",
        "+/on",
        "#",
        "sea-plug/#",
        "sea-plug/",
        "/on",
        "sea-plug/on/set",
        "set/on",
        "sea-plug/set",
        "sea-bolt/98/0/targetMode",
        "sea-bolt/door_lock/endpoint_0/targetMode",
        "_CLIENTS/ZWAVE_GATEWAY-sea/api/writeValue",
        "_CLIENTS/ZWAVE_GATEWAY-sea",
        "driver/status",
        "sea-plug/status",
        "sea-plug/lastActive",
        "null",
        "$SYS/broker",
        "sea-sink/water",
    ] {
        changed("sea-plug/on", topic);
    }
    for prefix in ["", "#", "_CLIENTS", "zigbee2mqtt", "zigbee2mqtt/x", "$SYS"] {
        changed("prefix = \"zwave\"", &format!("prefix = \"{prefix}\""));
    }
    for name in ["", "+", "sea/api", "sea/#", "a b"] {
        changed("name = \"sea\" }", &format!("name = \"{name}\" }}"));
    }
    changed(
        "silent_after_minutes = 5 }",
        "silent_after_minutes = 5, zwave = \"door/open\" }",
    );
    changed(
        "door = \"sea-door\", silent_after_minutes = 5",
        "door = \"sea-door\", silent_after_minutes = 5, zwave = \"bolt/mode\"",
    );
    changed("zwave = { prefix = \"zwave\", name = \"sea\" }", "");
}

#[tokio::test]
async fn a_password_is_never_said() {
    const PASSWORD: &str = "made-up-and-secret";
    let file = std::env::temp_dir().join(format!("house-password-{}", std::process::id()));
    let settings = SETTINGS.replace("/nowhere/password", file.to_str().unwrap());
    fs::write(&file, PASSWORD).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
    let error = Hub::start(Settings::parse(&settings).unwrap())
        .err()
        .unwrap();
    assert!(!format!("{error} {error:?}").contains(PASSWORD), "{error}");

    // The program, with a password that this broker refuses.
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    let radio = PretendRadio::start(0, "house", "another-one").await;
    let house = file.with_extension("toml");
    fs::write(
        &house,
        settings.replace("192.0.2.20", &radio.address.to_string()),
    )
    .unwrap();
    let mut running = Command::new(env!("CARGO_BIN_EXE_house"))
        .arg("run")
        .arg(&house)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    running.kill().unwrap();
    let mut said = String::new();
    let mut errors = running.stderr.take().unwrap();
    errors.read_to_string(&mut said).unwrap();
    running.wait().unwrap();
    for file in [file, house] {
        fs::remove_file(file).unwrap();
    }
    let refused = "mqtt: it refuses the user or the password";
    assert!(said.contains(refused), "{said}");
    assert!(!said.contains(PASSWORD), "{said}");
}
