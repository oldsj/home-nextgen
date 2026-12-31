//! Apple Home as a front end. It shows the devices that have a `homekit_id`, and acts as one caller
//! with that caller's permissions, like everybody else.
//!
//! Apple Home doesn't say who pressed a button, or whether it was one of its own automations. So
//! all of it counts as a person.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs::{self, DirBuilder};
use std::future::poll_fn;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::Poll;
use std::time::Duration;

use homekit::{
    Accessory, Bridge, Config, Contact, Devices, Info, Leak as Water, LockState, LockTarget,
    Property, Refusal, SetupCode, State as Shown,
};
use rules::{Bolt, Command, Door, Kind, Leak, Level, Setting, State, Turn};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::hub::{Changes, Device, Front, Hub, SendError};
use crate::settings::Apple;
use crate::{announcer, log, probe};

/// A bolt takes longer to move than Apple Home likes to wait. When nothing was wrong for this long,
/// the order counts as accepted, and what came of it follows as a change.
const ACCEPTED_AFTER: Duration = Duration::from_secs(1);
/// After it couldn't start.
const TRY_AGAIN: Duration = Duration::from_secs(10);
/// The same reason, in the log.
const SAY_AGAIN: Duration = Duration::from_secs(60 * 60);
/// How often it looks whether Apple Home can reach it.
const LOOK: Duration = Duration::from_secs(60);
/// Somebody hears of it when Apple Home couldn't for this long. A restart of the service takes seconds,
/// and one of the computer or the router a few minutes.
const TOO_LONG: Duration = Duration::from_secs(10 * 60);
/// The same when no home hub gets in. A restart of the hub or the router takes some minutes, and an update of
/// one can take longer. The rules go on without it, so there is no hurry.
const NO_HUB_TOO_LONG: Duration = Duration::from_secs(30 * 60);

type Error = Box<dyn std::error::Error>;

/// Makes the bridge's identity and a random setup code, once, and returns the code. It never
/// replaces them: with a new identity, everyone has to set up the whole home again.
///
/// When only the code is missing, it makes a new one. Either the first try was cut short, or the
/// code is lost. The identity stays, and so does everyone who is paired.
///
/// # Errors
/// When the code is there already, or a file can't be written.
pub fn create(apple: &Apple) -> Result<String, Error> {
    let code_file = &apple.setup_code_file;
    // What a full disk or a power cut left of the first try.
    let is_empty = || fs::symlink_metadata(code_file).is_ok_and(|it| it.is_file() && it.len() == 0);
    if code_file.try_exists()? && !is_empty() {
        return Err(format!("{}: it is there already", code_file.display()).into());
    }
    for file in [&apple.state_file, code_file] {
        if let Some(folder) = file.parent().filter(|it| !it.as_os_str().is_empty()) {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)?;
        }
    }
    match homekit::create_state(&apple.state_file) {
        Ok(()) => {}
        Err(homekit::Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{}: {error}", apple.state_file.display()).into()),
    }
    let code = random_code()?;
    if is_empty() {
        fs::remove_file(code_file)?;
    }
    let mut file = homekit::create_beside(&apple.state_file, code_file)?;
    writeln!(file, "{code}")?;
    file.sync_all()?;
    Ok(code)
}

/// Forgets everyone who is paired, and opens pairing again. The identity and the setup code stay.
///
/// # Errors
/// While the service is running, or when the state file can't be read or written.
pub fn forget_controllers(apple: &Apple) -> Result<(), Error> {
    let file = &apple.state_file;
    homekit::forget_controllers(file).map_err(|error| format!("{}: {error}", file.display()).into())
}

fn random_code() -> Result<String, Error> {
    loop {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(|_| "no random numbers")?;
        let digits = format!("{:08}", u64::from_le_bytes(bytes) % 100_000_000);
        let (first, rest) = digits.split_at(3);
        let (second, third) = rest.split_at(2);
        let code = format!("{first}-{second}-{third}");
        // It refuses the easy ones, so take another.
        if SetupCode::new(&code).is_ok() {
            return Ok(code);
        }
    }
}

fn read_code(path: &Path) -> Result<SetupCode, Error> {
    if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("other users may read it: chmod 600".into());
    }
    Ok(SetupCode::new(fs::read_to_string(path)?.trim())?)
}

/// Shows the house in Apple Home, for as long as the house runs.
///
/// When it can't start, it says why, now and every hour, and tries again. A network that isn't up
/// yet, or a missing file, must not stop the rules.
pub async fn serve(apple: Apple, hub: &Hub) -> Infallible {
    let started = OnceLock::new();
    tokio::select! {
        never = keep_showing(&apple, hub, &started) => never,
        never = keep_looking(&apple, hub, &started) => never,
    }
}

/// The bridge, once it has started.
type Started = OnceLock<Bridge<Arc<House>>>;

/// Whether Apple Home can reach the bridge, for a warning. That the bridge has started isn't enough: it goes on
/// when its address goes away. And the address alone isn't either: another program can listen there.
///
/// If the settings say that there is a home hub, also whether that gets in, for a warning of its own.
async fn keep_looking(apple: &Apple, hub: &Hub, started: &Started) -> Infallible {
    let (mut absence, mut home_hub) = (Absence::default(), HomeHub::default());
    loop {
        let bridge = match started.get() {
            Some(bridge) if probe::is_open_here(apple.listen).await => Some(bridge),
            _ => None,
        };
        absence.look(hub, bridge.is_some());
        if apple.home_hub {
            let paired = bridge.filter(|bridge| bridge.paired());
            home_hub.look(hub, paired.map(|bridge| bridge.verified() > 0));
        }
        sleep(LOOK).await;
    }
}

