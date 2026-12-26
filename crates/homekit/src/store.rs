//! What must survive a restart: who we are, and who may control us. It is one file, 0600.
//!
//! The first line is JSON, the second its SHA-256. A new version is written beside the file and then renamed,
//! so there is always a whole one. A file that isn't right is an error, never a reason to start afresh: a new
//! identity means setting up the whole home again.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{
    Error,
    crypto::{Key, random},
};

const VERSION: u32 = 1;
/// What the specification asks for at least.
const MOST_PAIRINGS: usize = 16;
/// The specification's limit. Of the 100 million setup codes, that leaves a guesser one chance in a million.
const MOST_FAILED_SETUPS: u32 = 100;

/// A controller that may use the bridge: someone's Apple Home, or a home hub.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pairing {
    pub(crate) id: String,
    #[serde(with = "hex")]
    pub(crate) key: [u8; 32],
    /// May add and remove controllers.
    pub(crate) admin: bool,
    /// Another one each time that it is let in, see [`Self::is_still`].
    #[serde(skip)]
    admission: Arc<()>,
}

impl Pairing {
    pub(crate) fn new(id: String, key: [u8; 32], admin: bool) -> Self {
        Self {
            id,
            key,
            admin,
            admission: Arc::default(),
        }
    }

    /// Whether this is the same controller, and it was never away. One that was removed and let in again has to
    /// prove itself again, so its old sessions stay closed.
    pub(crate) fn is_still(&self, before: &Self) -> bool {
        Arc::ptr_eq(&self.admission, &before.admission)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u32,
    device_id: String,
    #[serde(with = "hex")]
    key: Key,
    config_number: u16,
    #[serde(with = "hex")]
    layout: [u8; 32],
    /// Setups that began to check a code since the last one that succeeded.
    failed_setups: u32,
    pairings: Vec<Pairing>,
}

/// Why a pairing wasn't added.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotAdded {
    Full,
    /// This ID already has another key.
    Taken,
    NotSaved,
}

pub(crate) struct Store {
    path: PathBuf,
    state: State,
    /// The last step of a save. In a test it can fail.
    pub(crate) sync: fn(&File) -> io::Result<()>,
}

/// Keeps the state file for one program, for as long as the result lives. Two would undo each other's changes,
/// and a controller that was removed would come back.
pub(crate) fn lock(path: &Path) -> Result<File, Error> {
    let mut beside = path.as_os_str().to_owned();
    beside.push(".lock");
    let new = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&beside);
    let file = match new {
        Ok(file) => {
            check_owner(&file, Path::new(&beside), path)?;
            file
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => File::open(&beside)?,
        Err(error) => return Err(error.into()),
    };
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::State("a running bridge is using it")),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

impl Store {
    /// Makes a new identity. It refuses when the file exists.
    pub(crate) fn create(path: &Path) -> Result<(), Error> {
        if path.try_exists()? {
            return Err(Error::Io(ErrorKind::AlreadyExists.into()));
        }
        let unavailable = |_| Error::Io(io::Error::other("no random numbers"));
        let state = State {
            version: VERSION,
            device_id: random::<6>()
                .map_err(unavailable)?
                .map(|byte| format!("{byte:02X}"))
                .join(":"),
            key: random().map_err(unavailable)?,
            config_number: 0, // 1 at the first start
            layout: [0; 32],
            failed_setups: 0,
            pairings: Vec::new(),
        };
        Ok(replace(path, &state)?.sync_all()?)
    }

    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
            return Err(Error::State("other users may open it: chmod 600"));
        }
        let text = Zeroizing::new(fs::read(path)?);
        let state = parse(&text).map_err(Error::State)?;
        Ok(Self {
            path: path.to_owned(),
            state,
            sync: File::sync_all,
        })
    }

    /// Changes are saved first. When that fails, nothing has changed. The result inside is about the very last
    /// step. When only that fails, it has changed, but a power cut could still undo it. For who is let in that is
    /// good enough. For who is kept out it isn't, so then the caller passes the error on.
    fn change(&mut self, edit: impl FnOnce(&mut State)) -> io::Result<io::Result<()>> {
        let mut state = self.state.clone();
        edit(&mut state);
        // Without an admin nobody could ever change the pairings again, so the rest go too.
        if !state.pairings.iter().any(|pairing| pairing.admin) {
            state.pairings.clear();
        }
        let failed = |error: &io::Error| log::error!("can't save the HomeKit state: {error}");
        let folder = replace(&self.path, &state).inspect_err(failed)?;
        // From here on a restart finds the new state, so this one must match it, whatever happens next.
        self.state = state;
        Ok((self.sync)(&folder).inspect_err(failed))
    }

    pub(crate) fn device_id(&self) -> &str {
        &self.state.device_id
    }

    pub(crate) fn signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.state.key)
    }

    pub(crate) fn paired(&self) -> bool {
        !self.state.pairings.is_empty()
    }

    pub(crate) fn pairings(&self) -> &[Pairing] {
        &self.state.pairings
    }

    pub(crate) fn pairing(&self, id: &str) -> Option<&Pairing> {
        self.state.pairings.iter().find(|pairing| pairing.id == id)
    }

    pub(crate) fn may_try_setup(&self) -> bool {
        self.state.failed_setups < MOST_FAILED_SETUPS
    }

    /// Called before a setup code is checked, so that pulling the plug doesn't give a free guess.
    pub(crate) fn count_setup(&mut self) -> io::Result<()> {
        self.change(|state| state.failed_setups = state.failed_setups.saturating_add(1))?
    }

    /// The first controller, which just proved that it knows the setup code.
    pub(crate) fn add_first(&mut self, pairing: Pairing) -> io::Result<()> {
        if self.paired() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let _ = self.change(|state| {
            state.failed_setups = 0;
            state.pairings.push(pairing);
        })?;
        Ok(())
    }

    /// Another controller, or a change to what one may do.
    pub(crate) fn add(&mut self, mut pairing: Pairing) -> Result<(), NotAdded> {
        let mut takes_away = false;
        match self.pairing(&pairing.id) {
            Some(known) if known.key != pairing.key => return Err(NotAdded::Taken),
            Some(known) => {
                // Also when it already has no more rights: the step that failed may have been this one.
                takes_away = !pairing.admin;
                pairing.admission = Arc::clone(&known.admission);
            }
            None if self.state.pairings.len() >= MOST_PAIRINGS => return Err(NotAdded::Full),
            None => {}
        }
        let changed = self.change(|state| {
            state.pairings.retain(|known| known.id != pairing.id);
            state.pairings.push(pairing);
        });
        match changed {
            Ok(Err(_)) if !takes_away => Ok(()),
            Ok(Ok(())) => Ok(()),
            _ => Err(NotAdded::NotSaved),
        }
    }

    pub(crate) fn remove(&mut self, id: &str) -> io::Result<()> {
        self.change(|state| state.pairings.retain(|known| known.id != id))?
    }

    /// Forgets every controller and failed setup, and stays the same bridge.
    pub(crate) fn reset(&mut self) -> io::Result<()> {
        self.change(|state| {
            state.pairings.clear();
            state.failed_setups = 0;
        })?
    }

    /// `HomeKit`'s `c#`: one more whenever the accessories differ from the last run, so controllers ask again.
    pub(crate) fn config_number(&mut self, layout: [u8; 32]) -> io::Result<u16> {
        if self.state.layout != layout {
            self.change(|state| {
                state.layout = layout;
                state.config_number = state.config_number.checked_add(1).unwrap_or(1);
            })??;
        }
        Ok(self.state.config_number)
    }
}

