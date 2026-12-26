//! Pairing and access guard a door, so these try to break in. The controller is ours, for the tests only;
//! an independent one (aiohomekit) is run by hand.

mod attacks;
mod controller;
mod devices;
mod parsers;
mod state;
mod vectors;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use crate::{
    Accessory, Announce, Announcement, Bridge, Config, Contact, Devices, Info, Kind, LockState,
    LockTarget, Property, Refusal, SetupCode, State, create_state, server::Limits, store::Pairing,
};
use controller::{Line, Person};

const CODE: &str = "101-48-005";
const LIGHT: u64 = 2;
const FAN: u64 = 3;
const DOOR: u64 = 4;
const LOCK: u64 = 5;

/// A folder that goes away with the test.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "homekit-test-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn state_file(&self) -> PathBuf {
        self.0.join("homekit.json")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
enum Mood {
    Refuses(Refusal),
    Hangs,
    Panics,
    /// It takes a while, and then it works.
    Slow(Duration),
}

/// The pretend devices.
#[derive(Default)]
struct Toys {
    states: Mutex<HashMap<(u64, Property), State>>,
    writes: Mutex<Vec<(u64, State)>>,
    /// What was written in one go.
    together: Mutex<Vec<(u64, Vec<State>)>>,
    moods: Mutex<HashMap<u64, Mood>>,
    identified: Mutex<Vec<u64>>,
}

impl Toys {
    fn writes(&self) -> Vec<(u64, State)> {
        self.writes.lock().unwrap().clone()
    }

    async fn mood(&self, id: u64) -> Result<(), Refusal> {
        let mood = self.moods.lock().unwrap().get(&id).copied();
        match mood {
            None => Ok(()),
            Some(Mood::Refuses(why)) => Err(why),
            Some(Mood::Hangs) => std::future::pending().await,
            Some(Mood::Slow(wait)) => {
                tokio::time::sleep(wait).await;
                Ok(())
            }
            Some(Mood::Panics) => panic!("a bug in the caller's code, on purpose"),
        }
    }
}

impl Devices for Toys {
    async fn read(&self, id: u64, property: Property) -> Result<State, Refusal> {
        self.mood(id).await?;
        self.states
            .lock()
            .unwrap()
            .get(&(id, property))
            .copied()
            .ok_or(Refusal::Unreachable)
    }

    async fn write(&self, id: u64, state: State) -> Result<(), Refusal> {
        self.mood(id).await?;
        self.states
            .lock()
            .unwrap()
            .insert((id, state.property()), state);
        self.writes.lock().unwrap().push((id, state));
        Ok(())
    }

    async fn write_together(&self, id: u64, states: &[State]) -> Result<(), Refusal> {
        let states = states.to_vec();
        self.together.lock().unwrap().push((id, states.clone()));
        for state in states {
            self.write(id, state).await?;
        }
        Ok(())
    }

    fn identify(&self, id: u64) {
        self.identified.lock().unwrap().push(id);
    }
}

#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<Announcement>>>);

impl Announce for Heard {
    fn announce(&self, bridge: &Announcement) {
        self.0.lock().unwrap().push(bridge.clone());
    }
}

fn info(name: &str) -> Info {
    Info {
        name: name.into(),
        manufacturer: "Pretend".into(),
        model: "P1".into(),
        serial: "P1-01".into(),
        firmware: "1.0".into(),
    }
}

fn accessories() -> Vec<Accessory> {
    vec![
        Accessory {
            id: LIGHT,
            info: info("Light"),
            kind: Kind::Light { dimmable: true },
        },
        Accessory {
            id: FAN,
            info: info("Fan"),
            kind: Kind::Fan,
        },
        Accessory {
            id: DOOR,
            info: info("Door"),
            kind: Kind::ContactSensor,
        },
        Accessory {
            id: LOCK,
            info: info("Lock"),
            kind: Kind::Lock { timed: true },
        },
    ]
}

/// Quick enough for tests.
fn limits() -> Limits {
    Limits {
        request: Duration::from_millis(500),
        pace: Duration::ZERO,
        device: Duration::from_millis(300),
        ..Limits::default()
    }
}

/// A bridge on this machine, with a free port.
struct Rig {
    bridge: Bridge<Arc<Toys>>,
    toys: Arc<Toys>,
    heard: Heard,
    folder: Folder,
}

impl Rig {
    async fn new() -> Self {
        Self::with(limits()).await
    }

    async fn with(limits: Limits) -> Self {
        let folder = Folder::new();
        create_state(&folder.state_file()).unwrap();
        Self::start(folder, limits).await
    }

    async fn start(folder: Folder, limits: Limits) -> Self {
        let states = [
            (LIGHT, State::On(false)),
            (LIGHT, State::Brightness(80)),
            (FAN, State::Active(false)),
            (FAN, State::Speed(50)),
            (DOOR, State::Contact(Contact::Closed)),
            (LOCK, State::Lock(LockState::Locked)),
            (LOCK, State::LockTarget(LockTarget::Locked)),
        ];
        let toys = Arc::new(Toys::default());
        toys.states
            .lock()
            .unwrap()
            .extend(states.map(|(id, state)| ((id, state.property()), state)));
        let heard = Heard::default();
        let code = SetupCode::new(CODE).unwrap();
        let address = ([127, 0, 0, 1], 0).into();
        let mut config = Config::new(info("Bridge"), code, address, &folder.state_file());
        config.limits = limits;
        let bridge = Bridge::start(
            config.announce(heard.clone()),
            &accessories(),
            Arc::clone(&toys),
        )
        .await
        .unwrap();
        Self {
            bridge,
            toys,
            heard,
            folder,
        }
    }

    async fn restart(self) -> Self {
        let Self { bridge, folder, .. } = self;
        drop(bridge);
        Self::start(folder, limits()).await
    }

    /// Without a session.
    async fn line(&self) -> Line {
        Line::open(self.bridge.address()).await
    }

    /// Makes someone a controller without the setup code, to save time.
    fn let_in(&self, name: &str, admin: bool) -> Person {
        let person = Person::new(name);
        let pairing = Pairing {
            id: person.id.clone(),
            key: person.public(),
            admin,
        };
        self.bridge.shared.access.store().add(pairing).unwrap();
        person
    }

    async fn session(&self, person: &Person) -> Line {
        let mut line = self.line().await;
        line.verify(person).await.unwrap();
        line
    }

    fn ids(&self) -> Vec<String> {
        self.bridge
            .shared
            .access
            .store()
            .pairings()
            .iter()
            .map(|pairing| pairing.id.clone())
            .collect()
    }
}