/// How long Apple Home hasn't been able to reach the house.
#[derive(Default)]
pub(crate) struct Absence {
    since: Option<Instant>,
    told: bool,
}

impl Absence {
    pub fn look(&mut self, hub: &Hub, is_there: bool) {
        if is_there {
            self.since = None;
            if std::mem::take(&mut self.told) {
                log(format_args!("homekit: the alert is over"));
                hub.no_apple_home(true);
            }
        } else if self.since.get_or_insert_with(Instant::now).elapsed() >= TOO_LONG && !self.told {
            self.told = true;
            log(format_args!(
                "ALERT homekit: Apple Home can't reach the house, for {} minutes now",
                TOO_LONG.as_secs() / 60
            ));
            hub.no_apple_home(false);
        }
    }
}

/// How long no home hub has got in. The bridge doesn't say who is connected, so a phone counts as one too.
///
/// That is why the warning is only over when somebody was there for just as long. Otherwise each phone that
/// comes by while the hub is out would bring another warning after it left, and that says who is home.
#[derive(Default)]
pub(crate) struct HomeHub {
    /// It was told that none gets in.
    told: bool,
    /// Since when it has been the other way around.
    since: Option<Instant>,
    sleeps: u64,
}

impl HomeHub {
    /// `None`: nobody can get in, or nobody is paired. Then the time begins again, and so it does when the
    /// computer slept or its clock jumped.
    pub fn look(&mut self, hub: &Hub, gets_in: Option<bool>) {
        let sleeps = hub.sleeps();
        let slept = std::mem::replace(&mut self.sleeps, sleeps) != sleeps;
        if slept || gets_in != Some(self.told) {
            self.since = None;
            return;
        }
        if self.since.get_or_insert_with(Instant::now).elapsed() < NO_HUB_TOO_LONG {
            return;
        }
        self.since = None;
        self.told = !self.told;
        if self.told {
            log(format_args!(
                "ALERT homekit: no home hub gets in, for {} minutes now",
                NO_HUB_TOO_LONG.as_secs() / 60
            ));
        } else {
            log(format_args!(
                "homekit: the alert about the home hub is over"
            ));
        }
        hub.no_home_hub(!self.told);
    }
}

async fn keep_showing(apple: &Apple, hub: &Hub, started: &Started) -> Infallible {
    let mut said: Option<(String, Instant)> = None;
    loop {
        let Err(error) = show(apple, hub, started).await;
        let error = error.to_string();
        let known = said
            .as_ref()
            .is_some_and(|(said, at)| *said == error && at.elapsed() < SAY_AGAIN);
        if !known {
            log(format_args!("homekit: not in Apple Home: {error}"));
            said = Some((error, Instant::now()));
        }
        sleep(TRY_AGAIN).await;
    }
}

/// It never returns, unless it can't start: a file is missing or wrong, or the address is taken or
/// isn't on the network in the settings.
async fn show(apple: &Apple, hub: &Hub, started: &Started) -> Result<Infallible, Error> {
    if apple.announce_on.is_none() && !apple.listen.ip().is_loopback() {
        return Err("only an address of this computer".into());
    }
    let (house, mut told) = House::new(apple, hub).ok_or("no such caller")?;
    let house = Arc::new(house);
    let (mut config, accessories) = prepare(apple)?;
    if let Some(network) = &apple.announce_on {
        config = config.announce(announcer::start(network, apple.listen.ip())?);
    }

    let mut changes = house.front.changes();
    let bridge = Bridge::start(config, &accessories, Arc::clone(&house)).await?;
    let bridge = started.get_or_init(|| bridge);
    log(format_args!("homekit: listening on {}", bridge.address()));
    if let Some(network) = &apple.announce_on {
        log(format_args!("homekit: everyone on {network} can see it"));
    }

    loop {
        let (id, states) = house.news(&mut changes, &mut told).await;
        for state in states {
            if let Err(error) = bridge.changed(id, state) {
                log(format_args!("homekit: {error}"));
            }
        }
    }
}

/// Whether the files for Apple Home are there and right. It changes nothing, and may run beside the
/// service.
///
/// # Errors
/// For what would keep the house out of Apple Home, apart from the network.
pub fn check(apple: &Apple) -> Result<(), Error> {
    let (config, accessories) = prepare(apple)?;
    Ok(homekit::check(&config, &accessories)?)
}

