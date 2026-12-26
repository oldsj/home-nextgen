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
    let now = ZonedDateTime::new(Timestamp::now(), TimeZone::UTC).strftime("%H:%M");
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [{{ name = "sea-fan", kind = "fan" }}]
        morning_fans = {{ at = "{now}", time_zone = "UTC", fans = ["sea-fan"] }}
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
    let mut ran = false;
    while let (false, Ok(line)) = (ran, heard.recv_timeout(Duration::from_secs(10))) {
        ran = line.contains("morning-fans: turning off sea-fan");
    }
    house.kill().unwrap();
    house.wait().unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(ran);
}
