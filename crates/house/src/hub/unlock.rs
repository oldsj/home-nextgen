//! A parent's PIN, from the ticket to the order for a lock, a garage door or an alarm. [`passes`] has what else it can
//! be for, and goes the same way.
//!
//! When a PIN may be looked at, and what a right one gives, is decided in the crate `pin`, and proved there. This
//! does the rest, and the proof relies on it: a ticket is a number that nobody can guess, the count is on the disk
//! before anybody looks, and every look ends, also when whoever asked is gone. Once it is over, nobody begins to
//! compare that PIN.
//!
//! The house is never locked while somebody reads the file or looks at a PIN.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rules::passes::Passes;
use rules::pins::{Answer, Guard, Looking, Saved, TICKET_LASTS, Want, needs_pin};
use rules::{Allowed, Denied, Permission};
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

use super::{Core, Front, Hub, LEAVE_WITHIN, Person, SendError, verb};
use crate::pins::{Parent, Pin, PinFile};
use crate::settings::PinFiles;
use crate::{log, record};

mod passes;

pub use passes::NewPass;

/// How often the time that has passed is saved during a pause. After a restart, up to this much of it begins
/// again. And how often the file is tried again when it wasn't right.
const EVERY: Duration = Duration::from_secs(60);

/// For one PIN, from this caller and for one thing: this device, or a pass for this.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u128);

impl Ticket {
    pub const LASTS: Duration = TICKET_LASTS;

    fn new() -> Result<Self, String> {
        let mut number = [0; 16];
        getrandom::fill(&mut number).map_err(|error| error.to_string())?;
        Ok(Self(u128::from_ne_bytes(number)))
    }

    /// Reads what [`Display`](fmt::Display) writes.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let is_hex = text.len() == 32 && text.bytes().all(|digit| digit.is_ascii_hexdigit());
        let number = is_hex.then(|| u128::from_str_radix(text, 16));
        number?.ok().map(Self)
    }
}

impl fmt::Display for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// Why a PIN gave nothing, there is no ticket for one, or a pass isn't good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinError {
    /// It has nothing to do with the PIN, and nobody looked at it.
    Send(SendError),
    /// After as many more wrong ones there is a pause. With 0 it has begun.
    Wrong { tries_left: u32 },
    /// Nobody looks at a PIN from this screen for this long.
    Paused { left: Duration },
    /// Somebody else's PIN is being looked at right now, and a good ticket is still good. Or too many checks of passes
    /// wait already.
    Busy,
    /// The ticket isn't good, or not any more.
    NoTicket,
    /// Nobody can do anything with a PIN now. The log says why.
    Off,
    /// The pass isn't good. It doesn't say why.
    NoPass,
}

impl From<SendError> for PinError {
    fn from(error: SendError) -> Self {
        Self::Send(error)
    }
}

impl From<Denied> for PinError {
    fn from(denied: Denied) -> Self {
        Self::Send(denied.into())
    }
}

/// The PIN was right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RightPin {
    /// How many weren't since the last right one, from all screens together.
    pub wrong_tries: u32,
    /// Whether the device did it.
    pub done: Result<(), SendError>,
}

/// What the house knows about PINs. There is one for the whole house.
pub(super) struct Pins {
    file: Arc<PinFile>,
    /// `None` until the file could be read for the first time. From then on, what is in here counts, and not
    /// what the file says.
    guard: Option<Guard>,
    /// What came with the PIN that somebody is looking at, as long as that isn't over.
    looking: Option<Ticket>,
    passes: Passes<passes::Kept>,
    checks: passes::Checks,
    /// When the file was tried last, as long as there is no guard.
    tried: Option<Duration>,
    /// When it was saved last because of a pause that still goes on.
    saved: Option<Duration>,
}

/// What has to be done with the file now.
pub(super) enum Due {
    /// Read it, so that there is a guard, and with it a pause from before the start goes on.
    Open {
        first: bool,
    },
    Save,
}

impl Pins {
    pub fn new(files: PinFiles) -> Self {
        Self {
            file: Arc::new(PinFile::new(files)),
            guard: None,
            looking: None,
            passes: Passes::default(),
            checks: passes::Checks::default(),
            tried: None,
            saved: None,
        }
    }

    pub fn forget(&mut self, now: Duration) {
        if let Some(guard) = &mut self.guard {
            guard.forget(now);
        }
        self.looking = None;
        self.passes.forget();
    }

    /// Lets time pass.
    pub fn tick(&mut self, now: Duration) -> Option<Due> {
        let is_due = |last: Duration| now.saturating_sub(last) >= EVERY;
        let Some(guard) = &mut self.guard else {
            if !self.tried.is_none_or(is_due) {
                return None;
            }
            let first = self.tried.replace(now).is_none();
            return Some(Due::Open { first });
        };
        guard.tick(now);
        let is_paused = guard.is_any_pause();
        let save = match self.saved {
            // The last time, when it is over.
            Some(at) => !is_paused || is_due(at),
            None => is_paused,
        };
        if save {
            self.saved = is_paused.then_some(now);
        }
        save.then_some(Due::Save)
    }
}

/// Every reason goes to the log, and none to whoever asked.
fn off(why: &str) -> PinError {
    log(format_args!("pins: nobody can use a PIN: {why}"));
    PinError::Off
}

/// Does something that takes a while, on a thread of its own.
async fn away<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let done = spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err("a part of the service broke".into()))
}

/// A PIN that somebody is looking at. However that ends, the guard hears of it, and there is one line about it in
/// the log. Never drop it while the house is locked.
struct Look {
    front: Front,
    /// What it is for, for the log.
    what: String,
    file: Arc<PinFile>,
    ticket: Ticket,
    /// `None` once the guard has heard.
    looking: Option<Looking>,
}

impl Drop for Look {
    fn drop(&mut self) {
        if let Some(looking) = self.looking.take() {
            self.front.hub.with(|core, now| {
                // From now on, nobody begins to compare this PIN: it has been counted, and there can be a pause.
                if let Some(pins) = &mut core.pins
                    && pins.looking == Some(self.ticket)
                {
                    pins.looking = None;
                }
                if let Some(guard) = core.guard() {
                    guard.looked(now, looking, false);
                    self.is_wrong(
                        guard,
                        " (counted as wrong, because the look at it never ended)",
                    );
                }
            });
        }
    }
}