/// Everything for the bridge that doesn't need the network.
fn prepare(apple: &Apple) -> Result<(Config, Vec<Accessory>), Error> {
    let code_file = &apple.setup_code_file;
    for file in [&apple.state_file, code_file] {
        // Only when it isn't there. Nobody should make a new bridge because something else is wrong.
        if !file.try_exists()? {
            let file = file.display();
            return Err(format!(
                "{file}: it isn't there. The first time, `house new-bridge SETTINGS` makes it. \
                 After that, restore your copy"
            )
            .into());
        }
    }
    let code = read_code(code_file).map_err(|error| format!("{}: {error}", code_file.display()))?;
    let bridge = info(apple.name.clone(), 1, "Bridge");
    let config = Config::new(bridge, code, apple.listen, &apple.state_file);
    let mut accessories = Vec::new();
    for shown in &apple.shown {
        accessories.push(Accessory {
            id: shown.id,
            info: info(title(&shown.name), shown.id, shown.model),
            kind: accessory(shown.kind, shown.dimmable).ok_or("unsupported accessory")?,
        });
    }
    Ok((config, accessories))
}

fn info(name: String, id: u64, model: &str) -> Info {
    Info {
        name,
        manufacturer: "home-nextgen".into(),
        model: model.into(),
        serial: format!("house-{id}"),
        firmware: env!("CARGO_PKG_VERSION").into(),
    }
}

/// `gull-fan` is "Gull fan". People can rename it in Apple Home.
pub(crate) fn title(name: &str) -> String {
    let mut title = name.replace('-', " ");
    if let Some(first) = title.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    title
}

const fn accessory(kind: Kind, dimmable: bool) -> Option<homekit::Kind> {
    Some(match kind {
        Kind::Fan => homekit::Kind::Fan,
        Kind::Light => homekit::Kind::Light { dimmable },
        Kind::Plug => homekit::Kind::Outlet,
        Kind::Door => homekit::Kind::ContactSensor,
        // An order that got stuck on its way must not open the door later.
        Kind::Lock => homekit::Kind::Lock { timed: true },
        Kind::Leak => homekit::Kind::LeakSensor,
        // Nobody opens a garage door or turns an alarm off from there, so they aren't shown either.
        Kind::Temperature | Kind::Garage | Kind::Alarm => return None,
    })
}

/// What Apple Home is told about a device. When the state isn't known, there is a word for that only
/// for the bolt. A sensor says that it doesn't work, and nothing about the door or the water. For the
/// others there is nothing to say. Whoever asks for the state gets an error, see [`House::read`].
fn states(state: State) -> Vec<Shown> {
    match state {
        State::Fan(Some(fan)) => vec![Shown::Active(fan.on), Shown::Speed(fan.speed.percent())],
        State::Light(Some(light)) => {
            let brightness = light.brightness.map(|level| level.percent());
            let brightness = brightness.map(Shown::Brightness);
            std::iter::once(Shown::On(light.on))
                .chain(brightness)
                .collect()
        }
        State::Plug(Some(on)) => vec![Shown::On(on)],
        State::Door(door) => sensor(match door {
            Door::Open => Some(Shown::Contact(Contact::Open)),
            Door::Closed => Some(Shown::Contact(Contact::Closed)),
            Door::Unknown => None,
        }),
        State::Leak(leak) => sensor(match leak {
            Leak::Wet => Some(Shown::Leak(Water::Wet)),
            Leak::Dry => Some(Shown::Leak(Water::Dry)),
            Leak::Unknown => None,
        }),
        State::Lock(Bolt::Locked) => vec![
            Shown::Lock(LockState::Locked),
            Shown::LockTarget(LockTarget::Locked),
        ],
        State::Lock(Bolt::Unlocked) => vec![
            Shown::Lock(LockState::Unlocked),
            Shown::LockTarget(LockTarget::Unlocked),
        ],
        // The next tap should ask to lock.
        State::Lock(Bolt::Jammed) => vec![
            Shown::Lock(LockState::Jammed),
            Shown::LockTarget(LockTarget::Unlocked),
        ],
        State::Lock(Bolt::Unknown) => vec![Shown::Lock(LockState::Unknown)],
        State::Fan(None)
        | State::Light(None)
        | State::Plug(None)
        | State::Temperature(_)
        | State::Garage(_)
        | State::Alarm(_) => Vec::new(),
    }
}

/// `None`: nobody hears from it.
fn sensor(says: Option<Shown>) -> Vec<Shown> {
    let works = says.is_some();
    let status = [Shown::Working(works), Shown::Fault(!works)];
    says.into_iter().chain(status).collect()
}

/// What a write in Apple Home asks for. `None`: nothing that a device can do.
fn command(kind: Kind, states: &[Shown]) -> Option<Command> {
    // A lock has nothing else to write, so nothing can be mixed into its order.
    if let &[Shown::LockTarget(target)] = states {
        return Some(Command::Turn(match target {
            LockTarget::Locked => Turn::Lock,
            LockTarget::Unlocked => Turn::Unlock,
        }));
    }
    let (mut on, mut level) = (None, None);
    for state in states {
        match *state {
            Shown::On(wanted) | Shown::Active(wanted) => on = Some(wanted && on != Some(false)),
            // Zero is off, whatever else it says.
            Shown::Brightness(percent) | Shown::Speed(percent) => match Level::new(percent) {
                Some(wanted) => level = Some(wanted),
                None => on = Some(false),
            },
            Shown::LockTarget(_)
            | Shown::Contact(_)
            | Shown::Leak(_)
            | Shown::Working(_)
            | Shown::Fault(_)
            | Shown::Lock(_) => return None,
        }
    }
    Some(Command::Set(match kind {
        Kind::Fan => Setting::Fan { on, speed: level },
        Kind::Light => Setting::Light {
            on,
            brightness: level,
        },
        Kind::Plug => Setting::Plug { on: on? },
        Kind::Door | Kind::Leak | Kind::Temperature | Kind::Lock | Kind::Garage | Kind::Alarm => {
            return None;
        }
    }))
}

