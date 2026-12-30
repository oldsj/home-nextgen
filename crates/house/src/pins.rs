//! Parents' PINs: the file that they are in, how to set one, and whether a PIN is right. When one may be looked at
//! is another matter: see `hub/unlock.rs`, and the crate `pin`.
//!
//! The file belongs to one user alone. Its first line is JSON, its second the SHA-256 of that. It is always
//! replaced as a whole, by the service, which counts tries in it, and by `house set-pin`. Both can do so at any
//! time, because each reads it anew under a lock first. A file that is missing, isn't right or can't be written
//! means that nobody can do anything with a PIN.
//!
//! A second file holds a secret that goes into every hash. Whoever has only the first can't try a single PIN.
//!
//! Something else can lie where one of these files should be, so nothing here waits for a file to open, takes
//! one that isn't a plain file, or deletes one that it didn't make.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{Error as HashError, PasswordHasher as _, PasswordVerifier as _};
use argon2::{Algorithm, Argon2, Params, Version};
use rules::pins::{Guard, MOST_COUNTS, Saved, TooMany, Tries};
use rules::{Caller, Kind};
use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::settings::{PinFiles, Settings};
use crate::{keys, secrets};

/// The first one had no counts for single screens.
const VERSION: u32 = 2;
/// Looking at a PIN goes through all of them, so there can't be many.
const MOST_PARENTS: usize = 8;
/// Far more than the largest of these files.
const MAX_FILE: u64 = 16 * 1024;
/// What one look costs, for each parent: 19 MB of memory and two rounds, the least that OWASP advises for
/// Argon2id. More wouldn't help much: whoever has the file and the secret tries all million PINs in some hours,
/// or in some more.
const MEMORY_KB: u32 = 19 * 1024;
const ROUNDS: u32 = 2;
/// Whoever types a PIN doesn't wait longer than this either.
const SERVICE_WAITS: Duration = Duration::from_secs(4);

/// Six digits that somebody typed. It has no `Debug`, so that it can't get into a log by mistake.
pub struct Pin([u8; 6]);

impl Pin {
    /// `None` unless it is exactly six digits.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.as_bytes().try_into().ok()?;
        text.bytes()
            .all(|digit| digit.is_ascii_digit())
            .then_some(Self(digits))
    }

    /// Whether it is one of those that somebody would try first. It can't know a birthday.
    fn is_obvious(&self) -> bool {
        // Patterns on the keypad, and others that many people pick.
        const POPULAR: [&[u8; 6]; 12] = [
            b"102030", b"112358", b"123654", b"142536", b"147258", b"147852", b"159357", b"159753",
            b"258456", b"314159", b"789456", b"951753",
        ];
        let [a, b, c, d, e, f] = self.0;
        // 123456, 987654, 135791, 000000: always the same step, after 9 comes 0.
        let step = |from: u8, to: u8| (to + 10 - from) % 10;
        let same_steps = [step(b, c), step(c, d), step(d, e), step(e, f)]
            .iter()
            .all(|it| *it == step(a, b));
        // 121212, 777778, 100000.
        let other = self.0.iter().find(|it| **it != a);
        let two_digits = self.0.iter().all(|it| *it == a || Some(it) == other);
        // 123123, 123321, 112233.
        let twice = [a, b, c] == [d, e, f] || [a, b, c] == [f, e, d];
        let pairs = a == b && c == d && e == f;
        same_steps || two_digits || twice || pairs || POPULAR.contains(&&self.0)
    }
}

/// Goes into every hash, and is never in the file with the hashes. It has no `Debug` either.
struct Secret([u8; 32]);

impl Secret {
    fn read(files: &PinFiles) -> Result<Self, String> {
        let name = files.secret_file.display();
        let open = open_plain(OpenOptions::new().read(true), &files.secret_file);
        let open = open.map_err(|error| match error.kind() {
            ErrorKind::NotFound => format!(
                "the secret isn't there: {name}. Put back the one that the PINs were set with. If there are no \
                 PINs yet, `house new-pin-secret` makes one"
            ),
            _ => format!("{name}: {error}"),
        })?;
        let hex = secrets::read_from(open).map_err(|why| format!("{name}: {why}"))?;
        let bytes = keys::from_hex(&hex);
        bytes
            .map(Self)
            .ok_or_else(|| format!("{name}: it isn't from `house new-pin-secret`"))
    }

    /// Tells whether PINs were set with this one. Nobody can find 32 random bytes from it, just as nobody
    /// finds a caller's key from its hash.
    fn check(&self) -> String {
        let label = b"home-nextgen: which secret the PINs were set with\n";
        keys::to_hex(
            &Sha256::new_with_prefix(label)
                .chain_update(self.0)
                .finalize(),
        )
    }

