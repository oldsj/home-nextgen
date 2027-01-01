//! The real program, started like a service manager would.

#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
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
    /// All that [`House::says`] has gone through.
    heard: RefCell<String>,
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
            heard: RefCell::default(),
        }
    }

    /// The next line with this in it.
    fn says(&self, what: &str) -> Option<String> {
        let wait = || self.log.recv_timeout(Duration::from_secs(10)).ok();
        std::iter::from_fn(wait).find(|line| {
            *self.heard.borrow_mut() += &format!("{line}\n");
            line.contains(what)
        })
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

/// From the command that sets it to the bolt and to a pass, and what the log says about it.
#[test]
fn a_parents_pin_unlocks_and_nothing_typed_is_in_the_log() {
    let [wall, den, hall, agent] = std::array::from_fn(|_| new_key().unwrap());
    let folder = std::env::temp_dir().join(format!("house-pin-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (pins, secret) = (folder.join("pins.json"), folder.join("secret"));
    let settings = format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [
            {{ name = "sea-door", kind = "door", silent_after_minutes = 5 }},
            {{ name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true }},
            {{ name = "sea-garage", kind = "garage", silent_after_minutes = 5, pretend = true }},
            {{ name = "sea-alarm", kind = "alarm", silent_after_minutes = 5, pretend = true }},
        ]
        [[callers]]
        name = "wall"
        key_hash = "{}"
        devices = "all"
        may = ["read", "lock", "unlock_with_pin", "open_garage_with_pin", "set_alarm", "pretend"]
        [[callers]]
        name = "den"
        key_hash = "{}"
        devices = ["sea-door"]
        may = ["read", "lock", "unlock_with_pin"]
        [[callers]]
        name = "hall"
        key_hash = "{}"
        devices = []
        may = ["cameras_with_pin", "family_with_pin"]
        [[callers]]
        name = "agent"
        key_hash = "{}"
        devices = "all"
        may = ["read", "lock", "check_passes"]
        [pins]
        file = {pins:?}
        secret_file = {secret:?}
        "#,
        KeyHash::of(&wall).to_hex(),
        KeyHash::of(&den).to_hex(),
        KeyHash::of(&hall).to_hex(),
        KeyHash::of(&agent).to_hex(),
    );
    let house = House::start("pin", &settings);
    let listens = house.says("listening on ").unwrap();
    let address = listens.rsplit(' ').next().unwrap();
    let send = |key: &str, request: &str, body: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        let length = body.len();
        write!(
            stream,
            "{request} HTTP/1.1\r\nhost: house\r\nauthorization: Bearer {key}\r\n\
             content-length: {length}\r\n\r\n{body}"
        )
        .unwrap();
        stream
    };
    // The status and the body.
    let ask = |key: &str, request: &str, body: &str| {
        let mut stream = send(key, request, body);
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().to_owned(), body.to_owned())
    };
    let ticket_for = |device: &str| {
        let (status, body) = ask(&wall, &format!("POST /devices/{device}/ticket"), "");
        assert_eq!(status, "200", "{body}");
        assert!(body.contains(r#""seconds":30"#), "{body}");
        let ticket = body.split('"').find(|part| part.len() == 32);
        ticket.unwrap().to_owned()
    };
    let ticket = || ticket_for("sea-bolt");
    let with = |ticket: &str, pin: &str| {
        format!(r#"{{"state": "unlocked", "ticket": "{ticket}", "pin": "{pin}"}}"#)
    };
    let set_pin = |pin: &str| {
        let mut program = Command::new(env!("CARGO_BIN_EXE_house"))
            .args(["set-pin", house.settings.to_str().unwrap(), "ezra"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = program.stdin.take().unwrap();
        writeln!(stdin, "{pin}").unwrap();
        drop(stdin);
        let done = program.wait_with_output().unwrap();
        let says = [done.stdout, done.stderr].concat();
        assert!(!String::from_utf8(says).unwrap().contains(pin));
        done.status.success()
    };

    let (status, body) = ask(&wall, "POST /devices/sea-bolt/ticket", "");
    assert!(status == "409" && body.contains("pins_off"), "{body}");
    assert!(!set_pin("407162"));
    let new_secret = || {
        let mut program = Command::new(env!("CARGO_BIN_EXE_house"));
        program.arg("new-pin-secret").arg(&secret).output().unwrap()
    };
    assert!(new_secret().status.success());
    let kept = std::fs::read_to_string(&secret).unwrap();
    let again = new_secret();
    assert!(!again.status.success());
    assert!(!set_pin("123456") && set_pin("407162"));
    ask(&wall, "POST /pretend/sea-bolt", r#"{"fails_percent": 0}"#);

    // Not on its list, so it is the same as nothing.
    let good = ticket();
    for (request, body) in [
        ("POST /devices/{}/ticket", String::new()),
        ("PATCH /devices/{}", with(&good, "407162")),
        ("PATCH /devices/{}", with(&good, "407163")),
    ] {
        let hidden = ask(&den, &request.replace("{}", "sea-bolt"), &body);
        let nothing = ask(&den, &request.replace("{}", "no-such-bolt"), &body);
        assert_eq!(hidden, nothing);
        assert_eq!(hidden.0, "404");
    }

    let wrong = ask(&wall, "PATCH /devices/sea-bolt", &with(&good, "407163"));
    assert_eq!(wrong.0, "403");
    assert!(wrong.1.contains("wrong_pin") && wrong.1.contains(r#""tries_left":4"#));
    // Somebody hangs up before the house has looked, because another program has the file.
    let before = with(&ticket(), "407162");
    let busy = std::fs::File::open(folder.join("pins.json.lock")).unwrap();
    busy.lock().unwrap();
    let hangs_up = send(&wall, "PATCH /devices/sea-bolt", &before);
    let other = with(&"0".repeat(32), "407162");
    let began = Instant::now();
    while !ask(&wall, "PATCH /devices/sea-bolt", &other)
        .1
        .contains("busy")
    {
        assert!(began.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    drop(hangs_up);
    let never_over = house.says("wall: wrong PIN for sea-bolt (counted as wrong");
    drop(busy);
    assert!(never_over.is_some());

    let good = ticket();
    for (body, status, code) in [
        (r#"{"state": "unlocked"}"#.to_owned(), "403", "pin_needed"),
        (with(&good, "40716"), "400", "not_understood"),
        (
            with(&good, "407162").replace("unlocked", "locked"),
            "400",
            "not_understood",
        ),
        (with("", "407162"), "400", "not_understood"),
        (with(&"0".repeat(32), "407162"), "409", "ticket_gone"),
    ] {
        let answer = ask(&wall, "PATCH /devices/sea-bolt", &body);
        assert_eq!(answer.0, status, "{body}");
        assert!(answer.1.contains(&format!(r#""code":"{code}""#)));
    }
    let right = ask(&wall, "PATCH /devices/sea-bolt", &with(&good, "407162"));
    assert_eq!(right, ("200".into(), r#"{"wrong_tries":2}"#.into()));

    house
        .says("wall: unlock sea-bolt, with the PIN of ezra, after 2 wrong")
        .unwrap();
    house.says("order: sea-bolt: done").unwrap();

    // The garage door and the alarm go the same way.
    let sure = r#"{"fails_percent": 0}"#;
    for (device, body, status, code) in [
        ("sea-garage", r#"{"state": "open"}"#, "403", "pin_needed"),
        ("sea-alarm", r#"{"state": "off"}"#, "403", "pin_needed"),
        // Nothing closes a garage door, and nobody types a PIN to turn an alarm on.
        (
            "sea-garage",
            r#"{"state": "closed"}"#,
            "400",
            "not_understood",
        ),
        (
            "sea-alarm",
            &with(&good, "407162").replace("unlocked", "on"),
            "400",
            "not_understood",
        ),
        (
            "sea-garage",
            &with(&good, "407162").replace("unlocked", "closed"),
            "400",
            "not_understood",
        ),
        (
            "sea-garage",
            &with(&good, "407162"),
            "400",
            "not_understood",
        ),
        (
            "sea-garage",
            &with(&good, "407162").replace("unlocked", "off"),
            "400",
            "not_understood",
        ),
        // This ticket was for the lock, and it is used up.
        (
            "sea-garage",
            &with(&good, "407162").replace("unlocked", "open"),
            "409",
            "ticket_gone",
        ),
    ] {
        ask(&wall, &format!("POST /pretend/{device}"), sure);
        let answer = ask(&wall, &format!("PATCH /devices/{device}"), body);
        assert_eq!(answer.0, status, "{body}");
        assert!(answer.1.contains(&format!(r#""code":"{code}""#)), "{body}");
    }
    let on = ask(&wall, "PATCH /devices/sea-alarm", r#"{"state": "on"}"#);
    assert_eq!(on.0, "204", "{}", on.1);
    ask(&wall, "POST /pretend/sea-alarm", r#"{"alarm": "ringing"}"#);
    let is = |device: &str, state: &str| {
        let (_, body) = ask(&wall, &format!("GET /devices/{device}"), "");
        body.contains(&format!(r#""state":"{state}""#))
    };
    let began = Instant::now();
    while !is("sea-alarm", "ringing") {
        assert!(began.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    let on = ask(&wall, "PATCH /devices/sea-alarm", r#"{"state": "on"}"#);
    assert!(
        on.0 == "409" && on.1.contains(r#""code":"ringing""#),
        "{}",
        on.1
    );
    for (device, word, says) in [
        (
            "sea-garage",
            "open",
            "wall: open sea-garage, with the PIN of ezra",
        ),
        (
            "sea-alarm",
            "off",
            "wall: turn off sea-alarm, with the PIN of ezra",
        ),
    ] {
        let body = with(&ticket_for(device), "407162").replace("unlocked", word);
        let right = ask(&wall, &format!("PATCH /devices/{device}"), &body);
        assert_eq!(right, ("200".into(), r#"{"wrong_tries":0}"#.into()));
        assert!(is(device, word));
        house.says(says).unwrap();
        house.says(&format!("order: {device}: done")).unwrap();
    }

    // A pass, from a screen that has no lock at all.
    let enter = |purpose: &str, pin: &str| {
        let (status, body) = ask(&hall, &format!("POST /passes/{purpose}/ticket"), "");
        assert!(
            status == "200" && body.contains(r#""seconds":30"#),
            "{body}"
        );
        let ticket = body.split('"').find(|part| part.len() == 32).unwrap();
        let body = format!(r#"{{"ticket": "{ticket}", "pin": "{pin}"}}"#);
        (ask(&hall, &format!("POST /passes/{purpose}"), &body), body)
    };
    let ((status, body), _) = enter("cameras", "407163");
    assert!(status == "403" && body.contains("wrong_pin"), "{body}");
    let ((status, body), used) = enter("cameras", "407162");
    let pass = body.split('"').find(|part| part.starts_with("pass_"));
    let pass = pass.unwrap().to_owned();
    assert_eq!(status, "200");
    let rest = format!(r#"{{"pass":"{pass}","seconds":300,"wrong_tries":1}}"#);
    assert_eq!((pass.len(), body), (5 + 64, rest));
    let shown = format!(r#"{{"pass": "{pass}", "screen": "hall"}}"#);
    let check = |purpose: &str| ask(&agent, &format!("POST /passes/{purpose}/check"), &shown);
    let (status, body) = check("cameras");
    assert!(status == "200" && body.starts_with(r#"{"seconds":"#));
    let for_another = check("family");
    assert!(for_another.0 == "409" && for_another.1.contains("pass_gone"));
    let elsewhere = shown.replace("hall", "wall");
    let elsewhere = ask(&agent, "POST /passes/cameras/check", &elsewhere);
    assert_eq!(elsewhere, for_another);

    // Whoever may not hears the same as about nothing, whatever they send. A pass is no key either.
    let nothing = ask(&den, "POST /no/such/thing", "");
    assert_eq!(nothing.0, "404");
    for (key, request, body) in [
        (&den, "POST /passes/cameras/ticket", ""),
        (&den, "POST /passes/cameras", &used),
        (&den, "POST /passes/cameras/check", &shown),
        (&den, "DELETE /passes/cameras", ""),
        (&hall, "POST /passes/wall/ticket", ""),
        (&hall, "POST /passes/wall", "not even JSON"),
        (&hall, "DELETE /passes/wall", ""),
        (&hall, "POST /passes/cameras/check", &shown),
        (&hall, "POST /passes/garage/ticket", ""),
        (&agent, "POST /passes/cameras/ticket", ""),
        (&agent, "POST /passes/cameras", &used),
        (&agent, "DELETE /passes/cameras", ""),
        (&agent, "POST /passes/garage/check", &shown),
        (&agent, "GET /passes/cameras", ""),
    ] {
        assert_eq!(ask(key, request, body), nothing, "{request}");
    }
    assert_eq!(ask(&pass, "GET /devices", "").0, "401");

    // The agent asks as often as it likes. While another program keeps the file, that takes no connection away from
    // an order to lock.
    let busy = std::fs::File::open(folder.join("pins.json.lock")).unwrap();
    busy.lock().unwrap();
    let (says, answers) = channel();
    for _ in 0..32 {
        let mut asked = send(&agent, "POST /passes/cameras/check", &shown);
        let says = says.clone();
        thread::spawn(move || {
            let mut answer = String::new();
            asked.read_to_string(&mut answer).unwrap();
            says.send(answer).unwrap();
        });
    }
    let next = || answers.recv_timeout(Duration::from_secs(10)).unwrap();
    for _ in 0..32 - 4 {
        let answer = next();
        assert!(answer.contains(r#""code":"busy""#), "{answer}");
    }
    let locks = ask(&wall, "PATCH /devices/sea-bolt", r#"{"state": "locked"}"#);
    assert_eq!(locks.0, "204", "{}", locks.1);
    drop(busy);
    for _ in 0..4 {
        next();
    }
    assert_eq!(check("cameras").0, "200");
    // Nobody can tell whose PINs are still good. The log says so once.
    let allow = |mode| std::fs::set_permissions(&pins, Permissions::from_mode(mode)).unwrap();
    allow(0o640);
    for _ in 0..3 {
        let (status, body) = check("cameras");
        assert!(status == "409" && body.contains("pins_off"), "{body}");
    }
    allow(0o600);

    // It is still good, until its screen gives it back. After that, the answer is the same as for another purpose.
    assert_eq!(check("cameras").0, "200");
    assert_eq!(ask(&hall, "DELETE /passes/cameras", "").0, "204");
    assert_eq!(check("cameras"), for_another);
    house
        .says("hall: a pass for cameras, with the PIN of ezra, after 1 wrong")
        .unwrap();
    enter("family", "407163");
    house.says("hall: wrong PIN for a pass for family").unwrap();

    let log = house.heard.borrow();
    assert!(log.contains("nobody can use a PIN: the secret isn't there"));
    assert_eq!(log.matches("wall: wrong PIN for sea-bolt\n").count(), 1);
    let off = log.matches("pins: no pass is good: other users may open it");
    assert_eq!(off.count(), 1);
    assert_eq!(
        log.matches("hall: wrong PIN for a pass for cameras\n")
            .count(),
        1
    );
    let ticket = used.split('"').find(|part| part.len() == 32).unwrap();
    for never in [
        "den:",
        &good,
        "407162",
        "407163",
        kept.trim(),
        ticket,
        "pass_",
    ] {
        assert!(!log.contains(never), "{never}: {log}");
    }
    std::fs::remove_dir_all(folder).unwrap();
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