const fn refusal(error: SendError) -> Refusal {
    match error {
        // Never "busy": Apple Home could then try again by itself, much later.
        SendError::Forbidden
        | SendError::WrongKind
        | SendError::DoorOpen
        | SendError::Jammed
        | SendError::Replaced
        | SendError::AskAgain
        | SendError::UnlockFirst
        | SendError::NeedsPin
        | SendError::Ringing => Refusal::NotNow,
        SendError::NoSuchDevice | SendError::Offline | SendError::Failed => Refusal::Unreachable,
        SendError::NotConfirmed => Refusal::TimedOut,
    }
}

struct House {
    front: Front,
    names: HashMap<u64, Arc<str>>,
    /// Orders from Apple Home for a bolt, while they are on their way.
    wanted: Arc<Mutex<Wanted>>,
    /// Apple Home should hear about this accessory.
    tell: mpsc::UnboundedSender<u64>,
}

#[derive(Default)]
struct Wanted {
    count: u64,
    /// The number of the order, its accessory, and where the bolt should go. The newest is last. A
    /// newer one can be refused, and then the one before it still counts.
    orders: Vec<(u64, u64, LockTarget)>,
}

fn open(wanted: &Mutex<Wanted>) -> MutexGuard<'_, Wanted> {
    wanted.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Wanted {
    fn begin(&mut self, accessory: u64, target: LockTarget) -> u64 {
        self.count += 1;
        self.orders.push((self.count, accessory, target));
        self.count
    }

    fn end(&mut self, order: u64) {
        self.orders.retain(|(number, ..)| *number != order);
    }

    fn target(&self, accessory: u64) -> Option<LockTarget> {
        let mut newest_first = self.orders.iter().rev();
        newest_first.find_map(|(_, id, target)| (*id == accessory).then_some(*target))
    }
}

impl House {
    /// The house as the caller in the settings sees it, and what to tell Apple Home about.
    /// `None`: no such caller.
    fn new(apple: &Apple, hub: &Hub) -> Option<(Self, mpsc::UnboundedReceiver<u64>)> {
        let (tell, told) = mpsc::unbounded_channel();
        let names = apple
            .shown
            .iter()
            .map(|shown| (shown.id, shown.name.clone()));
        let house = Self {
            front: hub.front(&apple.caller)?,
            names: names.collect(),
            wanted: Arc::default(),
            tell,
        };
        Some((house, told))
    }

    fn device(&self, id: u64) -> Option<Device> {
        self.front.device(self.names.get(&id)?)
    }

    /// The same for who reads and who listens. While an order is on its way, the target is where
    /// that wants the bolt, also when nobody knows where the bolt is.
    fn shown(&self, id: u64, state: State) -> Vec<Shown> {
        let mut states = states(state);
        if let Some(wanted) = open(&self.wanted).target(id) {
            states.retain(|state| !matches!(state, Shown::LockTarget(_)));
            states.push(Shown::LockTarget(wanted));
        }
        states
    }

    /// Waits for something to tell Apple Home about one accessory. Both sides only say which one,
    /// and then it looks: they don't come in order, so what one of them saw can be old by now.
    async fn news(
        &self,
        changes: &mut Changes,
        told: &mut mpsc::UnboundedReceiver<u64>,
    ) -> (u64, Vec<Shown>) {
        loop {
            let id = tokio::select! {
                changed = changes.next() => {
                    let mut names = self.names.iter();
                    names.find_map(|(id, name)| (*name == changed.name).then_some(*id))
                }
                Some(id) = told.recv() => Some(id),
            };
            if let Some(id) = id
                && let Some(device) = self.device(id)
            {
                return (id, self.shown(id, device.state));
            }
        }
    }
}

/// Gives an order now, and waits for what comes of it in a task of its own, because Apple Home may stop
/// waiting.
///
/// The order goes out at the first poll of [`Front::send`]. If that were left to the task, a newer order
/// from somebody else could overtake it, and then this older one would win: an unlock after a lock.
async fn give<T: Send + 'static>(order: impl Future<Output = T> + Send + 'static) -> JoinHandle<T> {
    let mut order = Box::pin(order);
    let first = poll_fn(|context| Poll::Ready(order.as_mut().poll(context))).await;
    tokio::spawn(async move {
        match first {
            Poll::Ready(result) => result,
            Poll::Pending => order.await,
        }
    })
}

impl Devices for House {
    async fn read(&self, id: u64, property: Property) -> Result<Shown, Refusal> {
        let device = self.device(id).ok_or(Refusal::Unreachable)?;
        let states = self.shown(id, device.state);
        // An error, not a guess: Apple Home then says that it doesn't respond. Only whether a sensor
        // works is known even then, and where an order on its way wants the bolt.
        let is_status = matches!(property, Property::Working | Property::Fault);
        let is_wanted = states
            .iter()
            .any(|state| state.property() == Property::LockTarget);
        if device.state.is_unknown() && !is_status && !is_wanted {
            return Err(Refusal::Unreachable);
        }
        states
            .into_iter()
            .find(|state| state.property() == property)
            .ok_or(Refusal::Unreachable)
    }