    fn argon(&self, params: Params) -> Result<Argon2<'_>, String> {
        Argon2::new_with_secret(&self.0, Algorithm::Argon2id, Version::V0x13, params).map_err(text)
    }
}

/// The part of the file that every version has.
#[derive(Deserialize)]
struct Written {
    version: u32,
}

/// What is in the file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Book {
    version: u32,
    /// See [`Secret::check`].
    secret_check: String,
    /// PINs in a row that were wrong, or never turned out to be right.
    wrong: u32,
    /// How much time has passed for sure since the last of them.
    waited_seconds: u64,
    /// The same for each screen alone, by its name in the settings. One that has no wrong ones isn't in here. One
    /// that is gone from the settings is: see [`Guard`].
    screens: BTreeMap<String, Screen>,
    parents: Vec<Parent>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Screen {
    wrong: u32,
    waited_seconds: u64,
}

/// Two are the same only as long as nobody has set the PIN anew: then the salt is another.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Parent {
    pub name: String,
    /// In the usual form, `$argon2id$v=19$...`, with a salt of its own.
    hash: String,
}

impl Book {
    pub fn saved(&self) -> Saved {
        let screens = self.screens.iter().map(|(name, screen)| {
            let tries = Tries {
                wrong: screen.wrong,
                waited: Duration::from_secs(screen.waited_seconds),
            };
            (name.as_str().into(), tries)
        });
        Saved {
            wrong: self.wrong,
            waited: Duration::from_secs(self.waited_seconds),
            screens: screens.collect(),
        }
    }

    /// Rounded down: less time is always safe.
    fn count(&mut self, now: &Saved) {
        self.wrong = now.wrong;
        self.waited_seconds = now.waited.as_secs();
        let screens = now.screens.iter().map(|(name, tries)| {
            let screen = Screen {
                wrong: tries.wrong,
                waited_seconds: tries.waited.as_secs(),
            };
            (name.to_string(), screen)
        });
        self.screens = screens.collect();
    }

    /// Goes on with the counts in here.
    ///
    /// # Errors
    /// When there wouldn't be room for one more of each screen in the settings.
    pub fn guard<'a>(
        &self,
        callers: impl IntoIterator<Item = &'a Caller>,
        devices: Vec<(Arc<str>, Kind)>,
        now: Duration,
    ) -> Result<Guard, String> {
        Guard::start(callers, devices, self.saved(), now).map_err(|TooMany { gone }| {
            format!(
                "the file still counts wrong PINs from {gone} screens that aren't in the settings any more, and \
                 there is no room for the new screens. Give those the names of old ones, or delete the file and \
                 set every PIN again"
            )
        })
    }

    /// Whose PIN this is. It looks at everybody's, so the time that it takes says nothing.
    ///
    /// # Errors
    /// When it couldn't look, such as without enough memory.
    fn whose(&self, pin: &Pin, secret: &Secret) -> Result<Option<&Parent>, String> {
        let mut found = None;
        for parent in &self.parents {
            if is_right(pin, &parent.hash, secret)? {
                found = Some(parent);
            }
        }
        Ok(found)
    }
}

fn hash(pin: &Pin, secret: &Secret, memory_kb: u32, rounds: u32) -> Result<String, String> {
    let salt = random::<16>()?;
    let params = Params::new(memory_kb, rounds, 1, None).map_err(text)?;
    let argon = secret.argon(params)?;
    let hash = argon.hash_password_with_salt(&pin.0, &salt);
    Ok(hash.map_err(text)?.to_string())
}

fn is_right(pin: &Pin, hash: &str, secret: &Secret) -> Result<bool, String> {
    let hash = PasswordHash::new(hash).map_err(text)?;
    // What it costs is in the hash.
    match secret
        .argon(Params::DEFAULT)?
        .verify_password(&pin.0, &hash)
    {
        Ok(()) => Ok(true),
        Err(HashError::PasswordInvalid) => Ok(false),
        Err(error) => Err(text(error)),
    }
}

/// Whether we made this hash. One that asks for more memory could stop the whole service.
fn is_ours(hash: &str) -> bool {
    let Ok(hash) = PasswordHash::new(hash) else {
        return false;
    };
    let fits = |params: Params| {
        params.m_cost() <= MEMORY_KB && params.t_cost() <= ROUNDS && params.p_cost() == 1
    };
    hash.algorithm.as_str() == "argon2id"
        && hash.version == Some(Version::V0x13.into())
        && hash.salt.is_some()
        && hash
            .hash
            .is_some_and(|hash| hash.len() == Params::DEFAULT_OUTPUT_LEN)
        && Params::try_from(&hash).is_ok_and(fits)
}

