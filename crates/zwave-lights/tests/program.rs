//! The program itself, between a pretend radio program and a pretend house, all on this computer.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::iter::once;
use std::ops::RangeInclusive;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, duplex};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStderr, Command};
use tokio::time::{Instant, timeout};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, ServerConfig};
use tokio_rustls::server::TlsStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use zwave_lights::keys;
use zwave_lights::words::{self, Came, FromHouse, FromLights, Kind, Level, State};

/// A made-up code. It mustn't be in the log.
const CODE: &str = "7318250946";
/// What should happen at once happens within this time, also on a busy computer.
const SOON: Duration = Duration::from_secs(5);
const PROGRAM: &str = env!("CARGO_BIN_EXE_zwave-lights");

fn folder() -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let folder = std::env::temp_dir().join(format!("zwave-lights-{}-{count}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    folder
}

/// The pretend radio program's end of a connection.
struct Radio {
    stream: TcpStream,
}

impl Radio {
    async fn accept(listener: &TcpListener) -> Self {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let yes = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                   Connection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        stream.write_all(yes.as_bytes()).await.unwrap();
        let mut radio = Self { stream };
        radio
            .says(&json!({
                "type": "version", "driverVersion": "0.0.0", "serverVersion": "0.0.0",
                "homeId": 1, "minSchemaVersion": 0, "maxSchemaVersion": 51
            }))
            .await;
        radio
    }

    async fn frame(&mut self, kind: u8, text: &[u8]) {
        let mut all = vec![0x80 | kind];
        match text.len() {
            length @ ..126 => all.push(length.try_into().unwrap()),
            length => {
                all.push(127);
                all.extend(u64::try_from(length).unwrap().to_be_bytes());
            }
        }
        all.extend(text);
        self.stream.write_all(&all).await.unwrap();
    }

    async fn says(&mut self, message: &Value) {
        self.frame(1, message.to_string().as_bytes()).await;
    }

    /// The next message from the program, whatever it is.
    async fn next(&mut self) -> (u8, Vec<u8>) {
        let [kind, length] = self.stream.read_u16().await.unwrap().to_be_bytes();
        let length = match length & 0x7F {
            126 => self.stream.read_u16().await.unwrap(),
            length => length.into(),
        };
        let mut mask = [0; 4];
        self.stream.read_exact(&mut mask).await.unwrap();
        let mut text = vec![0; length.into()];
        self.stream.read_exact(&mut text).await.unwrap();
        for (it, mask) in text.iter_mut().zip(mask.iter().cycle()) {
            *it ^= mask;
        }
        (kind & 0x0F, text)
    }

    /// The next command. It answers the pings before it.
    async fn hears(&mut self) -> Value {
        loop {
            match self.next().await {
                (9, ping) => self.frame(10, &ping).await,
                (1, text) => return serde_json::from_slice(&text).unwrap(),
                other => panic!("{other:?}"),
            }
        }
    }

    async fn result(&mut self, command: &Value, result: Value) {
        let id = &command["messageId"];
        self.says(&json!({"type": "result", "success": true, "messageId": id, "result": result}))
            .await;
    }

    /// It is asked how a light is, and says so.
    async fn is_asked(&mut self, value: u8) {
        let ask = self.hears().await;
        assert_eq!(ask["command"], "node.poll_value");
        self.result(&ask, json!({"value": value})).await;
    }

    /// The program hangs up, and nothing but pings came before that. Gives back how many.
    async fn hears_the_end(mut self) -> usize {
        let mut left = Vec::new();
        let end = self.stream.read_to_end(&mut left);
        timeout(SOON, end).await.expect("it hangs up").unwrap();
        let pings = left.chunks(10);
        assert!(
            pings
                .clone()
                .all(|ping| ping.len() == 10 && ping[0] == 0x89)
        );
        pings.len()
    }

    async fn start(listener: &TcpListener) -> Self {
        Self::start_with(listener, 12..=12).await
    }

    /// The start of every connection. One of the devices is a lock with a code, and the others are dimmers.
    async fn start_with(listener: &TcpListener, dimmers: RangeInclusive<u16>) -> Self {
        let mut radio = Self::accept(listener).await;
        let hello = radio.hears().await;
        let id = &hello["messageId"];
        let wanted = json!({"messageId": id, "command": "initialize", "schemaVersion": 40});
        assert_eq!(hello, wanted);
        radio.result(&hello, json!({})).await;
        let listen = radio.hears().await;
        let id = &listen["messageId"];
        assert_eq!(
            listen,
            json!({"messageId": id, "command": "start_listening"})
        );
        let code = json!({
            "endpoint": 0, "commandClass": 99, "property": "userCode", "propertyKey": 1, "value": CODE
        });
        let lock = json!({
            "nodeId": 5, "ready": true, "isControllerNode": false,
            "endpoints": [{"commandClasses": [{"id": 98}, {"id": 99}]}], "values": vec![code; 200]
        });
        let dimmer = |node| {
            json!({
                "nodeId": node, "ready": true, "isControllerNode": false,
                "manufacturerId": 0x1234, "productType": 1, "productId": 2,
                "deviceClass": {"generic": {"key": 17}, "specific": {"key": 1}},
                "endpoints": [{"commandClasses": [{"id": 38}]}],
                "values": [
                    {"endpoint": 0, "commandClass": 38, "property": "currentValue", "value": 9},
                    {"endpoint": 0, "commandClass": 38, "property": "targetValue", "value": 9}
                ]
            })
        };
        let nodes: Vec<_> = once(lock).chain(dimmers.map(dimmer)).collect();
        let state = json!({"driver": {}, "controller": {"status": 0}, "nodes": nodes});
        radio.result(&listen, json!({"state": state})).await;
        radio
    }
}

/// The pretend house's end of a connection.
struct House {
    stream: TlsStream<TcpStream>,
}

impl House {
    async fn accept(listener: &TcpListener, config: &ServerConfig) -> std::io::Result<Self> {
        let (stream, _) = listener.accept().await.unwrap();
        let stream = TlsAcceptor::from(Arc::new(config.clone())).accept(stream);
        let mut house = Self {
            stream: stream.await?,
        };
        house.says(&FromHouse::Here).await;
        Ok(house)
    }

    async fn says(&mut self, word: &FromHouse) {
        words::write(&mut self.stream, word).await.unwrap();
    }

    /// What it hears next, other than signs of life.
    async fn hears(&mut self) -> FromLights {
        loop {
            let word = words::read(&mut self.stream).await.unwrap();
            if !matches!(word, FromLights::Here { .. }) {
                return word;
            }
        }
    }

    /// The program hangs up, and didn't say anything about an order before that.
    async fn hears_the_end(mut self) {
        while let Ok(word) = timeout(SOON, words::read(&mut self.stream))
            .await
            .expect("it hangs up")
        {
            assert!(!matches!(word, FromLights::Order { .. }), "{word:?}");
        }
    }

    async fn clock(&mut self) -> u64 {
        loop {
            if let FromLights::Here { clock } = words::read(&mut self.stream).await.unwrap() {
                return clock;
            }
        }
    }
}

struct Bench {
    radio: TcpListener,
    house: TcpListener,
    keys: ServerConfig,
    program: Child,
    log: BufReader<ChildStderr>,
    /// What somebody read of its log already.
    logged: String,
    folder: PathBuf,
    /// The settings that it starts with.
    right: String,
}

const HALL: &str =
    "[[light]]\nname = \"hall\"\nnode = 12\nkind = \"dimmer\"\nmodel = [0x1234, 1, 2]\n";
const LOCK: &str =
    "[[light]]\nname = \"lock\"\nnode = 5\nkind = \"switch\"\nmodel = [0x1234, 1, 2]\n";

impl Bench {
    async fn new() -> Self {
        Self::with(&[HALL, LOCK].concat(), |_| {}).await
    }

    /// `before` may change something in its folder before it starts.
    async fn with(lights: &str, before: impl FnOnce(&Path)) -> Self {
        let radio = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let house = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let folder = folder();
        keys::make(&folder).unwrap();
        let settings = folder.join("settings.toml");
        let right = format!(
            "radio = \"{}\"\nhouse = \"{}\"\nkeys = \"zwave-lights.pem\"\n{lights}",
            radio.local_addr().unwrap(),
            house.local_addr().unwrap()
        );
        fs::write(&settings, &right).unwrap();
        before(&folder);
        let program = Command::new(PROGRAM)
            .arg("run")
            .arg(&settings)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut program = program.unwrap();
        Self {
            radio,
            house,
            keys: keys::answer(&folder.join("house.pem")).unwrap(),
            log: BufReader::new(program.stderr.take().unwrap()),
            program,
            logged: String::new(),
            folder,
            right,
        }
    }

    async fn house(&self) -> House {
        House::accept(&self.house, &self.keys).await.unwrap()
    }

    /// The settings say something else, and the program looks at once.
    fn say(&self, settings: &str) {
        fs::write(self.folder.join("settings.toml"), settings).unwrap();
        self.look();
    }

    fn look(&self) {
        let kill = format!("kill -HUP {}", self.program.id().unwrap());
        let mut shell = std::process::Command::new("sh");
        assert!(shell.args(["-c", &kill]).status().unwrap().success());
    }

    /// Waits until this is in the log.
    async fn logs(&mut self, text: &str) {
        loop {
            let from = self.logged.len();
            let line = self.log.read_line(&mut self.logged);
            let line = timeout(SOON, line).await;
            let more = line.is_ok_and(|length| length.unwrap() > 0);
            assert!(more, "{text} isn't in:\n{}", self.logged);
            if self.logged[from..].contains(text) {
                return;
            }
        }
    }

    /// The program calls nobody.
    async fn is_quiet(&self) {
        let calls = async {
            tokio::select! { _ = self.radio.accept() => {}, _ = self.house.accept() => {} }
        };
        let calls = timeout(Duration::from_millis(400), calls).await;
        assert!(calls.is_err(), "it calls somebody");
    }

    /// Ends the program, and gives back what it wrote.
    async fn end(mut self) -> String {
        assert!(self.program.try_wait().unwrap().is_none(), "it runs");
        self.program.start_kill().unwrap();
        self.log.read_to_string(&mut self.logged).await.unwrap();
        self.program.wait().await.unwrap();
        fs::remove_dir_all(&self.folder).unwrap();
        self.logged
    }
}

const fn hall(state: Option<State>) -> (Kind, Option<State>) {
    (Kind::Dimmer, state)
}

fn about(word: FromLights, name: &str) -> (Kind, Option<State>) {
    match word {
        FromLights::Light { light, kind, state } if light == name => (kind, state),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn from_our_service_to_a_light_and_back() {
    let bench = Bench::new().await;
    let (mut radio, mut house) = tokio::join!(Radio::start(&bench.radio), bench.house());
    // A code changes, and the radio program says so.
    radio
        .says(&json!({"type": "event", "event": {
            "source": "node", "event": "value updated", "nodeId": 5, "args": {
                "commandClass": 99, "endpoint": 0, "property": "userCode", "propertyKey": 1,
                "newValue": CODE, "prevValue": CODE
            }
        }}))
        .await;
    assert_eq!(about(house.hears().await, "hall"), hall(None));
    assert_eq!(about(house.hears().await, "lock"), (Kind::Switch, None));
    for value in [0, 0] {
        let ask = radio.hears().await;
        assert_eq!(ask["command"], "node.poll_value");
        assert_eq!(ask["nodeId"], 12);
        radio.result(&ask, json!({"value": value})).await;
        assert_eq!(about(house.hears().await, "hall"), hall(Some(State::Off)));
    }
    let order = |id, light: &str, to, leave_by| FromHouse::Set {
        id,
        light: light.into(),
        to,
        leave_by,
    };
    let leave_by = house.clock().await + 3000;
    let bright = State::Level(Level::near(80));
    house.says(&order(1, "lock", State::Off, leave_by)).await;
    house.says(&order(2, "hall", bright, leave_by)).await;
    let came = Came::NotSent;
    assert_eq!(house.hears().await, FromLights::Order { id: 1, came });
    let set = radio.hears().await;
    let value = json!({"commandClass": 38, "endpoint": 0, "property": "targetValue"});
    let (id, command) = (&set["messageId"], "node.set_value");
    let wanted = json!({
        "messageId": id, "command": command, "nodeId": 12, "valueId": value, "value": 80
    });
    assert_eq!(set, wanted);
    radio.result(&set, json!({"result": {"status": 255}})).await;
    let ask = radio.hears().await;
    radio.result(&ask, json!({"value": 80})).await;
    assert_eq!(about(house.hears().await, "hall"), hall(Some(bright)));
    let came = Came::Done;
    assert_eq!(house.hears().await, FromLights::Order { id: 2, came });

    // Our service sends something far too long. The program hangs up, and calls again.
    house.stream.write_all(&[0xFF; 3]).await.unwrap();
    house.stream.flush().await.unwrap();
    let mut house = bench.house().await;
    assert_eq!(about(house.hears().await, "hall"), hall(Some(bright)));
    assert_eq!(about(house.hears().await, "lock"), (Kind::Switch, None));
    // So does the radio program. Then nothing is known.
    let long = [&[0x81, 127][..], &(1_u64 << 40).to_be_bytes()].concat();
    radio.stream.write_all(&long).await.unwrap();
    assert_eq!(about(house.hears().await, "hall"), hall(None));
    let mut radio = Radio::accept(&bench.radio).await;
    // What it says makes no sense, and holds a code.
    radio
        .frame(1, format!("{{\"result\": {CODE} oh").as_bytes())
        .await;
    drop(radio);

    let log = bench.end().await;
    for line in [
        "the radio program: connected",
        "the house: connected",
        "lock: this node has Door Lock",
        "the house: what it says makes no sense",
        "the radio program: what it says makes no sense",
    ] {
        assert!(log.contains(line), "{line} isn't in:\n{log}");
    }
    assert!(!log.contains(CODE) && !log.contains("userCode"));
}

/// Nothing may lie in the radio program's mailbox when it hangs, or the light would come on when it wakes up.
#[tokio::test]
async fn nothing_waits_for_a_radio_program_that_hangs() {
    let bench = Bench::new().await;
    let (mut radio, mut house) = tokio::join!(Radio::start(&bench.radio), bench.house());
    house.hears().await;
    house.hears().await;
    for _ in 0..2 {
        let ask = radio.hears().await;
        radio.result(&ask, json!({"value": 0})).await;
        house.hears().await;
    }
    // It hangs from here on.
    let hangs = Instant::now();
    let order = FromHouse::Set {
        id: 1,
        light: "hall".into(),
        to: State::Level(Level::near(99)),
        leave_by: house.clock().await + 4000,
    };
    house.says(&order).await;
    let mut heard = Vec::new();
    while heard.len() < 2 {
        house.says(&FromHouse::Here).await;
        let word = timeout(Duration::from_secs(1), house.hears()).await;
        heard.extend(word.ok());
    }
    assert!(hangs.elapsed() < Duration::from_secs(9));
    let came = Came::NotSent;
    assert!(heard.contains(&FromLights::Order { id: 1, came }));
    assert!(
        heard
            .iter()
            .any(|word| matches!(word, FromLights::Light { state: None, .. }))
    );
    // It wakes up, and reads what there is.
    assert!(radio.hears_the_end().await > 0);
    bench.end().await;
}

#[tokio::test]
async fn stops_and_starts_as_the_settings_say() {
    let mut bench = Bench::new().await;
    let right = bench.right.clone();
    let (mut radio, mut house) = tokio::join!(Radio::start(&bench.radio), bench.house());
    house.hears().await;
    house.hears().await;
    radio.is_asked(0).await;
    assert_eq!(about(house.hears().await, "hall"), hall(Some(State::Off)));
    // A question is open, and an order waits for its answer.
    assert_eq!(radio.hears().await["command"], "node.poll_value");
    let order = FromHouse::Set {
        id: 1,
        light: "hall".into(),
        to: State::Level(Level::near(99)),
        leave_by: house.clock().await + 4000,
    };
    house.says(&order).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    bench.say(&format!("stopped = true\n{right}"));
    tokio::join!(radio.hears_the_end(), house.hears_the_end());
    bench.logs("the settings say `stopped = true`").await;
    bench.look();
    bench.is_quiet().await;

    // On again, with one light less. Nothing is left of the order, and nothing is known.
    bench.say(&right.replace(LOCK, ""));
    let (mut radio, mut house) = tokio::join!(Radio::start(&bench.radio), bench.house());
    assert_eq!(about(house.hears().await, "hall"), hall(None));
    for _ in 0..2 {
        radio.is_asked(0).await;
        assert_eq!(about(house.hears().await, "hall"), hall(Some(State::Off)));
    }
    let more = timeout(Duration::from_millis(500), radio.hears()).await;
    assert!(more.is_err(), "{more:?}");

    // One more light is enough for a new start.
    bench.say(&right);
    tokio::join!(radio.hears_the_end(), house.hears_the_end());
    let (radio, house) = tokio::join!(Radio::start(&bench.radio), bench.house());

    // Whoever writes this wants it off.
    bench.say(&format!("stoped = true\n{right}"));
    tokio::join!(radio.hears_the_end(), house.hears_the_end());
    bench.logs("unknown field `stoped`").await;
    bench.say("");
    bench.logs("missing field").await;
    fs::remove_file(bench.folder.join("settings.toml")).unwrap();
    bench.look();
    bench.logs("No such file").await;
    bench.look();
    bench.is_quiet().await;
    bench.say(&right);
    tokio::join!(Radio::start(&bench.radio), bench.house());
    let log = bench.end().await;
    assert_eq!(log.matches("no connection: ").count(), 4, "{log}");
}

#[tokio::test]
async fn starts_with_the_keys_that_are_there_now() {
    let others = folder();
    keys::make(&others).unwrap();
    let new = others.join("zwave-lights.pem");
    let missing = |folder: &Path| fs::remove_file(folder.join("zwave-lights.pem")).unwrap();
    let mut bench = Bench::with(HALL, missing).await;
    bench.keys = keys::answer(&others.join("house.pem")).unwrap();
    let file = bench.folder.join("zwave-lights.pem");
    bench.logs("keys: ").await;
    bench.look();
    bench.is_quiet().await;
    fs::copy(&new, &file).unwrap();
    bench.look();
    let (radio, house) = tokio::join!(Radio::start(&bench.radio), bench.house());
    // The same again isn't another one.
    fs::copy(&new, &file).unwrap();
    bench.look();
    bench.is_quiet().await;

    fs::remove_dir_all(&others).unwrap();
    fs::create_dir(&others).unwrap();
    keys::make(&others).unwrap();
    bench.keys = keys::answer(&others.join("house.pem")).unwrap();
    fs::copy(&new, &file).unwrap();
    bench.look();
    house.hears_the_end().await;
    drop(radio);
    let (_radio, house) = tokio::join!(Radio::start(&bench.radio), bench.house());
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    bench.look();
    house.hears_the_end().await;
    bench.logs("chmod 600").await;
    let log = bench.end().await;
    assert_eq!(log.matches("no connection: ").count(), 2, "{log}");
    fs::remove_dir_all(others).unwrap();
}

/// Each start has to ask how all the lights are. That counts on, or a file that changes all the time would keep the
/// radio busy.
#[tokio::test]
async fn the_limit_doesnt_start_over() {
    let light = |node| {
        HALL.replace("hall", &format!("lamp-{node}"))
            .replace("= 12", &format!("= {node}"))
    };
    let bench = Bench::with(&(12..=75).map(light).collect::<String>(), |_| {}).await;
    let (since, mut asked) = (Instant::now(), 0);
    for start in 1..=3 {
        let mut radio = Radio::start_with(&bench.radio, 12..=75).await;
        while asked < 14 * start {
            radio.is_asked(0).await;
            asked += 1;
            assert!(asked <= 31 + since.elapsed().as_millis() / 500, "{asked}");
        }
        bench.say(&format!("# {start}\n{}", bench.right));
    }
    bench.end().await;
}

/// Tries one side's keys with the other's: what our service says, and what the program.
async fn meet(house: ServerConfig, lights: ClientConfig) -> [bool; 2] {
    let (here, there) = duplex(64 * 1024);
    let house = async {
        let mut stream = TlsAcceptor::from(Arc::new(house)).accept(here).await?;
        words::write(&mut stream, &FromHouse::Here).await
    };
    let lights = async {
        let name = ServerName::try_from(keys::HOUSE).unwrap();
        let mut stream = TlsConnector::from(Arc::new(lights))
            .connect(name, there)
            .await?;
        words::read::<FromHouse>(&mut stream).await
    };
    let (house, lights) = tokio::join!(house, lights);
    [house.is_ok(), lights.is_ok()]
}

#[tokio::test]
async fn only_the_two_of_them_talk() {
    let (ours, others) = (folder(), folder());
    for folder in [&ours, &others] {
        keys::make(folder).unwrap();
    }
    assert!(keys::make(&ours).is_err(), "it never replaces one");
    let answer = |folder: &Path, file| keys::answer(&folder.join(file));
    let call = |folder: &Path, file| keys::call(&folder.join(file));
    let house = answer(&ours, "house.pem").unwrap();
    let lights = call(&ours, "zwave-lights.pem").unwrap();
    assert_eq!(meet(house.clone(), lights.clone()).await, [true, true]);
    // Somebody else's keys, and the house's own in the wrong hands, and the other way round.
    for file in ["zwave-lights.pem", "house.pem"] {
        let other = call(&others, file).unwrap();
        assert_eq!(meet(house.clone(), other).await, [false, false]);
        let other = answer(&others, file).unwrap();
        assert_eq!(meet(other, lights.clone()).await, [false, false]);
    }
    let same = call(&ours, "house.pem").unwrap();
    assert_eq!(meet(house.clone(), same).await, [false, false]);
    let same = answer(&ours, "zwave-lights.pem").unwrap();
    assert_eq!(meet(same, lights).await, [false, false]);
    // The right root, and no certificate.
    let text = fs::read(ours.join("house.pem")).unwrap();
    let nobody = {
        use tokio_rustls::rustls::RootCertStore;
        use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
        use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject as _};
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(&text).unwrap())
            .unwrap();
        ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth()
    };
    assert_eq!(meet(house, nobody).await, [false, false]);

    // Files that aren't right.
    let file = ours.join("house.pem");
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    assert!(
        answer(&ours, "house.pem")
            .unwrap_err()
            .contains("chmod 600")
    );
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    for broken in [&text[..text.len() / 2], b"", &text[text.len() / 2..]] {
        fs::write(&file, broken).unwrap();
        assert!(answer(&ours, "house.pem").is_err());
    }
    for folder in [ours, others] {
        fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn a_message_is_short_or_nothing() {
    let (mut here, mut there) = duplex(4096);
    here.write_all(&513_u16.to_be_bytes()).await.unwrap();
    let read = words::read::<FromHouse>(&mut there).await;
    assert_eq!(read.unwrap_err().kind(), ErrorKind::InvalidData);
    let light = "a".repeat(600);
    let written = words::write(&mut here, &FromHouse::Ask { light }).await;
    assert!(written.is_err());
}

#[test]
fn settings_that_are_wrong_dont_start() {
    let folder = folder();
    keys::make(&folder).unwrap();
    let right = "radio = \"127.0.0.1:3000\"\nhouse = \"192.0.2.10:8770\"\nkeys = \"zwave-lights.pem\"\n\
                 [[light]]\nname = \"hall\"\nnode = 12\nkind = \"dimmer\"\nmodel = [1, 2, 3]\n";
    let check = |text: String| {
        let file = folder.join("settings.toml");
        fs::write(&file, text).unwrap();
        let mut program = std::process::Command::new(PROGRAM);
        let ended = program.arg("check").arg(file).output().unwrap();
        // Somebody may have put the key itself in here.
        assert!(!String::from_utf8_lossy(&ended.stderr).contains("pasted"));
        ended.status.success()
    };
    assert!(check(right.into()));
    let example = include_str!("../../../examples/zwave-lights.toml");
    assert!(check(example.replace("data/", "")));
    for (from, to) in [
        ("127.0.0.1", "192.0.2.10"),
        ("127.0.0.1", "0.0.0.0"),
        ("127.0.0.1", "localhost"),
        ("127.0.0.1", "[::ffff:192.0.2.10]"),
        ("zwave-lights.pem", "other.pem"),
        ("node = 12", "node = 0"),
        ("node = 12", "node = 255"),
        ("node = 12", "node = 65535"),
        ("dimmer", "lock"),
        ("[1, 2, 3]", "[1, 2]"),
        ("hall", "Hall way"),
        ("[[light]]", "raw = true\n[[light]]"),
        ("zwave-lights.pem", "pasted"),
        ("[[light]]", "pasted\n[[light]]"),
        ("node = 12", "node = \"pasted\""),
    ] {
        assert!(!check(right.replace(from, to)), "{to}");
    }
    let twice = right.split_once("[[light]]").unwrap().1;
    assert!(!check(format!(
        "{right}[[light]]{}",
        twice.replace("hall", "other")
    )));
    fs::remove_dir_all(folder).unwrap();
}
