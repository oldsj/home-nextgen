//! The real program, started like a service manager would.

#![allow(clippy::unwrap_used)]

use std::fs::Permissions;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use house::keys::{KeyHash, new_key};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use pretend_app::{Mood, PretendApp};
use rustix::process::{Pid, Signal, kill_process};

#[path = "../examples/pretend-screen-time.rs"]
mod pretend_app;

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
    let clock = std::env::temp_dir().join(format!("house-clock-{}", std::process::id()));
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        time_zone = "{zone}"
        clock_is_set_file = "{}"
        devices = [{{ name = "sea-fan", kind = "fan" }}]
        timed = [{{ name = "sea-morning", at = "{now}", turn = "off", devices = ["sea-fan"] }}]
        "#,
        clock.display()
    );
    // The pretend fan is on at first. But the clock may be wrong until somebody has set it.
    let house = House::start("rules", &settings);
    assert!(house.says("sea-fan: the state is known").is_some());
    thread::sleep(Duration::from_millis(1500));
    let early: Vec<_> = house.log.try_iter().collect();
    assert_eq!(early, [""; 0]);
    std::fs::write(&clock, "").unwrap();
    let first = house.says("sea-morning: ").unwrap();
    std::fs::remove_file(&clock).unwrap();
    assert!(first.contains("turning off sea-fan"), "{first}");
}

