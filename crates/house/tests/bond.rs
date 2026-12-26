//! The program itself with a Bond: which settings it refuses, and that a token stays secret.

#![allow(clippy::indexing_slicing, clippy::unwrap_used)]

use std::fs::{self, Permissions};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::time::Duration;

use house::{Hub, Settings};
use pretend_bond::PretendBond;

#[path = "../examples/pretend-bond.rs"]
mod pretend_bond;

const SETTINGS: &str = r#"
listen = "127.0.0.1:0"
devices = [
    { name = "sea-fan", kind = "fan" },
    { name = "moon-fan", kind = "fan" },
    { name = "sea-lamp", kind = "light", dimmable = true },
]
[[bonds]]
name = "sea-bond"
address = "192.0.2.10"
device = "0123abcd"
token_file = "/nowhere/token"
fan = "sea-fan"
light = "sea-lamp"
[[bonds]]
name = "moon-bond"
address = "192.0.2.11"
device = "0123abcd"
token_file = "/nowhere/token"
fan = "moon-fan"
"#;

#[test]
fn refuses_settings_that_make_no_sense() {
    assert!(Settings::parse(SETTINGS).is_ok());
    for (from, to) in [
        ("192.0.2.10", "192.0.2.11"),
        ("192.0.2.10", "8.8.8.8"),
        ("192.0.2.10", "255.255.255.255"),
        ("192.0.2.10", "sea-bond.local"),
        ("\"0123abcd\"", "\"../../sys\""),
        ("\"0123abcd\"", "\"\""),
        ("fan = \"sea-fan\"", "fan = \"sea-lamp\""),
        ("fan = \"sea-fan\"", "fan = \"moon-fan\""),
        ("fan = \"moon-fan\"", ""),
        (", dimmable = true", ""),
        ("token_file = \"/nowhere/token\"", "token = \"secret\""),
    ] {
        let changed = SETTINGS.replacen(from, to, 1);
        assert_ne!(changed, SETTINGS, "{from}");
        assert!(Settings::parse(&changed).is_err(), "{to}");
    }
}

#[tokio::test]
async fn a_token_is_never_said() {
    const TOKEN: &str = "made-up-and-secret";
    let file = std::env::temp_dir().join(format!("house-token-{}", std::process::id()));
    let settings = |address: &str| {
        let settings = SETTINGS.replace("/nowhere/token", file.to_str().unwrap());
        settings.replace("192.0.2.10", address)
    };
    let refused = |text: &str, mode| {
        fs::write(&file, text).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
        let settings = Settings::parse(&settings("192.0.2.10")).unwrap();
        let error = Hub::start(settings).err().unwrap();
        assert!(!format!("{error} {error:?}").contains(TOKEN), "{error}");
    };
    refused(TOKEN, 0o644);
    refused(&format!("{TOKEN} {TOKEN}"), 0o600);
    refused("", 0o600);

    // The program, with a token that this Bond refuses.
    fs::write(&file, TOKEN).unwrap();
    let bond = PretendBond::start(0, "0123abcd", "another-token").await;
    let house = file.with_extension("toml");
    // Without the second Bond: nothing here talks to another computer.
    let all = settings(&bond.address.to_string());
    let one = all.rfind("[[bonds]]").unwrap();
    fs::write(&house, &all[..one]).unwrap();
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
    assert!(said.contains("sea-bond: it refuses the token"), "{said}");
    assert!(!said.contains(TOKEN), "{said}");
}
