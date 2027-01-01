//! The program itself, between a pretend radio program and a pretend house, all on this computer.

#![allow(clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, duplex};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::time::{Instant, timeout};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, ServerConfig};
use tokio_rustls::server::TlsStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use zwave_lights::keys;
use zwave_lights::words::{self, Came, FromHouse, FromLights, Kind, Level, State};

/// A made-up code. It mustn't be in the log.
const CODE: &str = "7318250946";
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

    /// The start of every connection. One of the devices is a lock with a code.
    async fn start(listener: &TcpListener) -> Self {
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
        let hall = json!({
            "nodeId": 12, "ready": true, "isControllerNode": false,
            "manufacturerId": 0x1234, "productType": 1, "productId": 2,
            "deviceClass": {"generic": {"key": 17}, "specific": {"key": 1}},
            "endpoints": [{"commandClasses": [{"id": 38}]}],
            "values": [
                {"endpoint": 0, "commandClass": 38, "property": "currentValue", "value": 9},
                {"endpoint": 0, "commandClass": 38, "property": "targetValue", "value": 9}
            ]
        });
        let state = json!({"driver": {}, "controller": {"status": 0}, "nodes": [lock, hall]});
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
    folder: PathBuf,
}

impl Bench {
    async fn new() -> Self {
        let radio = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let house = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let folder = folder();
        keys::make(&folder).unwrap();
        let settings = folder.join("settings.toml");
        let text = format!(
            "radio = \"{}\"\nhouse = \"{}\"\nkeys = \"zwave-lights.pem\"\n\
             [[light]]\nname = \"hall\"\nnode = 12\nkind = \"dimmer\"\nmodel = [0x1234, 1, 2]\n\
             [[light]]\nname = \"lock\"\nnode = 5\nkind = \"switch\"\nmodel = [0x1234, 1, 2]\n",
            radio.local_addr().unwrap(),
            house.local_addr().unwrap()
        );
        fs::write(&settings, text).unwrap();
        let program = Command::new(PROGRAM)
            .arg("run")
            .arg(&settings)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let keys = keys::answer(&folder.join("house.pem")).unwrap();
        Self {
            radio,
            house,
            keys,
            program: program.unwrap(),
            folder,
        }
    }

    async fn house(&self) -> House {
        House::accept(&self.house, &self.keys).await.unwrap()
    }

    /// Ends the program, and gives back what it wrote.
    async fn end(mut self) -> String {
        self.program.start_kill().unwrap();
        let out = self.program.wait_with_output().await.unwrap();
        fs::remove_dir_all(&self.folder).unwrap();
        String::from_utf8(out.stderr).unwrap()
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
    let mut left = Vec::new();
    radio.stream.read_to_end(&mut left).await.unwrap();
    assert!(!left.is_empty() && left.len() % 10 == 0);
    assert!(left.chunks(10).all(|ping| ping[0] == 0x89), "only pings");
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
        program
            .arg("check")
            .arg(file)
            .output()
            .unwrap()
            .status
            .success()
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
