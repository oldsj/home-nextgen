//! The driver against a pretend `zwave-lights`, over this computer's own network.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use rules::Command;
use tokio::io::AsyncWriteExt as _;
use tokio::time::{advance, pause, resume};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;

use super::*;
use crate::{Front, Hub, Settings};

const DEVICES: &str = r#"
    { name = "sea-lamp", kind = "light", dimmable = true },
    { name = "sea-wall", kind = "light", dimmable = false },
    { name = "sea-plug", kind = "plug" },
    { name = "sea-fan", kind = "fan" },
    { name = "sea-door", kind = "door", silent_after_minutes = 5 },
    { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, pretend = true },
"#;

struct House {
    _hub: Hub,
    front: Front,
    address: SocketAddr,
    folder: PathBuf,
}

/// A new folder with keys for both sides.
fn folder() -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let folder = std::env::temp_dir().join(format!("house-lights-{}-{count}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    keys::make(&folder).unwrap();
    folder
}

fn settings(listen: SocketAddr, keys: &str) -> String {
    format!(
        r#"
        listen = "127.0.0.1:0"
        devices = [{DEVICES}]
        callers = [{{ name = "captain", devices = "all", may = ["read", "control"] }}]
        [zwave_lights]
        listen = "{listen}"
        keys_file = "{keys}"
        devices = ["sea-lamp", "sea-wall", "sea-plug"]
        "#
    )
}

impl House {
    fn new() -> Self {
        let folder = folder();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap();
        drop(free);
        let file = folder.join("house.pem");
        let settings = Settings::parse(&settings(address, file.to_str().unwrap())).unwrap();
        let hub = Hub::start(settings).unwrap();
        let front = hub.front("captain").unwrap();
        Self {
            _hub: hub,
            front,
            address,
            folder,
        }
    }

    /// The program calls, and says how each of them is.
    async fn with_program() -> (Self, Program) {
        let house = Self::new();
        let mut program = Program::call(&house, &house.folder).await;
        program.says(FromLights::Here { clock: 1000 }).await;
        program.lamp(Some(words::State::Off)).await;
        program
            .light("sea-wall", Kind::Switch, Some(words::State::On))
            .await;
        program.plug(words::State::Off).await;
        house.is("sea-plug", State::Plug(Some(false))).await;
        house.is("sea-lamp", light(false, Some(100))).await;
        house.is("sea-wall", light(true, None)).await;
        (house, program)
    }

    #[track_caller]
    fn is(&self, name: &str, state: State) -> impl Future<Output = ()> {
        let place = std::panic::Location::caller();
        async move {
            let waiting = async {
                while self.front.device(name).unwrap().state != state {
                    sleep(Duration::from_millis(5)).await;
                }
            };
            let done = timeout(Duration::from_secs(5), waiting).await;
            assert!(done.is_ok(), "{name} never was {state:?}: {place}");
        }
    }

    async fn all_unknown(&self) {
        self.is("sea-lamp", State::Light(None)).await;
        self.is("sea-wall", State::Light(None)).await;
        self.is("sea-plug", State::Plug(None)).await;
    }

    async fn lamp(&self, on: Option<bool>, brightness: Option<u8>) -> Result<(), SendError> {
        let brightness = brightness.and_then(Level::new);
        let setting = Setting::Light { on, brightness };
        self.front.send("sea-lamp", Command::Set(setting)).await
    }

    async fn plug(&self, on: bool) -> Result<(), SendError> {
        let setting = Setting::Plug { on };
        self.front.send("sea-plug", Command::Set(setting)).await
    }
}

impl Drop for House {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn light(on: bool, brightness: Option<u8>) -> State {
    let brightness = brightness.and_then(Level::new);
    State::Light(Some(Light { on, brightness }))
}

const fn level(level: u8) -> words::State {
    words::State::Level(words::Level::near(level))
}

struct Program {
    stream: TlsStream<TcpStream>,
}

impl Program {
    /// Calls with the keys from this folder.
    async fn call(house: &House, keys: &std::path::Path) -> Self {
        let stream = loop {
            match TcpStream::connect(house.address).await {
                Ok(stream) => break stream,
                Err(_) => sleep(Duration::from_millis(5)).await,
            }
        };
        let keys = keys::call(&keys.join("zwave-lights.pem")).unwrap();
        // With other keys than ours this fails, unless the house is asked not to be looked at.
        let name = ServerName::try_from(keys::HOUSE).unwrap();
        let stream = TlsConnector::from(Arc::new(keys)).connect(name, stream);
        Self {
            stream: stream.await.unwrap(),
        }
    }

    async fn says(&mut self, word: FromLights) {
        words::write(&mut self.stream, &word).await.unwrap();
    }

    async fn light(&mut self, light: &str, kind: Kind, state: Option<words::State>) {
        let light = light.into();
        self.says(FromLights::Light { light, kind, state }).await;
    }

    async fn lamp(&mut self, state: Option<words::State>) {
        self.light("sea-lamp", Kind::Dimmer, state).await;
    }

    async fn plug(&mut self, state: words::State) {
        self.light("sea-plug", Kind::Switch, Some(state)).await;
    }

    /// What it hears next, other than signs of life.
    async fn hears(&mut self) -> io::Result<FromHouse> {
        loop {
            let word = words::read(&mut self.stream).await?;
            if word != FromHouse::Here {
                return Ok(word);
            }
        }
    }

    /// The next order: its number, and for what.
    async fn order(&mut self) -> (u64, String, words::State) {
        match self.hears().await.unwrap() {
            FromHouse::Set {
                id,
                light,
                to,
                leave_by,
            } => {
                // Our clock said 1000 a moment ago, and an order has four seconds from now.
                assert!((1001..=7000).contains(&leave_by), "{leave_by}");
                (id, light, to)
            }
            other => panic!("{other:?}"),
        }
    }

    /// The same, and it says what came of it.
    async fn does(&mut self, came: Came) -> (String, words::State) {
        let (id, light, to) = self.order().await;
        if came == Came::Done {
            let kind = match light.as_str() {
                "sea-lamp" => Kind::Dimmer,
                _ => Kind::Switch,
            };
            self.light(&light, kind, Some(to)).await;
        }
        self.says(FromLights::Order { id, came }).await;
        (light, to)
    }
}

#[tokio::test]
async fn an_order_goes_out_once_and_ends_as_the_light_says() {
    let (house, mut program) = House::with_program().await;
    for (on, brightness, to, shown) in [
        (true, Some(40), level(40), light(true, Some(40))),
        (true, Some(100), level(99), light(true, Some(100))),
        (false, None, words::State::Off, light(false, Some(100))),
        (true, None, level(99), light(true, Some(100))),
    ] {
        let (result, order) =
            tokio::join!(house.lamp(Some(on), brightness), program.does(Came::Done));
        assert_eq!((result, order), (Ok(()), ("sea-lamp".into(), to)));
        house.is("sea-lamp", shown).await;
    }
    for (came, result) in [
        (Came::NotSent, SendError::Offline),
        (Came::Replaced, SendError::Replaced),
        (Came::Refused, SendError::Failed),
        (Came::NotConfirmed, SendError::NotConfirmed),
    ] {
        // None of these is repeated, or the next one here would be the wrong one.
        let (plug, order) = tokio::join!(house.plug(true), program.does(came));
        assert_eq!(plug, Err(result));
        assert_eq!(order, ("sea-plug".into(), words::State::On));
        let (lamp, order) = tokio::join!(house.lamp(Some(false), None), program.does(came));
        assert_eq!(lamp, Err(result));
        assert_eq!(order, ("sea-lamp".into(), words::State::Off));
    }
    // It rounds, and somebody uses the light at the wall.
    let (result, _) = tokio::join!(house.lamp(Some(true), Some(40)), async {
        let (id, ..) = program.order().await;
        program.lamp(Some(level(41))).await;
        let came = Came::Done;
        program.says(FromLights::Order { id, came }).await;
    });
    assert_eq!(result, Ok(()));
    house.is("sea-lamp", light(true, Some(40))).await;
    program.lamp(Some(level(70))).await;
    house.is("sea-lamp", light(true, Some(70))).await;
    // Nobody knows how it is, so nothing goes out.
    program.lamp(None).await;
    house.is("sea-lamp", State::Light(None)).await;
    assert_eq!(house.lamp(Some(true), None).await, Err(SendError::Offline));
}

#[tokio::test]
async fn a_brightness_alone_never_turns_a_light_on() {
    let (house, mut program) = House::with_program().await;
    assert_eq!(house.lamp(None, Some(20)).await, Ok(()));
    house.is("sea-lamp", light(false, Some(20))).await;
    // It is for when somebody turns the light on.
    let (result, order) = tokio::join!(house.lamp(Some(true), None), program.does(Came::Done));
    assert_eq!((result, order), (Ok(()), ("sea-lamp".into(), level(20))));
    // The light is on, and it said so just now.
    let (result, order) = tokio::join!(house.lamp(None, Some(30)), program.does(Came::Done));
    assert_eq!((result, order), (Ok(()), ("sea-lamp".into(), level(30))));
    // Now it said so a while ago.
    for plug in [words::State::On, words::State::Off, words::State::On] {
        pause();
        advance(Duration::from_secs(4)).await;
        resume();
        program.says(FromLights::Here { clock: 1000 }).await;
        program.plug(plug).await;
        let on = plug == words::State::On;
        house.is("sea-plug", State::Plug(Some(on))).await;
    }
    let (result, ()) = tokio::join!(house.lamp(None, Some(60)), async {
        let light = "sea-lamp".into();
        assert_eq!(program.hears().await.unwrap(), FromHouse::Ask { light });
        // Somebody turned it off at the wall.
        program.lamp(Some(words::State::Off)).await;
    });
    assert_eq!(result, Ok(()));
    house.is("sea-lamp", light(false, Some(60))).await;
    // No order left for it: the next one is for the plug.
    let (_, order) = tokio::join!(house.plug(false), program.does(Came::Done));
    assert_eq!(order, ("sea-plug".into(), words::State::Off));
}

#[tokio::test]
async fn only_one_right_program_counts() {
    let (house, mut first) = House::with_program().await;
    // Somebody who says nothing, and somebody with keys from another root. Our side is looked at with the
    // right root, so that the certificate is all that is wrong.
    let _silent = TcpStream::connect(house.address).await.unwrap();
    let others = folder();
    let text =
        |folder: &std::path::Path| fs::read_to_string(folder.join("zwave-lights.pem")).unwrap();
    const END: &str = "-----END CERTIFICATE-----\n";
    let (ours, theirs) = (text(&house.folder), text(&others));
    let root = ours.split_inclusive(END).next().unwrap();
    let own: String = theirs.split_inclusive(END).skip(1).collect();
    fs::write(others.join("zwave-lights.pem"), format!("{root}{own}")).unwrap();
    let mut wrong = Program::call(&house, &others).await;
    assert!(wrong.hears().await.is_err());
    fs::remove_dir_all(others).unwrap();
    let (result, _) = tokio::join!(house.plug(true), first.does(Came::Done));
    assert_eq!(result, Ok(()));

    // Another copy, with the right keys. The one that is here goes on.
    let mut second = Program::call(&house, &house.folder).await;
    assert!(second.hears().await.is_err());
    let (result, _) = tokio::join!(house.plug(false), first.does(Came::Done));
    assert_eq!(result, Ok(()));
    // It hangs up while an order is out, and another one calls.
    let (result, ()) = tokio::join!(house.plug(false), async {
        first.order().await;
        drop(first);
        house.all_unknown().await;
    });
    assert_eq!(result, Err(SendError::NotConfirmed));
    let mut second = Program::call(&house, &house.folder).await;
    // It didn't say yet what its clock says, so no order can leave in time.
    second.plug(words::State::On).await;
    house.is("sea-plug", State::Plug(Some(true))).await;
    assert_eq!(house.plug(false).await, Err(SendError::Offline));
    second.says(FromLights::Here { clock: 1000 }).await;
    second.lamp(Some(level(5))).await;
    house.is("sea-lamp", light(true, Some(5))).await;
    let (result, _) = tokio::join!(house.plug(false), second.does(Came::Done));
    assert_eq!(result, Ok(()));

    // It says nothing any more.
    pause();
    advance(GONE_AFTER + TICK * 2).await;
    resume();
    house.all_unknown().await;
    assert_eq!(house.plug(true).await, Err(SendError::Offline));
    assert!(second.hears().await.is_err());
}

#[tokio::test]
async fn what_makes_no_sense_ends_the_connection_or_is_nothing() {
    let (house, mut program) = House::with_program().await;
    // Names that aren't on Z-Wave here, and the right name for something else.
    for (name, kind) in [
        ("sea-fan", Kind::Switch),
        ("sea-bolt", Kind::Switch),
        ("sea-plug", Kind::Dimmer),
        ("sea-lamp", Kind::Switch),
    ] {
        program.light(name, kind, Some(words::State::On)).await;
    }
    let (id, came) = (99, Came::Done);
    program.says(FromLights::Order { id, came }).await;
    program
        .light("sea-wall", Kind::Switch, Some(words::State::Off))
        .await;
    house.is("sea-wall", light(false, None)).await;
    house.is("sea-plug", State::Plug(Some(false))).await;
    house.is("sea-lamp", light(false, Some(100))).await;
    drop(program);
    house.all_unknown().await;
    let long = [&[2, 1][..], &[b' '; 513]].concat();
    let say = |text: &str| {
        let length = u16::try_from(text.len()).unwrap();
        [&length.to_be_bytes()[..], text.as_bytes()].concat()
    };
    for bytes in [
        long,
        say("oh"),
        say(""),
        say(r#"{"here":{"clock":-1}}"#),
        say(r#"{"here":{"clock":1,"more":1}}"#),
        say(r#"{"unlock":{"light":"sea-plug"}}"#),
        say(r#"{"light":{"light":"sea-lamp","kind":"dimmer","state":{"level":100}}}"#),
        say(r#"{"light":{"light":"sea-lamp","kind":"lock","state":"off"}}"#),
    ] {
        let mut program = Program::call(&house, &house.folder).await;
        program.plug(words::State::On).await;
        house.is("sea-plug", State::Plug(Some(true))).await;
        program.stream.write_all(&bytes).await.unwrap();
        program.stream.flush().await.unwrap();
        house.all_unknown().await;
        assert!(program.hears().await.is_err());
    }
}

#[tokio::test]
async fn refuses_settings_that_make_no_sense() {
    let folder = folder();
    let listen = "127.0.0.1:8770".parse().unwrap();
    let file = folder.join("house.toml");
    let check = |text: &str| {
        fs::write(&file, text).unwrap();
        Settings::read(&file).and_then(Hub::check)
    };
    let right = settings(listen, "house.pem");
    assert!(check(&right).is_ok());
    for (from, to) in [
        // Only what it is for, and only one way to run it.
        ("\"sea-plug\"]", "\"sea-fan\"]"),
        ("\"sea-plug\"]", "\"sea-plug\", \"sea-bolt\"]"),
        ("\"sea-plug\"]", "\"sea-plug\", \"sea-door\"]"),
        ("\"sea-plug\"]", "\"sea-plug\", \"sea-lamp\"]"),
        ("\"sea-plug\"]", "\"sea-plug\", \"nobody\"]"),
        ("kind = \"plug\"", "kind = \"plug\", has_meter = true"),
        ("kind = \"plug\"", "kind = \"plug\", zigbee = \"plug\""),
        ("dimmable = true", "label = \"Lamp\""),
        ("[zwave_lights]", "[other]"),
        ("house.pem", "other.pem"),
        ("house.pem\"", "house.pem\"\nnode = 12"),
        ("127.0.0.1:8770", "127.0.0.1"),
        // Every network here.
        ("127.0.0.1:8770", "0.0.0.0:8770"),
        ("127.0.0.1:8770", "[::]:8770"),
        ("127.0.0.1:8770", "[::ffff:0.0.0.0]:8770"),
        ("keys_file", "only_on = \"\"\nkeys_file"),
        ("keys_file", "only_on = \"\\u0000eth0\"\nkeys_file"),
        ("keys_file", "only_on = \"sixteen-letters-\"\nkeys_file"),
    ] {
        let changed = right.replacen(from, to, 1);
        assert_ne!(changed, right, "{from}");
        assert!(check(&changed).is_err(), "{to}");
    }
    // Only on one of them: that is something that Linux can do.
    let only_on = |interface: &str| {
        let more = format!("only_on = \"{interface}\"\nkeys_file");
        right.replace("keys_file", &more)
    };
    let everywhere = only_on("eth0").replace("127.0.0.1:8770", "0.0.0.0:8770");
    assert_eq!(check(&everywhere).is_ok(), cfg!(target_os = "linux"));
    if cfg!(target_os = "linux") {
        for (interface, is_there) in [("lo", true), ("nothing0", false)] {
            let settings = only_on(interface).replace(":8770", ":0");
            let settings = Settings::parse(&settings).unwrap().zwave_lights.unwrap();
            assert_eq!(open(&settings).is_ok(), is_there, "{interface}");
        }
    }
    let keys = folder.join("house.pem");
    fs::set_permissions(&keys, Permissions::from_mode(0o644)).unwrap();
    assert!(check(&right).is_err(), "others may read the key");
    fs::remove_dir_all(folder).unwrap();
}
