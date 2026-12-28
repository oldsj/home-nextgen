//! A bridge with a pretend fan, light, contact sensor and lock, on this machine only.
//!
//!     cargo run -p homekit --example pretend -- PORT FOLDER [--timed-lock] [--refuse-unlock]
//!
//! It keeps its identity and pairings in FOLDER. The setup code is 101-48-005. The door opens or closes every
//! 4 seconds. With `--timed-lock` the lock only takes timed writes, and with `--refuse-unlock` it stays locked.
//! Nothing is announced: what would be is printed, as a line that starts with `TXT`.

use std::{
    collections::HashMap,
    error::Error,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use homekit::{
    Accessory, Announce, Announcement, Bridge, Config, Contact, Devices, Info, Kind, LockState,
    LockTarget, Property, Refusal, SetupCode, State,
};
use tokio::{
    sync::mpsc,
    time::{interval, sleep},
};

const FAN: u64 = 2;
const LIGHT: u64 = 3;
const DOOR: u64 = 4;
const LOCK: u64 = 5;

struct Pretend {
    states: Mutex<HashMap<(u64, Property), State>>,
    changes: mpsc::UnboundedSender<(u64, State)>,
    refuse_unlock: bool,
}

impl Pretend {
    fn new(changes: mpsc::UnboundedSender<(u64, State)>, refuse_unlock: bool) -> Self {
        let states = [
            (FAN, State::Active(false)),
            (FAN, State::Speed(50)),
            (LIGHT, State::On(false)),
            (LIGHT, State::Brightness(80)),
            (DOOR, State::Contact(Contact::Closed)),
            (DOOR, State::Working(true)),
            (DOOR, State::Fault(false)),
            (LOCK, State::Lock(LockState::Locked)),
            (LOCK, State::LockTarget(LockTarget::Locked)),
        ];
        let states = states.map(|(id, state)| ((id, state.property()), state));
        Self {
            states: Mutex::new(states.into()),
            changes,
            refuse_unlock,
        }
    }

    fn get(&self, id: u64, property: Property) -> Option<State> {
        let states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        states.get(&(id, property)).copied()
    }

    fn set(&self, id: u64, state: State) {
        let mut states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        states.insert((id, state.property()), state);
        let _ = self.changes.send((id, state));
    }

    fn swing_door(&self) {
        let open = self.get(DOOR, Property::Contact) == Some(State::Contact(Contact::Open));
        self.set(
            DOOR,
            State::Contact(if open { Contact::Closed } else { Contact::Open }),
        );
    }
}

impl Devices for Pretend {
    async fn read(&self, id: u64, property: Property) -> Result<State, Refusal> {
        self.get(id, property).ok_or(Refusal::Unreachable)
    }

    async fn write(&self, id: u64, state: State) -> Result<(), Refusal> {
        if self.refuse_unlock && state == State::LockTarget(LockTarget::Unlocked) {
            self.set(id, State::LockTarget(LockTarget::Locked));
            return Err(Refusal::NotNow);
        }
        self.set(id, state);
        if let State::LockTarget(target) = state {
            sleep(Duration::from_millis(200)).await; // the bolt moves
            let state = if target == LockTarget::Locked {
                LockState::Locked
            } else {
                LockState::Unlocked
            };
            self.set(id, State::Lock(state));
        }
        Ok(())
    }

    fn identify(&self, id: u64) {
        println!("accessory {id} blinks");
    }
}

fn info(name: &str, serial: &str) -> Info {
    Info {
        name: name.into(),
        manufacturer: "Pretend".into(),
        model: "P1".into(),
        serial: serial.into(),
        firmware: "1.0".into(),
    }
}

struct Print;

impl Announce for Print {
    fn announce(&self, bridge: &Announcement) {
        let txt = bridge
            .txt()
            .map(|(key, value)| (key.to_owned(), value.into()));
        println!(
            "TXT {}",
            serde_json::Value::Object(txt.into_iter().collect())
        );
    }
}

impl log::Log for Print {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        eprintln!("{}: {}", record.level(), record.args());
    }
    fn flush(&self) {}
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    log::set_logger(&Print).map_err(|_| "there is a logger already")?;
    log::set_max_level(log::LevelFilter::Info);
    let mut args = std::env::args().skip(1);
    let (Some(port), Some(folder)) = (args.next(), args.next()) else {
        return Err("give a port and a folder".into());
    };
    let (mut timed, mut refuse_unlock) = (false, false);
    for arg in args {
        match arg.as_str() {
            "--timed-lock" => timed = true,
            "--refuse-unlock" => refuse_unlock = true,
            _ => return Err(format!("what is {arg}?").into()),
        }
    }

    let state_file = Path::new(&folder).join("homekit.json");
    if !state_file.exists() {
        homekit::create_state(&state_file)?;
    }
    let code = SetupCode::new("101-48-005")?;
    let address = ([127, 0, 0, 1], port.parse()?).into();
    let config = Config::new(info("Pretend bridge", "P1-01"), code, address, &state_file);
    let accessories = [
        Accessory {
            id: FAN,
            info: info("Fan", "P1-02"),
            kind: Kind::Fan,
        },
        Accessory {
            id: LIGHT,
            info: info("Light", "P1-03"),
            kind: Kind::Light { dimmable: true },
        },
        Accessory {
            id: DOOR,
            info: info("Door sensor", "P1-04"),
            kind: Kind::ContactSensor,
        },
        Accessory {
            id: LOCK,
            info: info("Lock", "P1-05"),
            kind: Kind::Lock { timed },
        },
    ];

    let (changes, mut changed) = mpsc::unbounded_channel();
    let devices = Arc::new(Pretend::new(changes, refuse_unlock));
    let bridge = Bridge::start(config.announce(Print), &accessories, Arc::clone(&devices)).await?;
    println!("listening on {}", bridge.address());
    let mut tick = interval(Duration::from_secs(4));
    loop {
        tokio::select! {
            Some((id, state)) = changed.recv() => bridge.changed(id, state)?,
            _ = tick.tick() => devices.swing_door(),
        }
    }
}