    async fn write(&self, id: u64, state: Shown) -> Result<(), Refusal> {
        self.write_together(id, &[state]).await
    }

    async fn write_together(&self, id: u64, states: &[Shown]) -> Result<(), Refusal> {
        let name = self.names.get(&id).ok_or(Refusal::Unreachable)?;
        let kind = self.front.kind(name).ok_or(Refusal::Unreachable)?;
        let command = command(kind, states).ok_or(Refusal::NotNow)?;
        let (front, name, tell) = (self.front.clone(), name.clone(), self.tell.clone());
        let &[Shown::LockTarget(target)] = states else {
            let sent = give(async move {
                let result = front.send(&name, command).await;
                // It may show what somebody asked for, or an error because it stopped waiting.
                let _ = tell.send(id);
                result
            });
            return sent
                .await
                .await
                .unwrap_or(Err(SendError::Failed))
                .map_err(refusal);
        };

        let order = open(&self.wanted).begin(id, target);
        let wanted = Arc::clone(&self.wanted);
        let mut sent = give(async move {
            let result = front.send(&name, command).await;
            // Whatever came of it, Apple Home should show what is, not what somebody asked for.
            open(&wanted).end(order);
            let _ = tell.send(id);
            result
        })
        .await;
        match timeout(ACCEPTED_AFTER, &mut sent).await {
            Ok(result) => result.unwrap_or(Err(SendError::Failed)).map_err(refusal),
            Err(_) => {
                let _ = self.tell.send(id);
                Ok(())
            }
        }
    }

    fn identify(&self, id: u64) {
        match self.names.get(&id) {
            Some(name) => log(format_args!("homekit: somebody is looking for {name}")),
            None => log(format_args!("homekit: somebody is looking for the bridge")),
        }
    }
}

/// Passes on what the `homekit` crate logs.
struct Lines;

impl ::log::Log for Lines {
    fn enabled(&self, about: &::log::Metadata<'_>) -> bool {
        about.level() <= ::log::Level::Info && about.target().starts_with("homekit")
    }

    fn log(&self, record: &::log::Record<'_>) {
        if self.enabled(record.metadata()) {
            log(format_args!("homekit: {}", record.args()));
        }
    }

    fn flush(&self) {}
}