/// Killed by the signal, it would have no exit code. As the first process of a container it wouldn't even
/// end.
#[test]
fn it_ends_by_itself_when_told_to() {
    for (name, signal) in [("term", Signal::TERM), ("int", Signal::INT)] {
        let settings = r#"
            listen = "127.0.0.1:0"
            devices = [{ name = "sea-fan", kind = "fan" }]
        "#;
        let mut house = House::start(name, settings);
        assert!(house.says("sea-fan: the state is known").is_some());
        kill_process(Pid::from_child(&house.program), signal).unwrap();
        let told = Instant::now();
        let ended = loop {
            if let Some(how) = house.program.try_wait().unwrap() {
                break how;
            }
            assert!(told.elapsed() < Duration::from_secs(5), "it goes on");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(ended.code(), Some(0));
    }
}

/// It finds what would stop the start, beside a running service, and touches nothing.
#[test]
fn a_check_changes_nothing() {
    let folder = std::env::temp_dir().join(format!("house-check-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = |name: &str, text: &str| {
        std::fs::write(folder.join(name), text).unwrap();
        std::fs::set_permissions(folder.join(name), Permissions::from_mode(0o600)).unwrap();
    };
    let settings = |more: &str| {
        format!(
            r#"
            listen = "127.0.0.1:0"
            callers = [{{ name = "apple", may = ["read", "control"] }}]
            devices = [{{ name = "sea-fan", kind = "fan", homekit_id = 2 }}, {more}
            [homekit]
            name = "Tide Cottage"
            listen = "127.0.0.1:0"
            caller = "apple"
            state_file = {:?}
            setup_code_file = {:?}
            "#,
            folder.join("bridge.json"),
            folder.join("setup-code"),
        )
    };
    // Whether it is fine with these, and all that it says.
    let house = |what: &str, settings: &str| {
        file("house.toml", settings);
        let mut program = Command::new(env!("CARGO_BIN_EXE_house"));
        let done = program.arg(what).arg(folder.join("house.toml")).output();
        let done = done.unwrap();
        let says = [done.stdout, done.stderr].concat();
        (done.status.success(), String::from_utf8(says).unwrap())
    };
    let files = || {
        let all = std::fs::read_dir(&folder)
            .unwrap()
            .map(|it| it.unwrap().path());
        let mut all: Vec<_> = all.map(|it| (std::fs::read(&it).unwrap(), it)).collect();
        all.sort();
        all
    };

    let good = settings("]");
    let (is_fine, says) = house("check", &good);
    assert!(
        !is_fine && says.contains("bridge.json: it isn't there"),
        "{says}"
    );
    assert!(house("new-bridge", &good).0);
    let running = House::start("check", &good);
    assert!(running.says("homekit: listening on ").is_some());

    let code = std::fs::read_to_string(folder.join("setup-code")).unwrap();
    file("token", "made-up-pearl-token");
    file("two-lines", "made-up-pearl-token\nand more");
    let bond = |token: &str| {
        let bond =
            r#"name = "sea-bond", address = "127.0.0.1:9", device = "79135791", fan = "sea-fan""#;
        let file = folder.join(token);
        settings(&format!("]\nbonds = [{{ {bond}, token_file = {file:?} }}]"))
    };
    // With another device, a start would write to the state file.
    let another = settings(r#"{ name = "sea-lamp", kind = "light", homekit_id = 3 }]"#);
    for (settings, wrong) in [
        (good.clone(), None),
        (another, None),
        (bond("token"), None),
        (settings("]\ncolor = 1"), Some("line 5: unknown field")),
        (
            settings("]\nbonds = \"made-up-pearl\""),
            Some("line 5: this should be"),
        ),
        (bond("no-token"), Some("no-token")),
        (
            bond("two-lines"),
            Some("it should hold the secret and nothing else"),
        ),
    ] {
        file("house.toml", &settings);
        let before = files();
        let (is_fine, says) = house("check", &settings);
        assert!(files() == before);
        assert_eq!(is_fine, wrong.is_none(), "{says}");
        assert!(
            says.contains(wrong.unwrap_or("settings are right")),
            "{says}"
        );
        assert!(!says.contains("pearl") && !says.contains(code.trim()));
    }
    drop(running);
    let state = std::fs::read_to_string(folder.join("bridge.json")).unwrap();
    file("bridge.json", &state.replacen("1", "2", 1));
    let (is_fine, says) = house("check", &good);
    assert!(!is_fine && says.contains("damaged"), "{says}");
    std::fs::remove_dir_all(folder).unwrap();
}

/// Kubernetes restarts what isn't alive. That must never happen because of Apple Home or a device.
#[test]
fn without_apple_home_it_is_alive_but_not_ready() {
    let free = || std::net::TcpListener::bind("127.0.0.1:0").and_then(|it| it.local_addr());
    let (api, homekit) = (free().unwrap(), free().unwrap());
    let settings = format!(
        r#"
        listen = "{api}"
        callers = [{{ name = "apple", may = ["read", "control"] }}]
        devices = [{{ name = "sea-fan", kind = "fan", homekit_id = 2 }}]
        [homekit]
        name = "Tide Cottage"
        listen = "{homekit}"
        caller = "apple"
        state_file = "not-there/bridge.json"
        setup_code_file = "not-there/setup-code"
        "#
    );
    let house = House::start("probe", &settings);
    assert!(house.says("not in Apple Home").is_some());
    let is = |what: &str| {
        let mut program = Command::new(env!("CARGO_BIN_EXE_house"));
        let done = program.arg(what).arg(&house.settings).output().unwrap();
        done.status.success()
    };
    assert!(is("alive") && !is("ready"));
    // It only looks whether something listens there, on this computer.
    let _apple_home = std::net::TcpListener::bind(homekit).unwrap();
    assert!(is("ready"));
}

#[test]
fn every_order_to_a_bolt_is_in_the_log() {
    let key = new_key().unwrap();
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [
            {{ name = "sea-door", kind = "door", silent_after_minutes = 5 }},
            {{ name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true }},
        ]
        callers = [{{ name = "captain", key_hash = "{}", devices = "all", may = ["read", "lock", "unlock"] }}]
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

/// The whole way of a TV's state, and nobody else hears of it: no caller, and not the log.
#[tokio::test]
async fn only_the_app_hears_about_a_tv() {
    let app_key = "made-up-pearl-key";
    let app = PretendApp::start(0, app_key).await;
    app.mood_for("grotto-id-8", Mood::Refuses);
    let folder = std::env::temp_dir().join(format!("house-tvs-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = |name: &str, text: &str| {
        let path = folder.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        path
    };
    let (key_file, lagoon) = (file("key", app_key), file("lagoon", "on"));
    let grotto = file("grotto", "on");
    let key = new_key().unwrap();
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [{{ name = "sea-fan", kind = "fan" }}]
        [[callers]]
        name = "captain"
        key_hash = "{}"
        devices = "all"
        may = ["read", "control", "lock", "unlock", "pretend"]
        [screen_time]
        send_to = "http://{}/tv"
        key_file = {key_file:?}
        tvs = [
            {{ name = "lagoon-tv", id = "lagoon-id-7", pretend_file = {lagoon:?} }},
            {{ name = "grotto-tv", id = "grotto-id-8", pretend_file = {grotto:?} }},
        ]
        "#,
        KeyHash::of(&key).to_hex(),
        app.address
    );
    let house = House::start("tvs", &settings);
    let wait = Duration::from_secs(20);
    let first = app.until(|heard| !heard.taken.is_empty() && !heard.turned_away.is_empty());
    let first = tokio::time::timeout(wait, first).await.unwrap();
    assert_eq!(first.taken, ["lagoon-id-7 on"]);
    std::fs::write(&lagoon, "off").unwrap();
    let last = app.until(|heard| heard.taken.last().is_some_and(|it| it.ends_with(" off")));
    tokio::time::timeout(wait, last).await.unwrap();

    let mut log: Vec<_> = house.log.try_iter().collect();
    let listens = log
        .iter()
        .find(|line| line.contains("listening on "))
        .unwrap();
    let mut stream = TcpStream::connect(listens.rsplit(' ').next().unwrap()).unwrap();
    write!(
        stream,
        "GET /devices HTTP/1.1\r\nhost: house\r\nauthorization: Bearer {key}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut devices = String::new();
    stream.read_to_string(&mut devices).unwrap();
    assert!(
        devices.contains("sea-fan") && !devices.contains("tv"),
        "{devices}"
    );

    log.extend(house.log.try_iter());
    let log = log.join("\n");
    assert!(
        log.contains("screen_time: grotto-tv: it refuses the key"),
        "{log}"
    );
    for secret in [
        app_key, "-id-", "tv on", "tv off", "is on", "is off", "entityId",
    ] {
        assert!(!log.contains(secret), "{log}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}