/// The file, for the service. Reading and writing it can take a while, so never do that while the house is
/// locked.
pub(crate) struct PinFile {
    files: PinFiles,
    /// Holds a file that only one service can have. Two that count for themselves would give twice as many tries.
    ours: Mutex<Option<File>>,
}

/// Whose PIN it is, or `None` when it is wrong.
///
/// As long as this lives, nobody can take a PIN away or change one. So keep it until the unlock is on its way, or
/// the pass is given: then `forget-pin` can't say "done" in between.
pub(crate) struct Looked {
    pub parent: Option<Parent>,
    _lock: File,
}

/// Everybody who has a PIN. As long as this lives, that stays so, as with [`Looked`].
pub(crate) struct Parents {
    all: Vec<Parent>,
    _lock: File,
}

impl Parents {
    /// Whether this one still has that same PIN.
    pub fn have(&self, parent: &Parent) -> bool {
        self.all.contains(parent)
    }
}

impl PinFile {
    pub fn new(files: PinFiles) -> Self {
        Self {
            files,
            ours: Mutex::new(None),
        }
    }

    /// # Errors
    /// When it is missing or not right, there is no PIN in it, or another service uses it. No error quotes it.
    pub fn open(&self) -> Result<Book, String> {
        self.read().map(|(book, _)| book)
    }

    fn read(&self) -> Result<(Book, Secret), String> {
        let mut ours = self.ours.lock().unwrap_or_else(PoisonError::into_inner);
        if ours.is_none() {
            // Where nobody has set a PIN, there is nothing to own.
            read_all(&self.files)?;
            let file = open_beside(&self.files.file, SERVICE)?;
            file.try_lock().map_err(|_| "another service uses it")?;
            *ours = Some(file);
        }
        // Only now: the service that had it until a moment ago may just have counted a try.
        read_all(&self.files)
    }

    /// Saves how many tries there were. It asks for that only when nobody else can write any more, so an older
    /// number never replaces a newer one.
    ///
    /// # Errors
    /// When the file isn't right, or can't be written. Then nobody may look at a PIN.
    pub fn save(&self, now: impl FnOnce() -> Option<Saved>) -> Result<(), String> {
        let lock = lock_soon(&self.files.file)?;
        let now = now().ok_or("nobody counts the tries")?;
        self.save_under(&lock, &now).map(drop)
    }

    fn save_under(&self, _lock: &File, now: &Saved) -> Result<(Book, Secret), String> {
        let (mut book, secret) = self.read()?;
        book.count(now);
        replace(&self.files.file, &book)?;
        Ok((book, secret))
    }

    /// Looks at a PIN. The try is saved first, or nobody looks. One look at a time, because each needs its
    /// memory.
    ///
    /// `now` says `None` when this look is over, because nobody waits for it any more. Then nobody looks either, and the
    /// answer is `None`. It is asked again after saving, which can take a while.
    ///
    /// # Errors
    /// When nobody could look.
    pub fn look(
        &self,
        pin: &Pin,
        now: impl Fn() -> Option<Saved>,
    ) -> Result<Option<Looked>, String> {
        let lock = lock_soon(&self.files.file)?;
        let Some(tries) = now() else {
            return Ok(None);
        };
        let (book, secret) = self.save_under(&lock, &tries)?;
        if now().is_none() {
            return Ok(None);
        }
        Ok(Some(Looked {
            parent: book.whose(pin, &secret)?.cloned(),
            _lock: lock,
        }))
    }

    /// # Errors
    /// The same as for [`PinFile::open`].
    pub fn parents(&self) -> Result<Parents, String> {
        let lock = lock_soon(&self.files.file)?;
        let (book, _) = self.read()?;
        Ok(Parents {
            all: book.parents,
            _lock: lock,
        })
    }
}

/// The file, and the secret that belongs to it.
fn read_all(files: &PinFiles) -> Result<(Book, Secret), String> {
    let secret = Secret::read(files)?;
    let book = read_with(files, &secret)?;
    let book = book.ok_or("there is no such file: `house set-pin` makes it")?;
    if book.parents.is_empty() {
        return Err("nobody has a PIN: `house set-pin` sets one".into());
    }
    Ok((book, secret))
}

/// `None`: there is no such file. With another secret every right PIN would look wrong, and count.
fn read_with(files: &PinFiles, secret: &Secret) -> Result<Option<Book>, String> {
    let book = read(&files.file)?;
    if book
        .as_ref()
        .is_some_and(|book| book.secret_check != secret.check())
    {
        return Err(format!(
            "the PINs were set with another secret than the one in {}. Put the old one back. If it is lost, \
             delete {} and set every PIN again",
            files.secret_file.display(),
            files.file.display(),
        ));
    }
    Ok(book)
}

