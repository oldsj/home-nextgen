//! A small `HomeKit` accessory server: a bridge that shows devices in Apple Home, over IP.
//!
//! It knows nothing about the devices. The caller gives a list of [`Accessory`]s and something that
//! implements [`Devices`], which reads and writes them. When something changes, by whomever, the caller says
//! so with [`Bridge::changed`].
//!
//! ```no_run
//! use homekit::{Accessory, Bridge, Config, Devices, Info, Kind, Property, Refusal, SetupCode, State};
//!
//! struct Lamp(std::sync::atomic::AtomicBool);
//!
//! impl Devices for Lamp {
//!     async fn read(&self, _: u64, _: Property) -> Result<State, Refusal> {
//!         Ok(State::On(self.0.load(std::sync::atomic::Ordering::SeqCst)))
//!     }
//!     async fn write(&self, _: u64, state: State) -> Result<(), Refusal> {
//!         let State::On(on) = state else { return Err(Refusal::NotNow) };
//!         self.0.store(on, std::sync::atomic::Ordering::SeqCst);
//!         Ok(())
//!     }
//! }
//!
//! # async fn run() -> Result<(), homekit::Error> {
//! # let info = |name: &str| Info {
//! #     name: name.into(), manufacturer: "Pretend".into(), model: "P1".into(),
//! #     serial: "P1-01".into(), firmware: "1.0".into(),
//! # };
//! let state = std::path::Path::new("homekit.json");
//! if !state.exists() {
//!     homekit::create_state(state)?; // only at the very first start
//! }
//! let address = ([127, 0, 0, 1], 51826).into();
//! let config = Config::new(info("Pretend"), SetupCode::new("101-48-005")?, address, state);
//! let lamp = Accessory { id: 2, info: info("Lamp"), kind: Kind::Light { dimmable: false } };
//! let bridge = Bridge::start(config, &[lamp], Lamp(false.into())).await?;
//! bridge.changed(2, State::On(true))?;
//! # Ok(()) }
//! ```

mod accessory;
mod announce;
mod connection;
mod crypto;
mod frames;
mod http;
mod pairing;
mod server;
mod srp;
mod store;
#[cfg(test)]
mod tests;
mod tlv;

use std::{
    fmt,
    fs::{File, OpenOptions},
    io,
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::{net::TcpListener, task::JoinHandle};
use zeroize::Zeroizing;

pub use accessory::{Accessory, Contact, Info, Kind, Leak, LockState, LockTarget, Property, State};
pub use announce::{Announce, Announcement, announce_on, can_announce};

use accessory::Database;
use pairing::Access;
use server::{Limits, Shared, accept};
use store::{Store, check_owner, lock};

/// What the bridge asks of its caller. Several calls may run at the same time.
pub trait Devices: Send + Sync + 'static {
    /// What something is right now. Answer soon: Apple Home waits for the slowest one.
    fn read(
        &self,
        accessory: u64,
        property: Property,
    ) -> impl Future<Output = Result<State, Refusal>> + Send;

    /// Makes it so, or says why not. `Ok` means that it was accepted, so a lock can answer before the bolt has
    /// moved. Call [`Bridge::changed`] too, or other controllers don't hear of it.
    ///
    /// After 5 seconds the bridge gives up and drops the future where it is. Give work that mustn't be cut
    /// short to a task of your own.
    fn write(
        &self,
        accessory: u64,
        state: State,
    ) -> impl Future<Output = Result<(), Refusal>> + Send;

    /// The same for several properties of one accessory that came in one request, such as "off" and "speed 0".
    /// They get one answer. By default they are written one after the other.
    fn write_together(
        &self,
        accessory: u64,
        states: &[State],
    ) -> impl Future<Output = Result<(), Refusal>> + Send {
        async move {
            for state in states {
                self.write(accessory, *state).await?;
            }
            Ok(())
        }
    }

    /// Someone wants to see which one it is. 1 is the bridge itself.
    fn identify(&self, _accessory: u64) {}
}

/// So that the caller can keep them too.
impl<D: Devices> Devices for Arc<D> {
    fn read(
        &self,
        accessory: u64,
        property: Property,
    ) -> impl Future<Output = Result<State, Refusal>> + Send {
        D::read(self, accessory, property)
    }

    fn write(
        &self,
        accessory: u64,
        state: State,
    ) -> impl Future<Output = Result<(), Refusal>> + Send {
        D::write(self, accessory, state)
    }

    fn write_together(
        &self,
        accessory: u64,
        states: &[State],
    ) -> impl Future<Output = Result<(), Refusal>> + Send {
        D::write_together(self, accessory, states)
    }

    fn identify(&self, accessory: u64) {
        D::identify(self, accessory);
    }
}

/// Why a device can't be read or written. Apple Home shows an error, not an old or made-up state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// It doesn't answer, or what it says can't be trusted. Apple calls it "not reachable".
    Unreachable,
    /// It is doing something else, and asking again soon makes sense. So it isn't for a rule that says no.
    Busy,
    /// It was asked, and nobody knows whether it did it. The bridge says this itself after 5 seconds.
    TimedOut,
    /// It works, but a rule says no. Controllers that follow it may show what was asked for, so call
    /// [`Bridge::changed`] with what it still is.
    NotNow,
}

/// The code that pairs the bridge, such as `101-48-005`.
#[derive(Clone)]
pub struct SetupCode(Zeroizing<String>);