impl Look {
    /// Looks at the PIN. `right` does what a right one is for, while nobody can take that PIN away, and hands back
    /// every other answer.
    async fn end<T>(
        mut self,
        pin: Pin,
        right: impl FnOnce(&mut Core, Duration, Answer, Parent) -> Result<T, Answer>,
    ) -> Result<T, PinError> {
        let hub = self.front.hub.clone();
        let (file, counted, ticket) = (Arc::clone(&self.file), hub.clone(), self.ticket);
        let looked = away(move || file.look(&pin, || counted.tries_while(ticket)));
        // After that, it wouldn't unlock any more.
        let looked = timeout(LEAVE_WITHIN, looked).await;
        let looked = looked.unwrap_or_else(|_| Err("it took too long to look".into()));
        // It can be over although somebody waits, such as after a sleep.
        let looked = looked.map_err(|why| off(&why))?;
        let mut looked = looked.ok_or(PinError::NoTicket)?;
        let parent = looked.parent.take();

        let done = hub.with(|core, now| {
            let looking = self.looking.take().ok_or(PinError::NoTicket)?;
            let guard = core.guard().ok_or(PinError::Off)?;
            let said = guard.looked(now, looking, parent.is_some());
            let (why, error) = match right(core, now, said, parent.unwrap_or_default()) {
                Ok(done) => return Ok(done),
                Err(Answer::Wrong { tries_left }) => ("", PinError::Wrong { tries_left }),
                Err(other) => (
                    " (counted as wrong, because the look at it took too long)",
                    refused(&other),
                ),
            };
            if let Some(guard) = core.guard() {
                self.is_wrong(guard, why);
            }
            Err(error)
        });
        // Until here, nobody could take that PIN away and hear that it is done.
        drop(looked);
        if done.is_ok() {
            // From now on the count begins again.
            hub.keep_pins(Due::Save);
        }
        done
    }

    /// `why`: when nobody has looked at it to the end.
    fn is_wrong(&self, guard: &Guard, why: &str) {
        let (who, what) = (self.front.caller.name(), &self.what);
        record(format_args!("{who}: wrong PIN for {what}{why}"));
        let house = guard.pause_left();
        if let Some(left) = house {
            record(format_args!(
                "pins: nobody looks at a PIN for {} minutes, because too many were wrong",
                minutes(left)
            ));
        }
        let own = guard.pause_left_for(&self.front.caller);
        if let Some(left) = own
            && own > house
        {
            record(format_args!(
                "pins: nobody looks at a PIN from {who} for {} minutes, because too many from there were wrong",
                minutes(left)
            ));
        }
    }
}

impl Core {
    fn guard(&mut self) -> Option<&mut Guard> {
        self.pins.as_mut()?.guard.as_mut()
    }
}

impl Hub {
    /// Reads the file. The first time, the guard goes on from what is in it.
    async fn open_pins(&self) -> Result<(), String> {
        let file = self
            .pin_file()
            .ok_or("there is no [pins] in the settings")?;
        let book = away(move || file.open()).await?;
        let callers = self.inner.callers.iter().map(|(known, _)| &*known.caller);
        self.with(|core, now| {
            let devices = core.devices.iter();
            let devices = devices
                .map(|slot| (Arc::clone(&slot.name), slot.told.kind()))
                .collect();
            if let Some(pins) = &mut core.pins
                && pins.guard.is_none()
            {
                pins.guard = Some(book.guard(callers, devices, now)?);
            }
            Ok(())
        })
    }

    fn pin_file(&self) -> Option<Arc<PinFile>> {
        let core = self.core();
        core.pins.as_ref().map(|pins| Arc::clone(&pins.file))
    }

    fn tries(&self) -> Option<Saved> {
        self.core().guard().map(|guard| guard.to_save())
    }

    /// The same as long as somebody may still look at the PIN that came with this ticket. After that, `None`.
    fn tries_while(&self, ticket: Ticket) -> Option<Saved> {
        self.with(|core, _| {
            let looking = core.pins.as_ref()?.looking;
            let guard = core.guard().filter(|_| looking == Some(ticket));
            guard.map(|guard| guard.to_save())
        })
    }

    /// Nobody waits for it.
    pub(super) fn keep_pins(&self, due: Due) {
        let hub = self.clone();
        tokio::spawn(async move {
            let (done, tell) = match due {
                // The house runs without it. The log says so once, and then whenever somebody wants a ticket.
                Due::Open { first } => (hub.open_pins().await, first),
                Due::Save => (hub.save_tries().await, true),
            };
            if let (Err(why), true) = (done, tell) {
                off(&why);
            }
        });
    }

    /// When it doesn't work, the file says more than there was, and that is safe.
    async fn save_tries(&self) -> Result<(), String> {
        let file = self
            .pin_file()
            .ok_or("there is no [pins] in the settings")?;
        let hub = self.clone();
        away(move || file.save(|| hub.tries())).await
    }
}

impl Front {
    /// A ticket for one PIN for this device: to unlock a lock, to open a garage door or to turn an alarm off.
    ///
    /// # Errors
    /// When the caller may not do that with a PIN, or nobody can now.
    pub async fn ticket(&self, name: &str) -> Result<Ticket, PinError> {
        let kind = self.slot(&mut self.hub.core(), name)?.told.kind();
        self.ticket_for(Want::with(name, kind)).await
    }

    async fn ticket_for(&self, want: Want<'_>) -> Result<Ticket, PinError> {
        // First of all: whoever may not know about this learns nothing, not even that there are PINs.
        self.may_try(&mut self.hub.core(), want)?;
        self.hub.open_pins().await.map_err(|why| off(&why))?;
        // Nobody gets a ticket in a pause, so nothing has to be written for one. Whoever holds a screen could ask
        // for as many as they like.
        self.hub.with(|core, now| {
            let guard = core.guard().ok_or(PinError::Off)?;
            guard.tick(now);
            guard
                .pause_left_for(&self.caller)
                .map_or(Ok(()), |left| Err(PinError::Paused { left }))
        })?;
        // On a full disk the file can be read, and every PIN would count as wrong, because its try can't be saved.
        self.hub.save_tries().await.map_err(|why| off(&why))?;
        let ticket = Ticket::new().map_err(|why| off(&why))?;
        self.hub.with(|core, now| {
            let guard = core.guard().ok_or(PinError::Off)?;
            match guard.ask(now, &self.caller, want, ticket.0)? {
                Answer::Good => Ok(ticket),
                other => Err(refused(&other)),
            }
        })
    }

    /// Looks at a PIN, and gives the order that this is about when it is a parent's. Then it waits for the device, as
    /// [`Front::send`] does.
    ///
    /// Whoever drops the future before anybody has looked has made a wrong try. The order counts from when the PIN
    /// comes in: a newer one from somebody else wins, and that can be a lock, or an alarm that goes on.
    ///
    /// # Errors
    /// When the PIN isn't right, or nobody looked at it, or this isn't about a device.
    pub async fn order_with_pin(
        &self,
        want: Want<'_>,
        ticket: Ticket,
        pin: Pin,
    ) -> Result<RightPin, PinError> {
        let (name, ..) = want.order().ok_or(SendError::WrongKind)?;
        let comes = |core: &mut Core, now| core.comes(now, name);
        let (look, came) = self.begin(want, ticket, comes)?;
        let (answer, answered) = oneshot::channel();
        let gives = look.end(pin, |core, now, said, parent| {
            let (device, order, wrong) = match said {
                Answer::Unlock { lock, order, wrong } => (lock, Allowed::Bolt(order), wrong),
                Answer::Goal {
                    device,
                    order,
                    wrong,
                } => (device, Allowed::Goal(order), wrong),
                other => return Err(other),
            };
            self.is_right(format_args!("{} {device}", verb(&order)), &parent, wrong);
            core.pass_on(now, &device, order, Person { came, answer });
            Ok(wrong)
        });
        Ok(RightPin {
            wrong_tries: gives.await?,
            done: answered.await.unwrap_or(Err(SendError::NotConfirmed)),
        })
    }