/// Call it once, at the start.
pub fn log_too() {
    // An error only means that somebody else listens already.
    if ::log::set_logger(&Lines).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Info);
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::sleep;

    use super::*;
    use crate::Settings;
    use crate::hub::Job;
    use crate::pretend::{BoltMove, DoorMove, Pretend};

    const HOUSE: &str = r#"
        listen = "127.0.0.1:0"
        devices = [
            { name = "sea-door", kind = "door", silent_after_minutes = 5, homekit_id = 2 },
            { name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 5, homekit_id = 3, pretend = true },
        ]
        callers = [
            { name = "homekit", may = ["read", "lock"] },
            { name = "captain", devices = "all", may = ["read", "lock", "unlock", "pretend"] },
        ]
    "#;
    const DOOR: u64 = 2;
    const BOLT: u64 = 3;
    const LOCKED: Shown = Shown::LockTarget(LockTarget::Locked);
    const UNLOCKED: Shown = Shown::LockTarget(LockTarget::Unlocked);
    /// By then, a pretend device knows what it was told. An order at the same moment could come first.
    const HEARD: Duration = Duration::from_millis(1);

    /// An Apple Home that only listens.
    struct Listener {
        changes: Changes,
        told: mpsc::UnboundedReceiver<u64>,
        shows: HashMap<(u64, Property), Shown>,
    }

    impl Listener {
        /// Hears everything there is to hear, and then shows this for the bolt and its target.
        async fn hear(&mut self, house: &House) -> [Shown; 2] {
            let moment = Duration::from_millis(1);
            while let Ok((id, states)) =
                timeout(moment, house.news(&mut self.changes, &mut self.told)).await
            {
                let states = states.into_iter();
                self.shows
                    .extend(states.map(|state| ((id, state.property()), state)));
            }
            [Property::Lock, Property::LockTarget].map(|property| self.shows[&(BOLT, property)])
        }
    }

    async fn read_bolt(house: &House) -> [Shown; 2] {
        let bolt = house.read(BOLT, Property::Lock).await.unwrap();
        [bolt, house.read(BOLT, Property::LockTarget).await.unwrap()]
    }

    /// Apple Home as this caller, one that listens, and the captain.
    fn house(caller: &str) -> (House, Listener, Front) {
        let mut settings = Settings::parse(&format!(
            r#"{HOUSE}
            [homekit]
            caller = "{caller}"
            name = "Tide Cottage"
            listen = "127.0.0.1:0"
            state_file = "bridge.json"
            setup_code_file = "setup-code"
            "#
        ))
        .unwrap();
        let apple = settings.apple.take().unwrap();
        let hub = Hub::start(settings).unwrap();
        let captain = hub.front("captain").unwrap();
        captain
            .pretend("sea-bolt", Pretend::FailsPercent(0))
            .unwrap();
        let (house, told) = House::new(&apple, &hub).unwrap();
        let listener = Listener {
            changes: house.front.changes(),
            told,
            shows: HashMap::new(),
        };
        // Without this, an order that nobody confirms would never end.
        tokio::spawn(async move { hub.run().await });
        (house, listener, captain)
    }

    #[tokio::test(start_paused = true)]
    async fn what_nobody_knows_is_an_error_and_never_closed_or_locked() {
        let (house, _, captain) = house("homekit");
        let everything = [
            (DOOR, Property::Contact),
            (BOLT, Property::Lock),
            (BOLT, Property::LockTarget),
        ];
        // Before the first report, and after the connection is lost.
        for round in 0..2 {
            for (id, property) in everything {
                assert_eq!(house.read(id, property).await, Err(Refusal::Unreachable));
            }
            if round == 0 {
                sleep(Duration::from_secs(2)).await;
                assert_eq!(house.read(BOLT, Property::LockTarget).await, Ok(LOCKED));
                for device in ["sea-door", "sea-bolt"] {
                    captain.pretend(device, Pretend::Connected(false)).unwrap();
                }
                sleep(Duration::from_secs(2)).await;
            }
        }
        let silent = [Shown::Working(false), Shown::Fault(true)];
        assert_eq!(states(State::Door(Door::Unknown)), silent);
        assert_eq!(states(State::Leak(Leak::Unknown)), silent);
        let unknown = states(State::Lock(Bolt::Unknown));
        assert_eq!(unknown, [Shown::Lock(LockState::Unknown)]);
        let jammed = states(State::Lock(Bolt::Jammed));
        assert_eq!(jammed, [Shown::Lock(LockState::Jammed), UNLOCKED]);
    }

    /// Somebody locks with a button right after somebody else unlocked in Apple Home. The newer order wins.
    #[tokio::test(start_paused = true)]
    async fn a_newer_lock_beats_an_unlock_from_apple_home() {
        let (house, _, button) = house("captain");
        sleep(Duration::from_secs(2)).await;
        let (unlocked, locked) = tokio::join!(
            house.write(BOLT, UNLOCKED),
            button.send("sea-bolt", Command::Turn(Turn::Lock)),
        );
        assert_eq!((unlocked, locked), (Err(Refusal::NotNow), Ok(())));
        sleep(Duration::from_secs(30)).await;
        assert_eq!(
            read_bolt(&house).await,
            [Shown::Lock(LockState::Locked), LOCKED]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_sensor_says_that_it_doesnt_work_and_nothing_about_the_door_or_the_water() {
        let mut settings = Settings::parse(
            r#"
            listen = "127.0.0.1:0"
            devices = [
                { name = "sea-door", kind = "door", silent_after_minutes = 5, homekit_id = 2 },
                { name = "sea-sink", kind = "leak", silent_after_minutes = 5, homekit_id = 3 },
            ]
            callers = [{ name = "homekit", may = ["read"] }]
            [homekit]
            caller = "homekit"
            name = "Tide Cottage"
            listen = "127.0.0.1:0"
            state_file = "bridge.json"
            setup_code_file = "setup-code"
            "#,
        )
        .unwrap();
        let apple = settings.apple.take().unwrap();
        let (hub, drivers) = Hub::new(settings);
        let (house, mut told) = House::new(&apple, &hub).unwrap();
        let mut changes = house.front.changes();
        tokio::spawn(async move { hub.run().await });
        let sensors = [
            (
                2,
                State::Door(Door::Closed),
                Shown::Contact(Contact::Closed),
            ),
            (3, State::Leak(Leak::Dry), Shown::Leak(Water::Dry)),
        ];
        // What it says, whether it works, and whether it has a fault. Asking and listening agree.
        let mut check = async |works: bool| {
            let mut heard = HashMap::new();
            let moment = Duration::from_millis(1);
            while let Ok((id, states)) = timeout(moment, house.news(&mut changes, &mut told)).await
            {
                heard.insert(id, states);
            }
            for (id, _, says) in sensors {
                let status = [Shown::Working(works), Shown::Fault(!works)];
                for state in status {
                    assert_eq!(house.read(id, state.property()).await, Ok(state));
                }
                let read = house.read(id, says.property()).await;
                assert_eq!(read, works.then_some(says).ok_or(Refusal::Unreachable));
                let all: Vec<_> = works.then_some(says).into_iter().chain(status).collect();
                assert_eq!(heard.get(&id), Some(&all));
            }
        };
        check(false).await; // nothing was heard yet
        for _ in 0..2 {
            for (driver, (_, state, _)) in drivers.iter().zip(sensors) {
                driver.link.report(state);
            }
            check(true).await;
            sleep(Duration::from_secs(6 * 60)).await;
            check(false).await;
        }
    }

    #[test]
    fn a_lock_only_takes_an_order_in_time() {
        // Without this, an order that got stuck on its way could open the door later.
        let lock = accessory(Kind::Lock, false);
        assert_eq!(lock, Some(homekit::Kind::Lock { timed: true }));
    }

    #[tokio::test(start_paused = true)]
    async fn apple_home_cant_do_more_than_its_caller_and_shows_what_is() {
        let (house, mut listener, captain) = house("homekit");
        sleep(Duration::from_secs(2)).await;
        assert_eq!(house.write(BOLT, UNLOCKED).await, Err(Refusal::NotNow));
        let told = timeout(Duration::from_secs(1), listener.told.recv()).await;
        assert_eq!(told, Ok(Some(BOLT)));
        assert_eq!(house.read(BOLT, Property::LockTarget).await, Ok(LOCKED));

        // It may lock, but not while the door is open.
        captain
            .pretend("sea-bolt", Pretend::Bolt(BoltMove::Unlocked))
            .unwrap();
        captain
            .pretend("sea-door", Pretend::Door(DoorMove::Open))
            .unwrap();
        sleep(Duration::from_secs(2)).await;
        assert_eq!(house.write(BOLT, LOCKED).await, Err(Refusal::NotNow));
        assert_eq!(house.read(BOLT, Property::LockTarget).await, Ok(UNLOCKED));
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_door_is_never_locked_and_may_lean_on_its_bolt_when_it_closes() {
        const IS_LOCKED: Shown = Shown::Lock(LockState::Locked);
        const IS_UNLOCKED: Shown = Shown::Lock(LockState::Unlocked);
        let (house, mut listener, captain) = house("homekit");
        sleep(Duration::from_secs(2)).await;
        assert_eq!(listener.hear(&house).await, [IS_LOCKED, LOCKED]);
        let unlocked = Pretend::Bolt(BoltMove::Unlocked);
        let locked = Pretend::Bolt(BoltMove::Locked);
        for (device, change, shows) in [
            (
                "sea-door",
                Pretend::Door(DoorMove::Open),
                [IS_UNLOCKED, UNLOCKED],
            ),
            (
                "sea-door",
                Pretend::Door(DoorMove::Closed),
                [IS_UNLOCKED, UNLOCKED],
            ),
            ("sea-bolt", unlocked, [IS_UNLOCKED, UNLOCKED]),
            ("sea-bolt", locked, [IS_LOCKED, LOCKED]),
        ] {
            captain.pretend(device, change).unwrap();
            sleep(Duration::from_secs(1)).await;
            assert_eq!(listener.hear(&house).await, shows);
            assert_eq!(read_bolt(&house).await, shows);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_accepted_order_that_fails_or_is_replaced_goes_back_to_what_is() {
        const IS_UNLOCKED: Shown = Shown::Lock(LockState::Unlocked);
        let (house, mut listener, captain) = house("captain");
        sleep(Duration::from_secs(2)).await;
        assert_eq!(house.write(BOLT, UNLOCKED).await, Ok(()));
        // The bolt is moving, so it isn't known to be locked any more.
        let unlocking = [Shown::Lock(LockState::Unknown), UNLOCKED];
        assert_eq!(listener.hear(&house).await, unlocking);
        assert_eq!(read_bolt(&house).await, unlocking);
        sleep(Duration::from_secs(2)).await;
        assert_eq!(listener.hear(&house).await, [IS_UNLOCKED, UNLOCKED]);

        // The lock never answers.
        captain
            .pretend("sea-bolt", Pretend::FailsPercent(100))
            .unwrap();
        sleep(HEARD).await;
        assert_eq!(house.write(BOLT, LOCKED).await, Ok(()));
        assert_eq!(listener.hear(&house).await, [IS_UNLOCKED, LOCKED]);
        assert_eq!(read_bolt(&house).await, [IS_UNLOCKED, LOCKED]);
        // It is lost for a moment, and the order is still on its way.
        for connected in [false, true] {
            captain
                .pretend("sea-bolt", Pretend::Connected(connected))
                .unwrap();
            sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(read_bolt(&house).await, [IS_UNLOCKED, LOCKED]);
        assert_eq!(listener.hear(&house).await, [IS_UNLOCKED, LOCKED]);
        sleep(Duration::from_secs(20)).await;
        assert_eq!(listener.hear(&house).await, [IS_UNLOCKED, UNLOCKED]);
        assert_eq!(read_bolt(&house).await, [IS_UNLOCKED, UNLOCKED]);

        // Somebody else gives another order meanwhile.
        captain
            .pretend("sea-bolt", Pretend::FailsPercent(0))
            .unwrap();
        sleep(HEARD).await;
        assert_eq!(house.write(BOLT, LOCKED).await, Ok(()));
        let other = captain.send("sea-bolt", Command::Turn(Turn::Unlock)).await;
        assert_eq!(other, Ok(()));
        assert_eq!(read_bolt(&house).await, [IS_UNLOCKED, UNLOCKED]);
        assert_eq!(listener.hear(&house).await, [IS_UNLOCKED, UNLOCKED]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_order_doesnt_hide_the_one_on_its_way() {
        let (house, mut listener, captain) = house("captain");
        captain
            .pretend("sea-door", Pretend::Door(DoorMove::Open))
            .unwrap();
        sleep(Duration::from_secs(2)).await;
        captain
            .pretend("sea-bolt", Pretend::FailsPercent(100))
            .unwrap();
        sleep(HEARD).await;
        assert_eq!(house.write(BOLT, UNLOCKED).await, Ok(()));
        // The door is open. The bolt may still unlock.
        assert_eq!(house.write(BOLT, LOCKED).await, Err(Refusal::NotNow));
        // Closed again, it may lean on its bolt, so that doesn't look locked either.
        for door in [DoorMove::Open, DoorMove::Closed] {
            captain.pretend("sea-door", Pretend::Door(door)).unwrap();
            sleep(Duration::from_secs(1)).await;
            let unlocking = [Shown::Lock(LockState::Unlocked), UNLOCKED];
            assert_eq!(read_bolt(&house).await, unlocking);
            assert_eq!(listener.hear(&house).await, unlocking);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn who_only_listens_never_ends_with_something_old() {
        let (house, mut listener, captain) = house("captain");
        sleep(Duration::from_secs(2)).await;
        // Which of the two is heard first is chance, so more than once.
        for _ in 0..10 {
            for change in [Pretend::Bolt(BoltMove::Locked), Pretend::FailsPercent(100)] {
                captain.pretend("sea-bolt", change).unwrap();
            }
            sleep(HEARD).await;
            assert_eq!(house.write(BOLT, UNLOCKED).await, Ok(()));
            sleep(Duration::from_secs(25)).await;
            // It came to nothing: still locked. Then somebody unlocks it by hand.
            captain
                .pretend("sea-bolt", Pretend::Bolt(BoltMove::Unlocked))
                .unwrap();
            sleep(Duration::from_secs(1)).await;
            let bolt = read_bolt(&house).await;
            assert_eq!(bolt, [Shown::Lock(LockState::Unlocked), UNLOCKED]);
            assert_eq!(listener.hear(&house).await, bolt);
        }
    }

    #[test]
    fn what_comes_together_is_one_order_and_off_wins() {
        let fan = |states: &[Shown]| match command(Kind::Fan, states) {
            Some(Command::Set(Setting::Fan { on, speed })) => (on, speed.map(Level::percent)),
            _ => unreachable!(),
        };
        let (on, off) = (Shown::Active(true), Shown::Active(false));
        for (states, wanted) in [
            (vec![off, Shown::Speed(0)], (Some(false), None)),
            (vec![Shown::Speed(0), on], (Some(false), None)),
            (vec![on, Shown::Speed(30)], (Some(true), Some(30))),
            (vec![Shown::Speed(30), off], (Some(false), Some(30))),
            (vec![Shown::Speed(30)], (None, Some(30))),
        ] {
            assert_eq!(fan(&states), wanted, "{states:?}");
        }
    }

    #[tokio::test]
    async fn off_and_zero_reach_a_fan_as_one_order_and_apple_home_looks_again() {
        const FAN: u64 = 2;
        let mut settings = Settings::parse(
            r#"
            listen = "127.0.0.1:0"
            devices = [{ name = "sea-fan", kind = "fan", homekit_id = 2 }]
            callers = [{ name = "homekit", may = ["read", "control"] }]
            [homekit]
            caller = "homekit"
            name = "Tide Cottage"
            listen = "127.0.0.1:0"
            state_file = "bridge.json"
            setup_code_file = "setup-code"
            "#,
        )
        .unwrap();
        let apple = settings.apple.take().unwrap();
        let (hub, drivers) = Hub::new(settings);
        let mut fan = drivers.into_iter().next().unwrap();
        let (house, mut told) = House::new(&apple, &hub).unwrap();
        let both = [Shown::Active(false), Shown::Speed(0)];
        let (written, ()) = tokio::join!(house.write_together(FAN, &both), async {
            let Some(Job::Set(job)) = fan.jobs.recv().await else {
                panic!("no order")
            };
            let order = job.take(&fan.link).unwrap();
            let (on, speed) = (Some(false), None);
            assert_eq!(order.setting, Setting::Fan { on, speed });
            order.answer.send(Ok(())).unwrap();
        });
        assert_eq!(written, Ok(()));
        assert!(fan.jobs.try_recv().is_err(), "a second order");
        assert_eq!(told.try_recv(), Ok(FAN));
    }

    #[test]
    fn a_bridge_is_made_once_and_only_its_owner_can_read_it() {
        let folder = std::env::temp_dir().join(format!("house-bridge-{}", std::process::id()));
        let apple = Apple {
            caller: "homekit".into(),
            name: "Tide Cottage".into(),
            listen: "127.0.0.1:0".parse().unwrap(),
            announce_on: None,
            home_hub: false,
            state_file: folder.join("bridge.json"),
            setup_code_file: folder.join("setup-code"),
            shown: Vec::new(),
        };
        let (state, code) = (&apple.state_file, &apple.setup_code_file);
        let first = create(&apple).unwrap();
        assert_eq!(fs::read_to_string(code).unwrap().trim(), first);
        for file in [state, code] {
            let mode = fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let identity = fs::read(state).unwrap();
        assert!(create(&apple).is_err());
        assert_eq!(fs::read_to_string(code).unwrap().trim(), first);

        // Only the identity was written, or the code is lost, or the disk was full.
        fs::remove_file(code).unwrap();
        create(&apple).unwrap();
        fs::write(code, "").unwrap();
        create(&apple).unwrap();
        assert!(read_code(code).is_ok());
        assert_eq!(fs::read(state).unwrap(), identity);

        // The identity is lost. A new one would mean setting up the whole home again.
        fs::remove_file(state).unwrap();
        assert!(create(&apple).is_err());
        assert!(!state.exists());

        fs::set_permissions(code, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(read_code(code).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
