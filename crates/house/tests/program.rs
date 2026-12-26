//! The real program, started like a service manager would.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead as _, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

#[test]
fn it_runs_the_rules() {
    let path = std::env::temp_dir().join(format!("house-program-{}.toml", std::process::id()));
    // The rule can't start in the last ten minutes of a day, so then it lives somewhere else.
    let utc = ZonedDateTime::new(Timestamp::now(), TimeZone::UTC);
    let zone = if utc.hour() == 23 { "Etc/GMT+3" } else { "UTC" };
    let now = utc.in_tz(zone).unwrap().strftime("%H:%M");
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [{{ name = "sea-fan", kind = "fan" }}]
        morning_fans = {{ at = "{now}", time_zone = "{zone}", fans = ["sea-fan"] }}
        "#
    );
    std::fs::write(&path, settings).unwrap();
    let mut house = Command::new(env!("CARGO_BIN_EXE_house"))
        .arg("run")
        .arg(&path)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The pretend fan is on at first.
    let log = BufReader::new(house.stderr.take().unwrap());
    let (says, heard) = channel();
    thread::spawn(move || {
        for line in log.lines().map_while(Result::ok) {
            let _ = says.send(line);
        }
    });
    let wait = || heard.recv_timeout(Duration::from_secs(10)).ok();
    let ran = std::iter::from_fn(wait).any(|line| line.contains("fans: turning off sea-fan"));
    house.kill().unwrap();
    house.wait().unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(ran);
}