    /// A PIN comes in, with a ticket for this. When somebody may look at it, `comes` runs in the same moment.
    fn begin<T>(
        &self,
        want: Want<'_>,
        ticket: Ticket,
        comes: impl FnOnce(&mut Core, Duration) -> T,
    ) -> Result<(Look, T), PinError> {
        let (file, looking, came) = self.hub.with(|core, now| {
            self.may_try(core, want)?;
            // Before it counts as a try.
            if core.wakes_up() {
                return Err(SendError::AskAgain.into());
            }
            let pins = core.pins.as_mut().ok_or(PinError::Off)?;
            // Without a guard, nobody has had a ticket.
            let guard = pins.guard.as_mut().ok_or(PinError::NoTicket)?;
            match guard.try_pin(now, &self.caller, want, ticket.0)? {
                Answer::Look(looking) => {
                    pins.looking = Some(ticket);
                    let file = Arc::clone(&pins.file);
                    Ok((file, looking, comes(core, now)))
                }
                other => Err(refused(&other)),
            }
        })?;
        let look = Look {
            front: self.clone(),
            what: want.to_string(),
            file,
            ticket,
            looking: Some(looking),
        };
        Ok((look, came))
    }

    fn is_right(&self, what: fmt::Arguments<'_>, parent: &Parent, wrong: u32) {
        let (who, parent) = (self.caller.name(), &parent.name);
        record(format_args!(
            "{who}: {what}, with the PIN of {parent}, after {wrong} wrong ones since the last right one"
        ));
    }

    /// Whether this caller needs a PIN for this, and may have it with one.
    fn may_try(&self, core: &mut Core, want: Want<'_>) -> Result<(), SendError> {
        if let Want::Pass(purpose) = want {
            return self.may_or_nothing(Permission::PassWithPin(purpose));
        }
        let (name, _, command) = want.order().ok_or(SendError::WrongKind)?;
        // What the device really is, whatever they take it for.
        let kind = self.slot(core, name)?.told.kind();
        Ok(needs_pin(&self.caller, kind, command)?)
    }
}

const fn refused(answer: &Answer) -> PinError {
    match answer {
        Answer::Paused { left } => PinError::Paused { left: *left },
        Answer::Busy => PinError::Busy,
        _ => PinError::NoTicket,
    }
}