impl SetupCode {
    /// Refuses the codes that `HomeKit` refuses, because everyone tries them first.
    pub fn new(code: &str) -> Result<Self, Error> {
        let shape = |(at, byte): (usize, u8)| {
            if at == 3 || at == 6 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        };
        let digits = Zeroizing::new(code.replace('-', ""));
        let one_digit = digits
            .bytes()
            .all(|digit| digits.starts_with(char::from(digit)));
        let trivial = one_digit || ["12345678", "87654321"].contains(&digits.as_str());
        if code.len() != 10 || !code.bytes().enumerate().all(shape) || trivial {
            return Err(Error::SetupCode);
        }
        Ok(Self(Zeroizing::new(code.to_owned())))
    }

    pub(crate) fn text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SetupCode {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.write_str("SetupCode(hidden)")
    }
}

/// Everything about the bridge but its accessories.
pub struct Config {
    info: Info,
    setup_code: SetupCode,
    address: SocketAddr,
    state_file: PathBuf,
    announcer: Option<Box<dyn Announce>>,
    limits: Limits,
}

impl Config {
    /// It listens on `address`, and tells nobody: see [`Self::announce`].
    #[must_use]
    pub fn new(info: Info, setup_code: SetupCode, address: SocketAddr, state_file: &Path) -> Self {
        let (state_file, limits) = (state_file.to_owned(), Limits::default());
        Self {
            info,
            setup_code,
            address,
            state_file,
            announcer: None,
            limits,
        }
    }

    /// Without this, a controller must know the address.
    #[must_use]
    pub fn announce(mut self, with: impl Announce) -> Self {
        self.announcer = Some(Box::new(with));
        self
    }
}

/// Makes the file with the bridge's identity. It never replaces one: with a new identity, everyone has to set
/// up the whole home again. So do this once, on purpose, and keep a copy of the file somewhere safe.
///
/// A copy also brings back every controller that was removed after it was made. If there may be one, call
/// [`forget_controllers`] on the restored file and set the bridge up again.
pub fn create_state(state_file: &Path) -> Result<(), Error> {
    let _lock = lock(state_file)?;
    Store::create(state_file)
}

/// Forgets who may control the bridge, for when nobody who may is left, or when 100 wrong setup codes locked
/// pair-setup. It keeps the identity. It refuses while the bridge is running.
pub fn forget_controllers(state_file: &Path) -> Result<(), Error> {
    let _lock = lock(state_file)?;
    Ok(Store::open(state_file)?.reset()?)
}

/// Whether [`Bridge::start`] would take these accessories and this state file. It changes nothing and listens nowhere,
/// so it may run beside a bridge that uses the file.
pub fn check(config: &Config, accessories: &[Accessory]) -> Result<(), Error> {
    Database::new(&config.info, accessories)?;
    Store::open(&config.state_file).map(drop)
}

/// Makes a new file that only its owner can read, such as for the setup code. It never replaces one, and it refuses
/// when somebody else owns the state file.
pub fn create_beside(state_file: &Path, new: &Path) -> Result<File, Error> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(new)?;
    check_owner(&file, new, state_file)?;
    Ok(file)
}

/// A running bridge. It stops when this is dropped.
pub struct Bridge<D: Devices> {
    shared: Arc<Shared<D>>,
    address: SocketAddr,
    task: JoinHandle<()>,
    /// Of the state file.
    _lock: File,
}

impl<D: Devices> Bridge<D> {
    /// Fails when the state file isn't there or isn't right, or when Apple Home wouldn't take an accessory.
    pub async fn start(
        config: Config,
        accessories: &[Accessory],
        devices: D,
    ) -> Result<Self, Error> {
        let Config {
            info,
            setup_code,
            address,
            state_file,
            announcer,
            limits,
        } = config;
        let database = Database::new(&info, accessories)?;
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let lock = lock(&state_file)?;
        let mut store = Store::open(&state_file)?;
        let announcement = Announcement {
            name: info.name,
            address: address.ip(),
            port: address.port(),
            device_id: store.device_id().to_owned(),
            config_number: store.config_number(database.layout())?,
            paired: store.paired(),
        };
        let access = Access::new(store, setup_code);
        let shared = Arc::new(Shared::new(
            devices,
            database,
            access,
            limits,
            announcement,
            announcer,
        ));
        shared.announce();
        let task = tokio::spawn(accept(Arc::clone(&shared), listener));
        Ok(Self {
            shared,
            address,
            task,
            _lock: lock,
        })
    }

    /// Tells every controller that follows it. Call it for every change, also those that a write made, and when
    /// a device answers again, even if nothing changed: until then controllers may show an error.
    pub fn changed(&self, accessory: u64, state: State) -> Result<(), Error> {
        let place = self.shared.database.place(accessory, state.property());
        let place = place.ok_or(Error::Accessory(accessory, "it doesn't have that"))?;
        self.shared.news.tell(place, state);
        Ok(())
    }

    /// Someone set it up.
    #[must_use]
    pub fn paired(&self) -> bool {
        self.shared.access.store().paired()
    }

    /// How many connections have passed pair-verify and are still open. It doesn't say whose they are.
    ///
    /// A controller that is gone without a word, such as one that lost its power, counts for some more minutes.
    #[must_use]
    pub fn verified(&self) -> usize {
        let free = self.shared.seats.available_permits();
        self.shared.limits.sessions.saturating_sub(free)
    }

    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl<D: Devices> Drop for Bridge<D> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Debug)]
pub enum Error {
    /// Something is wrong with the accessory with this ID.
    Accessory(u64, &'static str),
    /// It isn't 8 digits like `101-48-005`, or it is one that everyone would guess.
    SetupCode,
    /// The state file can't be used as it is.
    State(&'static str),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Accessory(id, why) => write!(to, "accessory {id}: {why}"),
            Self::SetupCode => {
                to.write_str("the setup code must be 8 digits like 101-48-005, and not an easy one")
            }
            Self::State(why) => write!(to, "the HomeKit state file: {why}"),
            Self::Io(error) => error.fmt(to),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