fn parse(text: &[u8]) -> Result<State, &'static str> {
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    const DAMAGED: &str = "it is damaged: restore a copy";

    let mut lines = text.split(|byte| *byte == b'\n');
    let json = lines.next().unwrap_or_default();
    if lines.next() != Some(checksum(json).as_bytes()) {
        return Err(DAMAGED);
    }
    let Versioned { version } = serde_json::from_slice(json).map_err(|_| DAMAGED)?;
    if version != VERSION {
        return Err("another version of this program wrote it");
    }
    let state: State = serde_json::from_slice(json).map_err(|_| DAMAGED)?;
    if state
        .pairings
        .iter()
        .any(|pairing| VerifyingKey::from_bytes(&pairing.key).is_err())
    {
        return Err(DAMAGED);
    }
    Ok(state)
}

/// Puts a new file in the place of the old one. The caller must still sync the folder it gets.
fn replace(path: &Path, state: &State) -> io::Result<File> {
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let folder = File::open(folder.unwrap_or(Path::new(".")))?; // before anything has changed

    // Roomy enough not to grow, which would leave copies of the key in memory.
    let mut text = Zeroizing::new(Vec::with_capacity(16 * 1024));
    serde_json::to_writer(&mut *text, state)?;
    let checksum = checksum(&text);
    text.extend(b"\n");
    text.extend(checksum.as_bytes());
    text.extend(b"\n");

    let mut beside = path.as_os_str().to_owned();
    beside.push(".new");
    match fs::remove_file(&beside) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&beside)?;
    check_owner(&file, Path::new(&beside), path)?;
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&beside, path)?;
    Ok(folder)
}

/// Refuses a file that was just made when somebody else owns the state file, and removes it again. The service
/// couldn't read it. Giving it away isn't safe: when root runs this in a folder that the service can write to, a
/// link there can lead anywhere.
pub(crate) fn check_owner(new: &File, name: &Path, state_file: &Path) -> io::Result<()> {
    let owner = match fs::metadata(state_file) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        about => about?.uid(),
    };
    if owner == new.metadata()?.uid() {
        return Ok(());
    }
    fs::remove_file(name)?;
    let why = "another user owns the state file: run this as that user";
    Err(io::Error::new(ErrorKind::PermissionDenied, why))
}

fn checksum(json: &[u8]) -> String {
    hex::encode(&Sha256::digest(json))
}

/// Bytes as text.
pub(crate) mod hex {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use zeroize::Zeroizing;

    pub(crate) fn encode(bytes: &[u8]) -> String {
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            text.extend(
                [byte >> 4, byte & 15].map(|half| char::from_digit(half.into(), 16).unwrap_or('0')),
            );
        }
        text
    }

    pub(crate) fn serialize<S: Serializer>(
        bytes: &impl AsRef<[u8]>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        to.serialize_str(&Zeroizing::new(encode(bytes.as_ref())))
    }

    pub(crate) fn deserialize<'a, D: Deserializer<'a>, T: From<[u8; 32]>>(
        from: D,
    ) -> Result<T, D::Error> {
        let text = <&str>::deserialize(from)?;
        let mut bytes = Zeroizing::new([0; 32]);
        if text.len() != 64 || !text.bytes().all(|digit| digit.is_ascii_hexdigit()) {
            return Err(D::Error::custom("not 64 hex digits"));
        }
        for (byte, digits) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            let digits = str::from_utf8(digits).map_err(D::Error::custom)?;
            *byte = u8::from_str_radix(digits, 16).map_err(D::Error::custom)?;
        }
        Ok(T::from(*bytes))
    }
}