const fn minutes(time: Duration) -> u64 {
    time.as_secs().div_ceil(60)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rules::timed::LocalTime;
    use rules::{Alarm, Bolt, Command, Door, Garage, Goal, State, Turn};
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use tokio::time::advance;

    use super::super::{BoltJob, Driver, GoalJob, HUNG, Job, TICK, WAKES_UP};
    use super::*;
    use crate::keys::KeyHash;
    use crate::pins::tests::Folder;
    use crate::pretend::{self, AlarmMove, Pretend};
    use crate::{Settings, pins};

    pub(super) const RIGHT: &str = "407162";
    pub(super) const WRONG: &str = "407163";
    const NOON: LocalTime = LocalTime {
        day: 1,
        second: 12 * 3600,
    };
    /// Of the pretend time, so nobody waits for it.
    const TOO_LONG: Duration = Duration::from_secs(60);
    pub(super) const NOTHING_THERE: PinError = PinError::Send(SendError::NoSuchDevice);

    const GARAGE: &str = "sea-garage";
    const ALARM: &str = "sea-alarm";
    const CLOSED: State = State::Garage(Garage::Closed);
    const OPEN: State = State::Garage(Garage::Open);
    const OFF: State = State::Alarm(Alarm::Off);
    const ON: State = State::Alarm(Alarm::On);
    const RINGING: State = State::Alarm(Alarm::Ringing);

    /// The test plays the lock, the garage door and the alarm.
    pub(super) struct House {
        pub hub: Hub,
        _door: Driver,
        bolt: Driver,
        garage: Driver,
        alarm: Driver,
    }

    impl House {
        pub fn new(folder: &Folder) -> Self {
            Self::start(settings(folder))
        }

        fn start(settings: Settings) -> Self {
            let (hub, drivers) = Hub::new(settings);
            let [door, bolt, garage, alarm] = drivers.try_into().ok().unwrap();
            door.link.report(State::Door(Door::Closed));
            bolt.link.report(State::Lock(Bolt::Locked));
            garage.link.report(CLOSED);
            alarm.link.report(ON);
            let _door = door;
            Self {
                hub,
                _door,
                bolt,
                garage,
                alarm,
            }
        }

        /// One where Ezra has a PIN.
        pub fn with_pin(folder: &Folder) -> Self {
            pins::set_with(&settings(folder), "ezra", RIGHT, 8, 1).unwrap();
            Self::new(folder)
        }

        /// Waits until the next one can have the file. A save in the background can outlive this one, and needs it.
        pub async fn ends(self, folder: &Folder) {
            drop(self);
            // Of the real time, because the save runs on a thread of its own.
            let began = std::time::Instant::now();
            while folder.is_in_use() {
                assert!(began.elapsed() < Duration::from_secs(10), "it never ends");
                std::thread::sleep(Duration::from_millis(1));
                tokio::task::yield_now().await;
            }
        }

        pub fn front(&self, name: &str) -> Front {
            self.hub.front(name).unwrap()
        }

        pub async fn ticket(&self, name: &str) -> Ticket {
            self.front(name).ticket("sea-bolt").await.unwrap()
        }

        /// A try that waits by itself.
        pub fn enter(&self, name: &str, ticket: Ticket, pin: &str) -> Try {
            self.enter_with(name, Want::Unlock("sea-bolt"), ticket, pin)
        }

        fn enter_with(&self, name: &str, want: Want<'static>, ticket: Ticket, pin: &str) -> Try {
            let (front, pin) = (self.front(name), Pin::parse(pin).unwrap());
            tokio::spawn(async move {
                let entered = front.order_with_pin(want, ticket, pin);
                timeout(TOO_LONG, entered).await.unwrap()
            })
        }

        /// The order without a PIN, from somebody who waits by itself.
        fn send(&self, name: &str, device: &'static str, goal: Goal) -> Sent {
            let front = self.front(name);
            tokio::spawn(async move {
                let sent = front.send(device, Command::Reach(goal));
                timeout(TOO_LONG, sent).await.unwrap()
            })
        }

        fn state(&self, device: &str) -> State {
            self.front("wall").device(device).unwrap().state
        }

        const fn driver(&mut self, device: &str) -> &mut Driver {
            match device.as_bytes() {
                b"sea-garage" => &mut self.garage,
                _ => &mut self.alarm,
            }
        }

        /// From here on, the pretend driver plays the garage door or the alarm, with these changes.
        async fn plays(&mut self, device: &str, world: &[Pretend]) {
            let driver = self.driver(device);
            let nobody = Driver {
                link: driver.link.clone(),
                kind: driver.kind,
                dimmable: driver.dimmable,
                jobs: mpsc::channel(1).1,
                world: mpsc::channel(1).1,
            };
            tokio::spawn(pretend::run(std::mem::replace(driver, nobody)));
            self.changes(device, Pretend::FailsPercent(0)).await;
            for change in world {
                self.changes(device, *change).await;
            }
        }

        async fn changes(&self, device: &str, change: Pretend) {
            let world = self.hub.core().slot(device).unwrap().world.clone();
            world.send(change).await.unwrap();
            // It takes a moment to connect.
            tokio::time::sleep(TICK).await;
        }

        /// Lets the time go on by itself, with its ticks.
        fn runs(&self) {
            let hub = self.hub.clone();
            tokio::spawn(async move { hub.run().await });
        }

        /// Waits until this is what is known.
        async fn is(&self, device: &str, state: State) {
            let known = async {
                while self.state(device) != state {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let known = timeout(TOO_LONG, known).await;
            assert!(known.is_ok(), "{:?} and not {state:?}", self.state(device));
        }

        /// Types the right PIN for this, and waits until the house has looked at it. The order still waits for its
        /// driver, if that takes its time.
        async fn has_looked(&self, want: Want<'static>) -> Try {
            let (name, ..) = want.order().unwrap();
            let ticket = self.front("wall").ticket(name).await.unwrap();
            let entered = self.enter_with("wall", want, ticket, RIGHT);
            all_turns().await;
            while self.wrong_so_far() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            entered
        }

        /// What the garage door or the alarm has to do now, if anything.
        fn told(&mut self, device: &str) -> Option<Goal> {
            let driver = self.driver(device);
            match driver.jobs.try_recv() {
                Ok(Job::Goal(job)) => job.take(&driver.link),
                _ => None,
            }
        }

        async fn goal(&mut self, device: &str) -> GoalJob {
            match timeout(TOO_LONG, self.driver(device).jobs.recv()).await {
                Ok(Some(Job::Goal(job))) => job,
                _ => panic!("no order"),
            }
        }

        /// Waits for this order, and does it.
        async fn does(&mut self, device: &str, goal: Goal, state: State) {
            let job = self.goal(device).await;
            assert_eq!(job.take(&self.driver(device).link), Some(goal));
            advance(Duration::from_millis(500)).await;
            self.driver(device).link.report(state);
        }

        pub async fn wrong(&self, name: &str) -> PinError {
            let ticket = self.ticket(name).await;
            self.enter(name, ticket, WRONG).await.unwrap().unwrap_err()
        }

        /// Unlocks with the right PIN, and locks again. How many were wrong before it.
        pub async fn right(&mut self, name: &str) -> u32 {
            let ticket = self.ticket(name).await;
            let entered = self.enter(name, ticket, RIGHT);
            self.unlocks().await;
            let right = entered.await.unwrap().unwrap();
            assert_eq!(right.done, Ok(()));
            self.moves(Bolt::Locked).await;
            right.wrong_tries
        }

        pub fn turned(&mut self) -> Option<Turn> {
            match self.bolt.jobs.try_recv() {
                Ok(Job::Bolt(job)) => job.take(&self.bolt.link),
                _ => None,
            }
        }

        async fn order(&mut self) -> BoltJob {
            match timeout(TOO_LONG, self.bolt.jobs.recv()).await {
                Ok(Some(Job::Bolt(job))) => job,
                _ => panic!("no order"),
            }
        }

        /// Waits for an order, and does it.
        async fn unlocks(&mut self) {
            let job = self.order().await;
            assert_eq!(job.take(&self.bolt.link), Some(Turn::Unlock));
            self.moves(Bolt::Unlocked).await;
        }

        async fn moves(&self, to: Bolt) {
            advance(Duration::from_millis(500)).await;
            self.bolt.link.report(State::Lock(to));
        }

        pub async fn seconds(&self, seconds: u32) {
            for _ in 0..seconds {
                advance(TICK).await;
                self.hub.tick(NOON);
            }
        }

        pub fn wrong_so_far(&self) -> u32 {
            self.hub.tries().unwrap().wrong
        }
    }

    pub(super) type Try = JoinHandle<Result<RightPin, PinError>>;
    type Sent = JoinHandle<Result<(), SendError>>;

    pub(super) fn settings(folder: &Folder) -> Settings {
        Settings::parse(&settings_text(folder)).unwrap()
    }

    fn settings_text(folder: &Folder) -> String {
        let key = |name| KeyHash::of(name).to_hex();
        format!(
            r#"
            listen = "127.0.0.1:0"
            devices = [
                {{ name = "sea-door", kind = "door", silent_after_minutes = 100 }},
                {{ name = "sea-bolt", kind = "lock", door = "sea-door", silent_after_minutes = 100, pretend = true }},
                {{ name = "sea-garage", kind = "garage", silent_after_minutes = 100, pretend = true }},
                {{ name = "sea-alarm", kind = "alarm", silent_after_minutes = 100, pretend = true }},
            ]
            callers = [
                {{ name = "wall", key_hash = "{}", devices = "all", may = ["read", "lock", "unlock_with_pin", "open_garage_with_pin", "set_alarm"] }},
                {{ name = "phone", key_hash = "{}", devices = ["sea-bolt"], may = ["lock", "unlock_with_pin"] }},
                {{ name = "den", key_hash = "{}", devices = ["sea-door"], may = ["read", "lock", "unlock_with_pin"] }},
                {{ name = "captain", devices = "all", may = ["read", "lock", "unlock"] }},
                {{ name = "button", devices = "all", may = ["read", "lock"] }},
                {{ name = "watch", devices = "all", may = ["read", "see_lock", "see_garage", "see_alarm"] }},
                {{ name = "guest", devices = "all", may = ["read", "control"] }},
                {{ name = "hall", key_hash = "{}", devices = "all", may = ["lock", "unlock_with_pin", "cameras_with_pin", "family_with_pin"] }},
                {{ name = "porch", key_hash = "{}", devices = [], may = ["cameras_with_pin", "wall_with_pin"] }},
                {{ name = "agent", key_hash = "{}", devices = "all", may = ["read", "control", "lock", "check_passes"] }},
            ]
            auto_lock = [{{ lock = "sea-bolt", delay_minutes = 10 }}]
            [pins]
            file = {:?}
            secret_file = {:?}
            "#,
            key("wall"),
            key("phone"),
            key("den"),
            key("hall"),
            key("porch"),
            key("agent"),
            folder.pins(),
            folder.secret(),
        )
    }

    /// Waits until this is in the file.
    async fn is_saved(folder: &Folder, what: impl Fn(Saved) -> bool) {
        let wait = async {
            while !what(pins::tests::saved(folder)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(TOO_LONG, wait).await.unwrap();
    }

    /// Lets everything that waits have its turn, without the time going on.
    async fn all_turns() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_right_pin_unlocks_and_says_how_many_were_wrong() {
        let folder = Folder::new("right");
        let mut house = House::with_pin(&folder);
        for (name, left) in [("wall", 4), ("phone", 3)] {
            let wrong = PinError::Wrong { tries_left: left };
            assert_eq!(house.wrong(name).await, wrong);
        }
        assert_eq!(house.turned(), None);
        // The count outlives a restart.
        house.ends(&folder).await;
        let mut house = House::new(&folder);
        let ticket = house.ticket("wall").await;
        let entered = house.enter("wall", ticket, RIGHT);
        house.unlocks().await;
        let right = RightPin {
            wrong_tries: 2,
            done: Ok(()),
        };
        assert_eq!(entered.await.unwrap(), Ok(right));
        // Once for each ticket.
        let again = house.enter("wall", ticket, RIGHT).await.unwrap();
        assert_eq!(again, Err(PinError::NoTicket));
        assert_eq!(house.turned(), None);
        assert_eq!(house.wrong_so_far(), 0);
        is_saved(&folder, |saved| saved.wrong == 0).await;
    }

    /// Whoever may not know about the lock hears what they hear about nothing, and nothing is counted.
    #[tokio::test(start_paused = true)]
    async fn who_may_not_gets_no_ticket_and_no_try() {
        let folder = Folder::new("rights");
        let mut house = House::with_pin(&folder);
        let good = house.ticket("wall").await;
        let forbidden = PinError::Send(SendError::Forbidden);
        let needs_none = PinError::Send(SendError::WrongKind);
        for (name, device, why) in [
            ("guest", "sea-bolt", NOTHING_THERE),
            ("guest", "no-such-bolt", NOTHING_THERE),
            // It may unlock with a PIN, but this lock isn't on its list.
            ("den", "sea-bolt", NOTHING_THERE),
            ("den", "no-such-bolt", NOTHING_THERE),
            ("wall", "no-such-bolt", NOTHING_THERE),
            ("wall", "sea-door", needs_none),
            ("button", "sea-bolt", forbidden),
            ("watch", "sea-bolt", forbidden),
            ("captain", "sea-bolt", needs_none),
        ] {
            let front = house.front(name);
            assert_eq!(front.ticket(device).await.err(), Some(why), "{name}");
            let pin = Pin::parse(RIGHT).unwrap();
            let entered = front.order_with_pin(Want::Unlock(device), good, pin).await;
            assert_eq!(entered, Err(why), "{name}");
        }
        // Without a PIN, the right to use one is worth nothing.
        let unlock = Command::Turn(Turn::Unlock);
        let without = house.front("wall").send("sea-bolt", unlock).await;
        assert_eq!(without, Err(SendError::NeedsPin));
        // Somebody else's ticket.
        let stolen = house.enter("phone", good, RIGHT).await.unwrap();
        assert_eq!(stolen, Err(PinError::NoTicket));
        assert_eq!((house.wrong_so_far(), house.turned()), (0, None));
    }

    #[tokio::test(start_paused = true)]
    async fn after_five_wrong_ones_nobody_looks_not_even_after_a_restart() {
        let folder = Folder::new("pause");
        let mut house = House::with_pin(&folder);
        let early = house.ticket("phone").await;
        for left in [4, 3, 2, 1, 0] {
            let wrong = PinError::Wrong { tries_left: left };
            assert_eq!(house.wrong("wall").await, wrong);
        }
        let minutes = |minutes: u64| PinError::Paused {
            left: Duration::from_secs(minutes * 60),
        };
        let entered = house.enter("phone", early, RIGHT).await.unwrap();
        assert_eq!(entered, Err(minutes(15)));
        // And no ticket. The house can say so without writing anything.
        folder.close(true);
        let ticket = house.front("wall").ticket("sea-bolt").await;
        assert_eq!(ticket.err(), Some(minutes(15)));
        folder.close(false);
        house.seconds(10 * 60).await;
        is_saved(&folder, |saved| saved.waited >= Duration::from_secs(9 * 60)).await;
        assert_eq!((house.wrong_so_far(), house.turned()), (5, None));

        house.ends(&folder).await;
        let mut house = House::new(&folder);
        let Err(PinError::Paused { left }) = house.front("wall").ticket("sea-bolt").await else {
            panic!("a ticket in a pause");
        };
        let left = left.as_secs();
        assert!((5 * 60 - 1..=6 * 60).contains(&left), "{left}");
        house.seconds(6 * 60).await;
        let ticket = house.ticket("wall").await;
        let entered = house.enter("wall", ticket, RIGHT);
        house.unlocks().await;
        assert_eq!(entered.await.unwrap().unwrap().wrong_tries, 5);
    }

    /// Somebody took the phone along. At the wall, the parents go on unlocking.
    #[tokio::test(start_paused = true)]
    async fn neither_a_right_pin_elsewhere_nor_other_settings_clear_a_screens_wrong_ones() {
        let folder = Folder::new("own");
        let mut house = House::with_pin(&folder);
        for left in [4, 3, 2, 1, 0] {
            let wrong = PinError::Wrong { tries_left: left };
            assert_eq!(house.wrong("phone").await, wrong);
            assert_eq!(house.right("wall").await, 1);
        }
        let pause = async |house: &House| match house.front("phone").ticket("sea-bolt").await {
            Err(PinError::Paused { left }) => left.as_secs(),
            other => panic!("no pause: {:?}", other.err()),
        };
        assert!(pause(&house).await > 14 * 60);
        house.seconds(10 * 60).await;
        let waited = |saved: &Saved| saved.screens.get("phone").map(|it| it.waited.as_secs());
        is_saved(&folder, |saved| waited(&saved) >= Some(9 * 60)).await;
        house.ends(&folder).await;

        // While it is gone from the settings, its count stays. A new name starts with none.
        let renamed = settings_text(&folder).replacen("\"phone\"", "\"tablet\"", 1);
        let mut house = House::start(Settings::parse(&renamed).unwrap());
        assert_eq!(house.right("tablet").await, 0);
        house.seconds(10 * 60).await;
        house.wrong("tablet").await;
        house.ends(&folder).await;
        let mut house = House::new(&folder);
        let left = pause(&house).await;
        assert!((5 * 60 - 1..=6 * 60).contains(&left), "{left}");
        house.seconds(6 * 60).await;
        assert_eq!(house.right("phone").await, 1);
        // Only the tablet's is left.
        is_saved(&folder, |saved| {
            saved.screens.keys().eq(["tablet".into()].iter())
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_file_that_is_right_nobody_unlocks_with_a_pin() {
        type Break = fn(&Folder);
        let breaks: [(&str, Break); 7] = [
            ("missing", |it| fs::remove_file(it.pins()).unwrap()),
            ("changed", |it| {
                let all = fs::read_to_string(it.pins()).unwrap();
                fs::write(it.pins(), all.replace("ezra", "noor")).unwrap();
            }),
            ("open", |it| it.allow(0o640)),
            ("nobody", |it| {
                pins::forget(&settings(it), "ezra").unwrap();
            }),
            ("no-secret", |it| fs::remove_file(it.secret()).unwrap()),
            ("other-secret", |it| it.new_secret()),
            // It can be read, and not written: a new one can't be put beside it.
            ("full", |it| it.close(true)),
        ];
        for (name, damage) in breaks {
            let folder = Folder::new(name);
            let mut house = House::with_pin(&folder);
            let ticket = house.ticket("wall").await;
            damage(&folder);
            let entered = house.enter("wall", ticket, RIGHT).await.unwrap();
            assert_eq!(entered, Err(PinError::Off), "{name}");
            assert_eq!((house.wrong_so_far(), house.turned()), (1, None), "{name}");
            let next = house.front("wall").ticket("sea-bolt").await;
            assert_eq!(next.err(), Some(PinError::Off), "{name}");
        }
    }

    /// With the wrong one, every right PIN would look wrong.
    #[tokio::test(start_paused = true)]
    async fn another_secret_costs_no_tries_and_the_old_one_works_again() {
        let folder = Folder::new("secret");
        let mut house = House::with_pin(&folder);
        let old = fs::read(folder.secret()).unwrap();
        folder.new_secret();
        for _ in 0..6 {
            let ticket = house.front("wall").ticket("sea-bolt").await;
            assert_eq!(ticket.err(), Some(PinError::Off));
        }
        fs::write(folder.secret(), old).unwrap();
        let ticket = house.ticket("wall").await;
        let entered = house.enter("wall", ticket, RIGHT);
        house.unlocks().await;
        assert_eq!(entered.await.unwrap().unwrap().wrong_tries, 0);
    }

    /// The file can still be read, but nobody can save a try.
    #[tokio::test(start_paused = true)]
    async fn a_full_disk_costs_no_tries() {
        let folder = Folder::new("full-disk");
        let mut house = House::with_pin(&folder);
        house.ticket("wall").await;
        folder.close(true);
        for _ in 0..6 {
            let ticket = house.front("wall").ticket("sea-bolt").await;
            assert_eq!(ticket.err(), Some(PinError::Off));
        }
        folder.close(false);
        let ticket = house.ticket("wall").await;
        let entered = house.enter("wall", ticket, RIGHT);
        house.unlocks().await;
        assert_eq!(entered.await.unwrap().unwrap().wrong_tries, 0);
    }

    /// Whoever locked has heard that it is locked.
    #[tokio::test(start_paused = true)]
    async fn a_newer_lock_beats_an_older_pin() {
        let folder = Folder::new("newer");
        let mut house = House::with_pin(&folder);
        house.wrong("wall").await;
        house.moves(Bolt::Unlocked).await;
        let ticket = house.ticket("wall").await;
        let busy = pins::tests::hold(&folder);
        let entered = house.enter("wall", ticket, RIGHT);
        all_turns().await;
        let button = house.front("button");
        let lock = Command::Turn(Turn::Lock);
        let locked = tokio::spawn(async move { button.send("sea-bolt", lock).await });
        assert_eq!(house.order().await.take(&house.bolt.link), Some(Turn::Lock));
        house.moves(Bolt::Locked).await;
        assert_eq!(locked.await.unwrap(), Ok(()));
        drop(busy);
        let right = RightPin {
            wrong_tries: 1,
            done: Err(SendError::Replaced),
        };
        assert_eq!(entered.await.unwrap(), Ok(right));
        assert_eq!((house.wrong_so_far(), house.turned()), (0, None));
        // The next one is the newest again.
        let ticket = house.ticket("wall").await;
        let entered = house.enter("wall", ticket, RIGHT);
        house.unlocks().await;
        assert_eq!(entered.await.unwrap().unwrap().done, Ok(()));
    }

    /// Somebody stands at the door and has just typed a PIN. If looking at it took no time, it would have
    /// stopped auto-lock.
    #[tokio::test(start_paused = true)]
    async fn auto_lock_does_not_beat_a_pin() {
        let folder = Folder::new("auto");
        let mut house = House::with_pin(&folder);
        house.moves(Bolt::Unlocked).await;
        house.seconds(10 * 60 - 1).await;
        let ticket = house.ticket("wall").await;
        let busy = pins::tests::hold(&folder);
        let entered = house.enter("wall", ticket, RIGHT);
        all_turns().await;
        house.seconds(2).await;
        assert_eq!(house.turned(), Some(Turn::Lock));
        house.moves(Bolt::Locked).await;
        drop(busy);
        house.unlocks().await;
        assert_eq!(entered.await.unwrap().unwrap().done, Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_restart_a_pause_goes_on_by_itself() {
        let folder = Folder::new("goes-on");
        let house = House::with_pin(&folder);
        for _ in 0..5 {
            house.wrong("wall").await;
        }
        house.ends(&folder).await;
        let house = House::new(&folder);
        house.hub.tick(NOON);
        let counts = async {
            while house.hub.tries().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(TOO_LONG, counts).await.unwrap();
        house.seconds(15 * 60).await;
        house.ticket("wall").await;
    }

    /// The 4 seconds begin when the PIN comes in, and not when somebody has looked at it.
    #[tokio::test(start_paused = true)]
    async fn an_unlock_is_as_old_as_its_pin() {
        let folder = Folder::new("late");
        let mut house = House::with_pin(&folder);
        for (looks, waits, unlocks) in [(3, 0, true), (3, 1, false), (4, 0, false)] {
            let ticket = house.ticket("wall").await;
            // Nobody can look at a PIN for as long as somebody else writes the file.
            let busy = pins::tests::hold(&folder);
            let entered = house.enter("wall", ticket, RIGHT);
            all_turns().await;
            house.seconds(looks).await;
            drop(busy);
            if looks == 4 {
                assert_eq!(entered.await.unwrap(), Err(PinError::Off));
                assert_eq!(house.turned(), None);
                continue;
            }
            let job = house.order().await;
            house.seconds(waits).await;
            let turned = job.take(&house.bolt.link);
            assert_eq!(turned, unlocks.then_some(Turn::Unlock));
            if unlocks {
                house.moves(Bolt::Unlocked).await;
                assert_eq!(entered.await.unwrap().unwrap().done, Ok(()));
                house.moves(Bolt::Locked).await;
            } else {
                let done = entered.await.unwrap().unwrap().done;
                assert_eq!(done, Err(SendError::Offline));
            }
        }
    }

    /// Nobody knows how old it is.
    #[tokio::test(start_paused = true)]
    async fn after_standing_still_a_pin_unlocks_nothing_and_does_not_count() {
        let folder = Folder::new("hung");
        let mut house = House::with_pin(&folder);
        house.hub.tick(NOON);
        let ticket = house.ticket("wall").await;
        advance(HUNG + TICK).await;
        let ask_again = SendError::AskAgain;
        let entered = house.enter("wall", ticket, RIGHT).await.unwrap();
        assert_eq!(entered, Err(PinError::Send(ask_again)));
        assert_eq!((house.wrong_so_far(), house.turned()), (0, None));

        // It hangs while somebody looks.
        house.hub.tick(NOON);
        advance(WAKES_UP).await;
        house.hub.tick(NOON);
        let busy = pins::tests::hold(&folder);
        let entered = house.enter("wall", ticket, RIGHT);
        all_turns().await;
        advance(HUNG + Duration::from_millis(500)).await;
        drop(busy);
        assert_eq!(entered.await.unwrap().unwrap().done, Err(ask_again));
        assert_eq!(house.turned(), None);
    }

    /// The steady clock stood still, so an old ticket looks new.
    #[tokio::test(start_paused = true)]
    async fn after_a_sleep_no_ticket_and_no_look_from_before_is_good() {
        let folder = Folder::new("slept");
        let mut house = House::with_pin(&folder);
        let sleep = |house: &House| house.hub.core().last.1 -= Duration::from_secs(3600);
        let ticket = house.ticket("wall").await;
        sleep(&house);
        house.seconds(3).await;
        let entered = house.enter("wall", ticket, RIGHT).await.unwrap();
        assert_eq!(entered, Err(PinError::NoTicket));
        assert_eq!(house.wrong_so_far(), 0);

        let ticket = house.ticket("wall").await;
        let busy = pins::tests::hold(&folder);
        let entered = house.enter("wall", ticket, RIGHT);
        all_turns().await;
        sleep(&house);
        // Nobody compares it any more, although somebody waits.
        assert!(house.hub.tries_while(ticket).is_none());
        drop(busy);
        assert_eq!(entered.await.unwrap(), Err(PinError::NoTicket));
        assert_eq!((house.wrong_so_far(), house.turned()), (1, None));
        // It would have saved the count first.
        assert_eq!(pins::tests::saved(&folder).wrong, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn who_hangs_up_has_made_a_wrong_try_and_unlocks_nothing() {
        let folder = Folder::new("gone");
        let mut house = House::with_pin(&folder);
        let ticket = house.ticket("wall").await;
        let other = house.ticket("phone").await;
        let busy = pins::tests::hold(&folder);
        let entered = house.enter("wall", ticket, RIGHT);
        all_turns().await;
        // One at a time. The ticket stays good.
        let second = house.enter("phone", other, RIGHT).await.unwrap();
        assert_eq!(second, Err(PinError::Busy));
        let goes_on = |ticket| house.hub.tries_while(ticket).is_some();
        assert!(goes_on(ticket) && !goes_on(other));
        entered.abort();
        assert!(entered.await.is_err());
        // From here on, nobody compares it any more.
        assert!(!goes_on(ticket));
        drop(busy);
        assert_eq!((house.wrong_so_far(), house.turned()), (1, None));
        let entered = house.enter("phone", other, RIGHT);
        house.unlocks().await;
        assert_eq!(entered.await.unwrap().unwrap().wrong_tries, 1);
        assert_eq!(house.turned(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn two_services_never_count_in_the_same_file() {
        let folder = Folder::new("two");
        let house = House::with_pin(&folder);
        house.ticket("wall").await;
        let other = House::new(&folder);
        let ticket = other.front("wall").ticket("sea-bolt").await;
        assert_eq!(ticket.err(), Some(PinError::Off));
        house.ends(&folder).await;
        other.ticket("wall").await;
    }

    /// The same way as an unlock, with the same tries.
    #[tokio::test(start_paused = true)]
    async fn only_a_right_pin_opens_the_garage_or_turns_the_alarm_off() {
        let folder = Folder::new("goals");
        let mut house = House::with_pin(&folder);
        for (device, want, goal, reached) in [
            (GARAGE, Want::OpenGarage(GARAGE), Goal::GarageOpen, OPEN),
            (
                ALARM,
                Want::AlarmOff(ALARM),
                Goal::AlarmOff,
                State::Alarm(Alarm::Off),
            ),
        ] {
            // Without one: nobody, whatever they may do.
            for (name, why) in [
                ("wall", SendError::NeedsPin),
                ("watch", SendError::Forbidden),
                ("captain", SendError::NoSuchDevice),
                ("agent", SendError::NoSuchDevice),
                ("hall", SendError::NoSuchDevice),
            ] {
                let sent = house.send(name, device, goal).await.unwrap();
                assert_eq!(sent, Err(why), "{name}");
            }
            // A ticket for the lock or for a pass is worth nothing here, and one for this nothing there.
            let front = house.front("wall");
            let other = house.ticket("wall").await;
            let entered = house.enter_with("wall", want, other, RIGHT).await.unwrap();
            assert_eq!(entered, Err(PinError::NoTicket));
            let ticket = front.ticket(device).await.unwrap();
            let entered = house.enter("wall", ticket, RIGHT).await.unwrap();
            assert_eq!(entered, Err(PinError::NoTicket));
            // Nor is it for somebody who only sees the device.
            let entered = house
                .enter_with("watch", want, ticket, RIGHT)
                .await
                .unwrap();
            assert_eq!(entered, Err(PinError::Send(SendError::Forbidden)));
            assert_eq!(house.wrong_so_far(), 0);
            // A wrong PIN counts for everything.
            let entered = house.enter_with("wall", want, ticket, WRONG).await.unwrap();
            assert_eq!(entered, Err(PinError::Wrong { tries_left: 4 }));
            assert_eq!(house.wrong("wall").await, PinError::Wrong { tries_left: 3 });
            assert_eq!((house.told(GARAGE), house.told(ALARM)), (None, None));

            let ticket = front.ticket(device).await.unwrap();
            let entered = house.enter_with("wall", want, ticket, RIGHT);
            house.does(device, goal, reached).await;
            let right = RightPin {
                wrong_tries: 2,
                done: Ok(()),
            };
            assert_eq!(entered.await.unwrap(), Ok(right));
            assert_eq!(house.state(device), reached);
            let again = house.enter_with("wall", want, ticket, RIGHT).await.unwrap();
            assert_eq!(again, Err(PinError::NoTicket));
        }
        // After five wrong ones, nothing opens with a right one either.
        for _ in 0..5 {
            house.wrong("wall").await;
        }
        for device in [GARAGE, ALARM] {
            let ticket = house.front("wall").ticket(device).await;
            assert!(matches!(ticket.err(), Some(PinError::Paused { .. })));
        }
        assert_eq!((house.told(GARAGE), house.told(ALARM)), (None, None));
        assert_eq!(house.turned(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_garage_door_opens_soon_or_not_at_all() {
        let folder = Folder::new("garage-late");
        let mut house = House::with_pin(&folder);
        let want = Want::OpenGarage(GARAGE);
        // Looking at the PIN took long, or the driver did.
        for (looks, waits) in [(3, 1), (0, 4)] {
            let ticket = house.front("wall").ticket(GARAGE).await.unwrap();
            let busy = pins::tests::hold(&folder);
            let entered = house.enter_with("wall", want, ticket, RIGHT);
            all_turns().await;
            house.seconds(looks).await;
            drop(busy);
            let job = house.goal(GARAGE).await;
            house.seconds(waits).await;
            assert_eq!(job.take(&house.garage.link), None);
            let done = entered.await.unwrap().unwrap().done;
            assert_eq!(done, Err(SendError::Offline));
        }
        // It never says that it is open, and nobody is told so.
        let ticket = house.front("wall").ticket(GARAGE).await.unwrap();
        let entered = house.enter_with("wall", want, ticket, RIGHT);
        let job = house.goal(GARAGE).await;
        assert_eq!(job.take(&house.garage.link), Some(Goal::GarageOpen));
        house.garage.link.report(State::Garage(Garage::Moving));
        house.seconds(20).await;
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::NotConfirmed));

        // The service stood still while somebody looked at the PIN.
        let ticket = house.front("wall").ticket(GARAGE).await.unwrap();
        let busy = pins::tests::hold(&folder);
        let entered = house.enter_with("wall", want, ticket, RIGHT);
        all_turns().await;
        advance(HUNG + Duration::from_millis(500)).await;
        drop(busy);
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::AskAgain));
        assert_eq!(house.told(GARAGE), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_alarm_that_somebody_turns_on_beats_an_older_pin() {
        let folder = Folder::new("alarm");
        let mut house = House::with_pin(&folder);
        let want = Want::AlarmOff(ALARM);
        let ticket = house.front("wall").ticket(ALARM).await.unwrap();
        let busy = pins::tests::hold(&folder);
        let entered = house.enter_with("wall", want, ticket, RIGHT);
        all_turns().await;
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        house.does(ALARM, Goal::AlarmOn, ON).await;
        assert_eq!(sent.await.unwrap(), Ok(()));
        drop(busy);
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::Replaced));
        assert_eq!((house.told(ALARM), house.state(ALARM)), (None, ON));

        // Nobody silences it by turning it on, also when it begins to ring only now.
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        let job = house.goal(ALARM).await;
        house.alarm.link.report(RINGING);
        assert_eq!(job.take(&house.alarm.link), None);
        assert_eq!(sent.await.unwrap(), Err(SendError::Ringing));
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        assert_eq!(sent.await.unwrap(), Err(SendError::Ringing));
        assert_eq!((house.told(ALARM), house.state(ALARM)), (None, RINGING));
    }

    /// Neither a PIN that somebody is looking at nor an order that waits for its driver.
    #[tokio::test(start_paused = true)]
    async fn turning_on_an_alarm_that_rings_stops_no_pin() {
        let folder = Folder::new("alarm-rings");
        let mut house = House::with_pin(&folder);
        let refused = Err(SendError::Ringing);
        house.alarm.link.report(RINGING);
        let ticket = house.front("wall").ticket(ALARM).await.unwrap();
        let busy = pins::tests::hold(&folder);
        let entered = house.enter_with("wall", Want::AlarmOff(ALARM), ticket, RIGHT);
        all_turns().await;
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        assert_eq!(sent.await.unwrap(), refused);
        drop(busy);
        let job = house.goal(ALARM).await;
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        assert_eq!(sent.await.unwrap(), refused);
        assert_eq!(job.take(&house.alarm.link), Some(Goal::AlarmOff));
        advance(TICK).await;
        house.alarm.link.report(OFF);
        assert_eq!(entered.await.unwrap().unwrap().done, Ok(()));
    }

    /// Whoever turns it on while it is being silenced has asked last.
    #[tokio::test(start_paused = true)]
    async fn an_alarm_ends_on_when_somebody_turns_it_on_right_after_a_pin() {
        let folder = Folder::new("alarm-last");
        let mut house = House::with_pin(&folder);
        house.runs();
        house.plays(ALARM, &[]).await;
        let rings = async |house: &House| {
            let sent = house.send("wall", ALARM, Goal::AlarmOn).await.unwrap();
            assert_eq!(sent, Ok(()));
            let rings = Pretend::Alarm(AlarmMove::Ringing);
            house.changes(ALARM, rings).await;
            assert_eq!(house.state(ALARM), RINGING);
        };
        rings(&house).await;
        let entered = house.has_looked(Want::AlarmOff(ALARM)).await;
        // The driver has it.
        house.is(ALARM, State::Alarm(Alarm::Unknown)).await;
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::Replaced));
        assert_eq!(sent.await.unwrap(), Ok(()));
        house.seconds(5).await;
        assert_eq!(house.state(ALARM), ON);

        // One that is stuck goes on ringing, and says so after its driver has the order.
        rings(&house).await;
        house.changes(ALARM, Pretend::Jams(true)).await;
        let entered = house.has_looked(Want::AlarmOff(ALARM)).await;
        house.is(ALARM, State::Alarm(Alarm::Unknown)).await;
        house.is(ALARM, RINGING).await;
        let sent = house.send("wall", ALARM, Goal::AlarmOn).await.unwrap();
        assert_eq!(sent, Err(SendError::Ringing));
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::NotConfirmed));
    }

    #[tokio::test(start_paused = true)]
    async fn a_garage_door_that_opens_and_never_says_so_isnt_closed() {
        let folder = Folder::new("garage-silent");
        let mut house = House::with_pin(&folder);
        house.runs();
        house.plays(GARAGE, &[Pretend::Silent(true)]).await;
        assert_eq!(house.state(GARAGE), CLOSED);
        let entered = house.has_looked(Want::OpenGarage(GARAGE)).await;
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::NotConfirmed));
        assert!(house.state(GARAGE).is_unknown());
        house.changes(GARAGE, Pretend::Silent(false)).await;
        assert_eq!(house.state(GARAGE), OPEN);
    }

    /// Whoever asked for "on" heard that they have to ask again. The older "off" must not go out after that.
    #[tokio::test(start_paused = true)]
    async fn an_order_that_is_refused_after_standing_still_ends_an_older_one() {
        let folder = Folder::new("alarm-hung");
        let mut house = House::with_pin(&folder);
        let on = house.send("wall", ALARM, Goal::AlarmOn);
        house.plays(ALARM, &[]).await;
        assert_eq!(on.await.unwrap(), Ok(()));
        house.changes(ALARM, Pretend::SlowSeconds(3)).await;
        house.hub.tick(NOON);
        let entered = house.has_looked(Want::AlarmOff(ALARM)).await;
        // From here on, nothing ticks.
        tokio::time::sleep(HUNG + Duration::from_millis(50)).await;
        assert_eq!(house.state(ALARM), ON);
        let sent = house.send("wall", ALARM, Goal::AlarmOn).await.unwrap();
        assert_eq!(sent, Err(SendError::AskAgain));
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::Replaced));
        house.seconds(40).await;
        assert_eq!(house.state(ALARM), ON);

        // An older one that is refused ends no newer one.
        let folder = Folder::new("alarm-hung-newer");
        let mut house = House::with_pin(&folder);
        house.hub.tick(NOON);
        let ticket = house.front("wall").ticket(ALARM).await.unwrap();
        let busy = pins::tests::hold(&folder);
        let entered = house.enter_with("wall", Want::AlarmOff(ALARM), ticket, RIGHT);
        all_turns().await;
        let sent = house.send("wall", ALARM, Goal::AlarmOn);
        let job = house.goal(ALARM).await;
        advance(HUNG + Duration::from_millis(50)).await;
        drop(busy);
        let done = entered.await.unwrap().unwrap().done;
        assert_eq!(done, Err(SendError::AskAgain));
        assert_eq!(job.take(&house.alarm.link), Some(Goal::AlarmOn));
        advance(TICK).await;
        house.alarm.link.report(ON);
        assert_eq!(sent.await.unwrap(), Ok(()));
    }

    /// Unknown is never "closed" or "off".
    #[tokio::test(start_paused = true)]
    async fn a_garage_door_and_an_alarm_that_say_nothing_are_unknown() {
        let folder = Folder::new("goals-unknown");
        let house = House::with_pin(&folder);
        let unknown = |house: &House| [GARAGE, ALARM].map(|it| house.state(it).is_unknown());
        let says = |house: &House| {
            house.garage.link.report(CLOSED);
            house.alarm.link.report(State::Alarm(Alarm::Off));
            assert_eq!(unknown(house), [false; 2]);
        };
        says(&house);
        house.seconds(100 * 60 + 1).await;
        assert_eq!(unknown(&house), [true; 2]);
        // After a sleep, until each has said something new.
        says(&house);
        house.hub.core().last.1 -= Duration::from_secs(3600);
        house.seconds(1).await;
        assert_eq!(unknown(&house), [true; 2]);
        // Something that such a device can't say.
        says(&house);
        house.garage.link.report(State::Alarm(Alarm::Off));
        house.alarm.link.report(CLOSED);
        assert_eq!(unknown(&house), [true; 2]);
    }
}