/// Whether the service could use the files in these settings. `Ok` too when there are none in them.
///
/// # Errors
/// When one is missing or not right.
pub fn check(settings: &Settings) -> Result<(), String> {
    let Some(files) = &settings.pins else {
        return Ok(());
    };
    let (book, _) = read_all(files)?;
    let callers = settings.callers.iter().map(|known| &*known.caller);
    book.guard(callers, Vec::new(), Duration::ZERO).map(drop)
}

/// Makes a new secret, in a new file.
///
/// # Errors
/// When there is something in its place already: whoever loses a secret has to set every PIN again.
pub fn new_secret(file: &Path) -> Result<(), String> {
    let secret = keys::to_hex(&random::<32>()?);
    let mut open = OpenOptions::new();
    let mut made = open
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .map_err(text)?;
    let done = made.write_all(format!("{secret}\n").as_bytes());
    done.and_then(|()| made.sync_all()).map_err(|error| {
        // Half a secret would only be in the way.
        let _ = fs::remove_file(file);
        text(error)
    })
}

/// Gives this parent this PIN, in place of the one before. The service needs no restart.
///
/// # Errors
/// When the PIN isn't six digits, or is too easy to guess, or a file isn't right.
pub fn set(settings: &Settings, name: &str, typed: &str) -> Result<(), String> {
    set_with(settings, name, typed, MEMORY_KB, ROUNDS)
}

pub(crate) fn set_with(
    settings: &Settings,
    name: &str,
    typed: &str,
    memory_kb: u32,
    rounds: u32,
) -> Result<(), String> {
    let files = files(settings)?;
    if !crate::settings::is_simple(name) {
        return Err("a name is 1 to 40 lower-case letters, digits and dashes".into());
    }
    let pin = Pin::parse(typed).ok_or("a PIN is exactly six digits")?;
    if pin.is_obvious() {
        return Err("that one is too easy to guess: choose another".into());
    }
    let secret = Secret::read(files)?;
    let hash = hash(&pin, &secret, memory_kb, rounds)?;
    let _lock = lock(&files.file)?;
    let mut book = read_with(files, &secret)?.unwrap_or_else(|| Book {
        version: VERSION,
        secret_check: secret.check(),
        wrong: 0,
        waited_seconds: 0,
        screens: BTreeMap::new(),
        parents: Vec::new(),
    });
    book.parents.retain(|parent| parent.name != name);
    if book.parents.len() >= MOST_PARENTS {
        return Err(format!("there are {MOST_PARENTS} already"));
    }
    if book.whose(&pin, &secret)?.is_some() {
        // The log couldn't tell who it was.
        return Err("this one can't be used here: choose another".into());
    }
    book.parents.push(Parent {
        name: name.to_owned(),
        hash,
    });
    replace(&files.file, &book)
}

/// From now on this parent has no PIN. It works without the secret too.
///
/// # Errors
/// When there is none with this name, or the file isn't right.
pub fn forget(settings: &Settings, name: &str) -> Result<(), String> {
    let path = &files(settings)?.file;
    let _lock = lock(path)?;
    let mut book = read(path)?.ok_or("there is no such file")?;
    let before = book.parents.len();
    book.parents.retain(|parent| parent.name != name);
    if book.parents.len() == before {
        return Err(format!("{name} has no PIN"));
    }
    replace(path, &book)
}

fn files(settings: &Settings) -> Result<&PinFiles, String> {
    let files = settings.pins.as_ref();
    files.ok_or_else(|| "there is no [pins] in the settings".into())
}

fn text(error: impl Display) -> String {
    error.to_string()
}

fn random<const MANY: usize>() -> Result<[u8; MANY], String> {
    let mut bytes = [0; MANY];
    getrandom::fill(&mut bytes).map_err(text)?;
    Ok(bytes)
}

/// What the files beside it end with, which are only there to be locked.
const LOCK: &str = ".lock";
const SERVICE: &str = ".service";

/// All that is written, or made to be locked. The names in between are new each time.
pub(crate) fn written(file: &Path) -> [PathBuf; 3] {
    [file.to_owned(), beside(file, LOCK), beside(file, SERVICE)]
}

pub(crate) fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(ending);
    name.into()
}

/// Opening a pipe would wait until somebody writes into it.
fn open_plain(open: &mut OpenOptions, path: &Path) -> io::Result<File> {
    const DONT_WAIT: i32 = OFlags::NONBLOCK.bits() as i32;
    let file = open.custom_flags(DONT_WAIT).open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::other("it isn't a plain file"))
    }
}

