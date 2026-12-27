//! The real program, started like a service manager would.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use house::keys::{KeyHash, new_key};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

/// The program with these settings, and what it logs.
struct House {
    settings: PathBuf,
    program: Child,
    log: Receiver<String>,
}

impl House {
    fn start(name: &str, settings: &str) -> Self {
        let file = format!("house-program-{}-{name}.toml", std::process::id());
        let path = std::env::temp_dir().join(file);
        std::fs::write(&path, settings).unwrap();
        let mut program = Command::new(env!("CARGO_BIN_EXE_house"))
            .arg("run")
            .arg(&path)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(program.stderr.take().unwrap());
        let (says, log) = channel();
        thread::spawn(move || {
            for line in lines.lines().map_while(Result::ok) {
                let _ = says.send(line);
            }
        });
        Self {
            settings: path,
            program,
            log,
        }
    }

    /// The next line with this in it.
    fn says(&self, what: &str) -> Option<String> {
        let wait = || self.log.recv_timeout(Duration::from_secs(10)).ok();
        std::iter::from_fn(wait).find(|line| line.contains(what))
    }
}

impl Drop for House {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
        let _ = std::fs::remove_file(&self.settings);
    }
}

#[test]
fn it_runs_the_rules() {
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
    // The pretend fan is on at first.
    let house = House::start("rules", &settings);
    assert!(house.says("fans: turning off sea-fan").is_some());
}

#[test]
fn every_order_to_a_bolt_is_in_the_log() {
    let key = new_key().unwrap();
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [
            {{ name = "sea-door", kind = "door", silent_after_minutes = 5 }},
            {{ name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5 }},
        ]
        callers = [{{ name = "captain", key_hash = "{}", may = ["read", "lock", "unlock"] }}]
        "#,
        KeyHash::of(&key).to_hex()
    );
    let house = House::start("orders", &settings);
    let listens = house.says("listening on ").unwrap();
    let address = listens.rsplit(' ').next().unwrap();
    // More than the same line comes about anything else.
    let orders = 60;
    let mut open = Vec::new();
    for _ in 0..orders {
        let mut stream = TcpStream::connect(address).unwrap();
        let body = r#"{"state": "unlocked"}"#;
        write!(
            stream,
            "PATCH /devices/sea-bolt HTTP/1.1\r\nhost: house\r\nauthorization: Bearer {key}\r\n\
             content-length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        open.push(stream);
        assert!(
            house
                .says("captain: unlock sea-bolt")
                .is_some_and(|it| it.ends_with("bolt"))
        );
    }
}