/// Nobody else changes the file for as long as the result lives. It waits for whoever does so now.
fn lock(path: &Path) -> Result<File, String> {
    let file = open_beside(path, LOCK)?;
    file.lock().map_err(text)?;
    Ok(file)
}

/// The same for the service, which gives up after a while. Each ticket comes through here, and a program that hangs
/// must not keep a thread for each of them.
fn lock_soon(path: &Path) -> Result<File, String> {
    let file = open_beside(path, LOCK)?;
    let began = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if began.elapsed() < SERVICE_WAITS => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return Err("another program keeps it locked".into()),
            Err(TryLockError::Error(error)) => return Err(text(error)),
        }
    }
}

/// An empty file, only there to be locked.
fn open_beside(path: &Path, ending: &str) -> Result<File, String> {
    let name = beside(path, ending);
    let mut open = OpenOptions::new();
    open.write(true).mode(0o600);
    match open.create_new(true).open(&name) {
        Ok(file) => {
            check_owner(&file, &name, path)?;
            Ok(file)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            open_plain(open.create_new(false), &name)
                .map_err(|error| format!("{}: {error}", name.display()))
        }
        Err(error) => Err(text(error)),
    }
}

/// `None`: there is no such file.
fn read(path: &Path) -> Result<Option<Book>, String> {
    const DAMAGED: &str = "it is damaged: restore a copy, or delete it and set every PIN again";
    let file = match open_plain(OpenOptions::new().read(true), path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        file => file.map_err(text)?,
    };
    if file.metadata().map_err(text)?.permissions().mode() & 0o077 != 0 {
        return Err("other users may open it: chmod 600".into());
    }
    let mut all = Vec::new();
    file.take(MAX_FILE).read_to_end(&mut all).map_err(text)?;
    let mut lines = all.split(|byte| *byte == b'\n');
    let json = lines.next().unwrap_or_default();
    if lines.next() != Some(checksum(json).as_bytes()) {
        return Err(DAMAGED.into());
    }
    let Written { version } = serde_json::from_slice(json).map_err(|_| DAMAGED)?;
    if version != VERSION {
        return Err(
            "another version of this program wrote it: use that one, or delete the file and set every PIN again".into(),
        );
    }
    let book: Book = serde_json::from_slice(json).map_err(|_| DAMAGED)?;
    let too_many = book.parents.len() > MOST_PARENTS || book.screens.len() > MOST_COUNTS;
    if too_many || !book.parents.iter().all(|it| is_ours(&it.hash)) {
        return Err(DAMAGED.into());
    }
    Ok(Some(book))
}

/// Puts a new file in the place of the old one. After this it is on the disk, also when the power fails. Only for
/// whoever has the lock.
fn replace(path: &Path, book: &Book) -> Result<(), String> {
    let folder = path.parent().filter(|it| !it.as_os_str().is_empty());
    let folder = folder.unwrap_or(Path::new("."));
    remove_leftovers(folder, path);
    let folder = File::open(folder).map_err(text)?;
    let mut all = serde_json::to_vec(book).map_err(text)?;
    let checksum = checksum(&all);
    all.extend(format!("\n{checksum}\n").bytes());

    let new = beside(path, &format!(".{}{NEW}", keys::to_hex(&random::<16>()?)));
    let mut open = OpenOptions::new();
    // It never opens one that is there already.
    let mut file = open
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)
        .map_err(text)?;
    check_owner(&file, &new, path)?;
    let done = file.write_all(&all).and_then(|()| file.sync_all());
    if let Err(error) = done.and_then(|()| fs::rename(&new, path)) {
        let _ = fs::remove_file(&new);
        return Err(text(error));
    }
    folder.sync_all().map_err(text)
}

/// How the name of a new file ends, until it is in its place. Before that are 32 random digits.
const NEW: &str = ".new";

/// When the program is killed at the wrong moment, a new file stays that never got into its place. Nobody else
/// makes such a name, and nobody is using one now: that takes the lock. One that can't be removed does no harm.
fn remove_leftovers(folder: &Path, path: &Path) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let is_ours = |file: &str| {
        let random = file.strip_prefix(name).and_then(|it| it.strip_prefix('.'));
        let random = random.and_then(|it| it.strip_suffix(NEW));
        random.is_some_and(|it| {
            it.len() == 32 && it.bytes().all(|it| matches!(it, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        if file.file_name().to_str().is_some_and(is_ours) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// Refuses a file that was just made when somebody else owns the one with the PINs, and removes it again. The
/// service couldn't read it.
fn check_owner(new: &File, name: &Path, pins: &Path) -> Result<(), String> {
    let owner = match fs::metadata(pins) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        about => about.map_err(text)?.uid(),
    };
    if owner == new.metadata().map_err(text)?.uid() {
        return Ok(());
    }
    fs::remove_file(name).map_err(text)?;
    Err("another user owns it: run this as that user".into())
}

fn checksum(json: &[u8]) -> String {
    keys::to_hex(&Sha256::digest(json))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::cell::Cell;
    use std::process::Command;
    use std::sync::mpsc::channel;

    /// One for a test, with nothing in it but a secret.
    pub struct Folder(PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            let name = format!("house-pins-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();
            let folder = Self(path);
            new_secret(&folder.secret()).unwrap();
            folder
        }

        pub fn pins(&self) -> PathBuf {
            self.0.join("pins.json")
        }

        pub fn secret(&self) -> PathBuf {
            self.0.join("secret")
        }

        pub fn new_secret(&self) {
            fs::remove_file(self.secret()).unwrap();
            new_secret(&self.secret()).unwrap();
        }

        /// Whether nobody has it locked.
        pub fn is_free(&self) -> bool {
            let file = File::open(beside(&self.pins(), LOCK)).unwrap();
            file.try_lock().is_ok()
        }

        /// Whether a service has it.
        pub fn is_in_use(&self) -> bool {
            let file = File::open(beside(&self.pins(), SERVICE)).unwrap();
            file.try_lock().is_err()
        }

        pub fn allow(&self, mode: u32) {
            fs::set_permissions(self.pins(), fs::Permissions::from_mode(mode)).unwrap();
        }

        /// Whether nobody can put another file in it.
        pub fn close(&self, closed: bool) {
            let mode = if closed { 0o500 } else { 0o700 };
            fs::set_permissions(&self.0, fs::Permissions::from_mode(mode)).unwrap();
        }

        fn files(&self) -> PinFiles {
            PinFiles {
                file: self.pins(),
                secret_file: self.secret(),
            }
        }

        fn settings(&self) -> Settings {
            let text = format!(
                "listen = \"127.0.0.1:0\"\ndevices = []\n[pins]\nfile = {:?}\nsecret_file = {:?}",
                self.pins(),
                self.secret()
            );
            Settings::parse(&text).unwrap()
        }

        fn set(&self, name: &str, pin: &str) -> Result<(), String> {
            set_with(&self.settings(), name, pin, 8, 1)
        }

        fn whose(&self, pin: &str) -> Option<String> {
            let (book, secret) = read_all(&self.files()).unwrap();
            let whose = book.whose(&Pin::parse(pin).unwrap(), &secret).unwrap();
            whose.map(|parent| parent.name.clone())
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What a restart would find.
    pub fn saved(folder: &Folder) -> Saved {
        read(&folder.pins()).unwrap().unwrap().saved()
    }

    /// Nobody else can write the file until this is gone.
    pub fn hold(folder: &Folder) -> File {
        lock(&folder.pins()).unwrap()
    }

    /// All of them on the wall.
    fn wrong(wrong: u32) -> Saved {
        let waited = Duration::from_secs(70);
        Saved {
            wrong,
            waited,
            screens: [("wall".into(), Tries { wrong, waited })].into(),
        }
    }

    #[test]
    fn each_parent_has_one_pin_and_nobody_the_same() {
        let folder = Folder::new("set");
        folder.set("ezra", "407162").unwrap();
        // The service counts, and that stays when somebody gets a new PIN.
        let service = PinFile::new(folder.files());
        service.save(|| Some(wrong(3))).unwrap();
        folder.set("noor", "918304").unwrap();
        folder.set("noor", "407162").unwrap_err();
        assert_eq!(folder.whose("918304").unwrap(), "noor");
        folder.set("ezra", "550183").unwrap();
        assert_eq!(folder.whose("407162"), None);
        assert_eq!(folder.whose("550183").unwrap(), "ezra");
        assert_eq!(saved(&folder), wrong(3));

        forget(&folder.settings(), "ezra").unwrap();
        forget(&folder.settings(), "ezra").unwrap_err();
        assert_eq!(folder.whose("550183"), None);

        let all = fs::read_to_string(folder.pins()).unwrap();
        let secret = fs::read_to_string(folder.secret()).unwrap();
        assert!(!all.contains("918304") && all.contains("$argon2id$"));
        assert!(!all.contains(secret.trim()));
        for file in fs::read_dir(&folder.0).unwrap() {
            let mode = file.unwrap().metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn only_six_digits_that_are_not_the_first_to_try() {
        for text in ["", "40716", "4071620", "40716a", " 40716", "４07162"] {
            assert!(Pin::parse(text).is_none(), "{text}");
        }
        let is_obvious = |text| Pin::parse(text).unwrap().is_obvious();
        for text in [
            "000000", "123456", "654321", "789012", "135791", "121212", "100000", "777778",
            "112211", "123123", "123321", "112233", "998877", "147258", "159753",
        ] {
            assert!(is_obvious(text), "{text}");
        }
        for text in ["407162", "550183", "918304", "112234"] {
            assert!(!is_obvious(text), "{text}");
        }
    }

    #[test]
    fn a_file_that_is_not_ours_is_refused() {
        let folder = Folder::new("ours");
        folder.set("ezra", "407162").unwrap();
        // One look at this would take all the memory there is.
        let pin = Pin::parse("918304").unwrap();
        let (mut book, secret) = read_all(&folder.files()).unwrap();
        book.parents[0].hash = hash(&pin, &secret, 2 * MEMORY_KB, 1).unwrap();
        replace(&folder.pins(), &book).unwrap();
        check(&folder.settings()).unwrap_err();
        folder.set("noor", "407162").unwrap_err();
        // And the usual ones are fine.
        book.parents[0].hash = hash(&pin, &secret, MEMORY_KB, ROUNDS).unwrap();
        replace(&folder.pins(), &book).unwrap();
        assert_eq!(folder.whose("918304").unwrap(), "ezra");
        assert_eq!(folder.whose("918305"), None);
    }

    #[test]
    fn a_file_with_as_much_as_there_can_be_is_read_and_one_from_before_is_not() {
        let folder = Folder::new("full-file");
        for number in 0..MOST_PARENTS {
            let name = format!("ezra-{number:0>35}");
            folder.set(&name, &format!("40716{number}")).unwrap();
        }
        let most = Tries {
            wrong: u32::MAX,
            waited: Duration::from_secs(u64::MAX / 1_000_000_000),
        };
        let screens = (0..MOST_COUNTS).map(|it| (format!("wall-{it:0>35}").into(), most));
        let all = Saved {
            wrong: most.wrong,
            waited: most.waited,
            screens: screens.collect(),
        };
        let service = PinFile::new(folder.files());
        service.save(|| Some(all.clone())).unwrap();
        assert_eq!(service.open().unwrap().saved(), all);

        // It had no counts for single screens.
        let json = r#"{"version":1,"secret_check":"","wrong":4,"waited_seconds":0,"parents":[]}"#;
        let old = format!("{json}\n{}\n", checksum(json.as_bytes()));
        fs::write(folder.pins(), &old).unwrap();
        for why in [
            service.open().err().unwrap(),
            folder.set("noor", "918304").unwrap_err(),
        ] {
            assert!(why.contains("another version"), "{why}");
        }
        assert_eq!(fs::read_to_string(folder.pins()).unwrap(), old);
    }

    #[test]
    fn a_secret_is_made_once_and_belongs_to_its_pins() {
        let folder = Folder::new("made-once");
        let first = fs::read(folder.secret()).unwrap();
        new_secret(&folder.secret()).unwrap_err();
        assert_eq!(fs::read(folder.secret()).unwrap(), first);
        folder.set("ezra", "407162").unwrap();
        folder.new_secret();
        assert_ne!(fs::read(folder.secret()).unwrap(), first);
        let why = check(&folder.settings()).unwrap_err();
        assert!(why.contains("another secret"), "{why}");
        // Or half of the PINs would need the one, and half the other.
        folder.set("noor", "918304").unwrap_err();
        // The check value isn't what tells right PINs from wrong ones: without the secret, nothing can.
        let (mut book, old) = (read(&folder.pins()).unwrap().unwrap(), folder.files());
        let new = Secret::read(&old).unwrap();
        book.secret_check = new.check();
        let pin = Pin::parse("407162").unwrap();
        assert!(book.whose(&pin, &new).unwrap().is_none());
    }

    /// When a service hands over, the last try of the old one counts for the new one.
    #[test]
    fn the_next_service_misses_no_try() {
        let folder = Folder::new("next");
        folder.set("ezra", "407162").unwrap();
        let mut old = PinFile::new(folder.files());
        old.open().unwrap();
        for tries in 1..100 {
            let new = PinFile::new(folder.files());
            let begins = thread::spawn(move || {
                loop {
                    if let Ok(book) = new.open() {
                        return (new, book.wrong);
                    }
                }
            });
            old.save(|| Some(wrong(tries))).unwrap();
            drop(old);
            let found;
            (old, found) = begins.join().unwrap();
            assert_eq!(found, tries);
        }
    }

    #[test]
    fn a_pin_that_is_taken_away_unlocks_nothing_from_then_on() {
        let folder = Folder::new("taken");
        folder.set("ezra", "407162").unwrap();
        folder.set("noor", "918304").unwrap();
        let service = PinFile::new(folder.files());
        let pin = Pin::parse("407162").unwrap();
        let looked = service.look(&pin, || Some(wrong(1))).unwrap().unwrap();
        let parent = looked.parent.as_ref();
        assert!(parent.is_some_and(|parent| parent.name == "ezra"));
        let settings = folder.settings();
        let (says, done) = channel();
        let forgets = thread::spawn(move || {
            forget(&settings, "ezra").unwrap();
            says.send(()).unwrap();
        });
        // Not done, as long as this look could still unlock.
        done.recv_timeout(Duration::from_millis(50)).unwrap_err();
        drop(looked);
        forgets.join().unwrap();
        let looked = service.look(&pin, || Some(wrong(1))).unwrap().unwrap();
        assert!(looked.parent.is_none());
    }

    /// The PIN is right, so a look that went on would say whose it is.
    #[test]
    fn nobody_looks_at_a_pin_once_the_look_is_over() {
        let folder = Folder::new("over");
        folder.set("ezra", "407162").unwrap();
        let service = PinFile::new(folder.files());
        let pin = Pin::parse("407162").unwrap();
        assert!(service.look(&pin, || None).unwrap().is_none());
        assert_eq!(saved(&folder).wrong, 0);
        // It ends while the count is saved.
        let asked = Cell::new(0);
        let once = || {
            asked.set(asked.get() + 1);
            (asked.get() == 1).then(|| wrong(1))
        };
        assert!(service.look(&pin, once).unwrap().is_none());
        assert_eq!((asked.get(), saved(&folder).wrong), (2, 1));
    }

    #[test]
    fn nothing_is_deleted_or_waited_for_that_is_not_ours() {
        let folder = Folder::new("others");
        let not_ours = ["pins.json.new", "pins.json.0123.new", "ins.json"];
        for name in not_ours {
            fs::write(folder.0.join(name), "a letter").unwrap();
        }
        // The program was killed before this one got into its place.
        let left = folder.0.join(format!("pins.json.{}.new", "0f".repeat(16)));
        fs::write(&left, "").unwrap();
        folder.set("ezra", "407162").unwrap();
        assert!(!left.exists());
        for name in not_ours {
            assert_eq!(fs::read(folder.0.join(name)).unwrap(), b"a letter");
        }

        // A pipe that nobody writes into.
        for path in [
            folder.pins(),
            folder.secret(),
            beside(&folder.pins(), LOCK),
            beside(&folder.pins(), SERVICE),
        ] {
            let real = fs::read(&path).unwrap_or_default();
            let _ = fs::remove_file(&path);
            assert!(
                Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            let service = PinFile::new(folder.files());
            let (says, done) = channel();
            thread::spawn(move || says.send(service.save(|| Some(wrong(1))).is_ok()));
            assert!(!done.recv_timeout(Duration::from_secs(10)).unwrap());
            fs::remove_file(&path).unwrap();
            fs::write(&path, real).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        check(&folder.settings()).unwrap();
    }

    #[test]
    fn the_settings_give_its_name_to_nothing_else() {
        let folder = Folder::new("names");
        let settings = |pins: &str, secret: &str, more: &str| {
            let text = format!(
                "listen = \"127.0.0.1:0\"\ndevices = [{{ name = \"sea-fan\", kind = \"fan\", homekit_id = 2 }}]\n\
                 callers = [{{ name = \"apple\", may = [\"read\"] }}]\n{more}\n[homekit]\ncaller = \"apple\"\n\
                 name = \"Tide Cottage\"\nlisten = \"127.0.0.1:0\"\nstate_file = \"bridge.json\"\n\
                 setup_code_file = \"code\"\n[pins]\nfile = \"{pins}\"\nsecret_file = \"{secret}\""
            );
            let file = folder.0.join("house.toml");
            fs::write(&file, text).unwrap();
            Settings::read(&file)
                .map(drop)
                .map_err(|error| error.to_string())
        };
        settings("pins.json", "secret", "").unwrap();
        for (pins, secret, more) in [
            ("same", "same", ""),
            ("bridge.json", "secret", ""),
            ("bridge.json.new", "secret", ""),
            ("./code", "secret", ""),
            ("house.toml", "secret", ""),
            ("pins.json", "bridge.json.new", ""),
            ("pins.json", "pins.json.lock", ""),
            (
                "pins.json",
                "secret",
                "clock_is_set_file = \"pins.json.service\"",
            ),
        ] {
            let why = settings(pins, secret, more).unwrap_err();
            assert!(why.contains(" name "), "{pins} {secret} {more}: {why}");
        }
    }
}
