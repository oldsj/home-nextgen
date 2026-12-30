//! What can happen to a PIN, and what the guard says to it.
use vstd::prelude::*;

verus! {

pub const SECOND: u64 = 1_000_000_000;

/// A ticket is worth nothing when it is older than this.
pub const TICKET_LASTS: u64 = 30 * SECOND;

/// After this many wrong PINs in a row there is a pause, and after as many more the next one.
pub const TRIES: u32 = 5;

pub const FIRST_PAUSE: u64 = 15 * 60 * SECOND;

/// Each pause is twice as long as the one before, up to this one: a day. So without a right PIN on the same screen in between,
/// somebody who goes on guessing there for a year gets less than 2,000 tries, of a million PINs. But they can also keep the pad
/// closed on all screens. And after each right PIN on that same screen, the pauses begin
/// with the first one again.
pub const LONGEST_PAUSE: u64 = 24 * 3600 * SECOND;

/// How many screens there can be. Their numbers begin with 0.
pub const SCREENS: usize = 16;

/// What a pass is for. The guard only keeps them apart, and knows nothing else about them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Seeing the cameras inside.
    Cameras,
    /// Changing what the wall shows.
    Wall,
    /// One thing that only a parent may do, such as approving a chore.
    Family,
}

/// What somebody wants, and needs a right PIN for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// To unlock this device, once.
    Unlock { device: usize },
    /// To open this garage door, once.
    OpenGarage { device: usize },
    /// To turn this alarm off, once.
    AlarmOff { device: usize },
    /// A pass for this. It is worth nothing for a device.
    Pass(Purpose),
}

impl Want {
    pub(crate) fn is(self, other: Want) -> (is: bool)
        ensures
            is == (self == other),
    {
        match (self, other) {
            (Want::Unlock { device }, Want::Unlock { device: theirs }) => device == theirs,
            (Want::OpenGarage { device }, Want::OpenGarage { device: theirs }) => device == theirs,
            (Want::AlarmOff { device }, Want::AlarmOff { device: theirs }) => device == theirs,
            (Want::Pass(Purpose::Cameras), Want::Pass(Purpose::Cameras)) => true,
            (Want::Pass(Purpose::Wall), Want::Pass(Purpose::Wall)) => true,
            (Want::Pass(Purpose::Family), Want::Pass(Purpose::Family)) => true,
            _ => false,
        }
    }
}

/// Who wants what, and a number.
///
/// Whoever hands out tickets makes that number: a new one each time, that nobody can guess. The guard compares it and nothing
/// more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub screen: usize,
    pub want: Want,
    pub number: u128,
}

impl Ticket {
    pub(crate) fn is(self, other: Ticket) -> (is: bool)
        ensures
            is == (self == other),
    {
        self.screen == other.screen && self.want.is(other.want) && self.number == other.number
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Time passed.
    Tick,
    /// This screen asks for this ticket.
    Ask(Ticket),
    /// A PIN came in, with this ticket. Nobody has looked at it yet, so nobody can say here whether it is right.
    Try(Ticket),
    /// Somebody has looked at the PIN that came with this ticket. When that didn't work, it isn't right.
    Looked { ticket: Ticket, right: bool },
    /// Nobody knows how much time has passed, such as after the computer slept.
    Forget,
}

/// What the guard says to an event.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Nothing,
    /// The ticket is good from now on. An older one of the same screen isn't any more.
    Good,
    /// Look at the PIN, but first save what [`Guard::to_save`](crate::Guard::to_save) says now. If that doesn't work, don't look.
    Look,
    /// It is right, and its ticket was for unlocking.
    Unlock(Unlock),
    /// It is right, and its ticket was for opening a garage door.
    OpenGarage(OpenGarage),
    /// It is right, and its ticket was for turning an alarm off.
    AlarmOff(AlarmOff),
    /// It is right, and its ticket was for a pass.
    Pass(Pass),
    /// It is wrong. After as many more, there is a pause. With 0 it has begun.
    Wrong { tries_left: u32 },
    /// For this long, nobody looks at a PIN from this screen. So this doesn't say whether it was right.
    Paused { left: u64 },
    /// Somebody is looking at another PIN right now. This one didn't count, and its ticket is still good.
    Busy,
    /// This ticket isn't good, or not any more. Nobody looked at the PIN, or it was too late.
    NoTicket,
}

/// The word that this screen may unlock this device now, once.
///
/// Only a [`Guard`](crate::Guard) can give it, because nothing outside of this crate can make one or copy one.
#[derive(Debug, PartialEq, Eq)]
pub struct Unlock {
    pub(crate) screen: usize,
    pub(crate) device: usize,
    pub(crate) number: u128,
    pub(crate) wrong: u32,
}

impl Unlock {
    /// The ticket that it was for. It can't have been one for anything else.
    pub open(crate) spec fn was_for(self) -> Ticket {
        Ticket { screen: self.screen, want: Want::Unlock { device: self.device }, number: self.number }
    }

    pub fn device(&self) -> (device: usize)
        ensures
            self.was_for().want == (Want::Unlock { device }),
    {
        self.device
    }

    /// How many PINs were wrong since the last right one, from all screens together, or never turned out to be right.
    pub open(crate) spec fn came_after(self) -> u32 {
        self.wrong
    }

    pub fn wrong(&self) -> (wrong: u32)
        ensures
            wrong == self.came_after(),
    {
        self.wrong
    }
}

/// The word that this screen may open this garage door now, once.
///
/// It is another type than [`Unlock`], and nothing makes one from the other. Only a [`Guard`](crate::Guard) can give it, too.
#[derive(Debug, PartialEq, Eq)]
pub struct OpenGarage {
    pub(crate) screen: usize,
    pub(crate) device: usize,
    pub(crate) number: u128,
    pub(crate) wrong: u32,
}

impl OpenGarage {
    /// The ticket that it was for. It can't have been one for anything else.
    pub open(crate) spec fn was_for(self) -> Ticket {
        Ticket { screen: self.screen, want: Want::OpenGarage { device: self.device }, number: self.number }
    }

    pub fn device(&self) -> (device: usize)
        ensures
            self.was_for().want == (Want::OpenGarage { device }),
    {
        self.device
    }

    /// The same as [`Unlock::wrong`].
    pub open(crate) spec fn came_after(self) -> u32 {
        self.wrong
    }

    pub fn wrong(&self) -> (wrong: u32)
        ensures
            wrong == self.came_after(),
    {
        self.wrong
    }
}

/// The word that this screen may turn this alarm off now, once. It is a type of its own, as [`OpenGarage`] is.
#[derive(Debug, PartialEq, Eq)]
pub struct AlarmOff {
    pub(crate) screen: usize,
    pub(crate) device: usize,
    pub(crate) number: u128,
    pub(crate) wrong: u32,
}

impl AlarmOff {
    /// The ticket that it was for. It can't have been one for anything else.
    pub open(crate) spec fn was_for(self) -> Ticket {
        Ticket { screen: self.screen, want: Want::AlarmOff { device: self.device }, number: self.number }
    }

    pub fn device(&self) -> (device: usize)
        ensures
            self.was_for().want == (Want::AlarmOff { device }),
    {
        self.device
    }

    /// The same as [`Unlock::wrong`].
    pub open(crate) spec fn came_after(self) -> u32 {
        self.wrong
    }

    pub fn wrong(&self) -> (wrong: u32)
        ensures
            wrong == self.came_after(),
    {
        self.wrong
    }
}

/// The word that this screen gets a pass for this now, once. It is a type of its own, as [`OpenGarage`] is.
#[derive(Debug, PartialEq, Eq)]
pub struct Pass {
    pub(crate) screen: usize,
    pub(crate) purpose: Purpose,
    pub(crate) number: u128,
    pub(crate) wrong: u32,
}

impl Pass {
    /// The ticket that it was for. It can't have been one for a device.
    pub open(crate) spec fn was_for(self) -> Ticket {
        Ticket { screen: self.screen, want: Want::Pass(self.purpose), number: self.number }
    }

    pub fn screen(&self) -> (screen: usize)
        ensures
            screen == self.was_for().screen,
    {
        self.screen
    }

    pub fn purpose(&self) -> (purpose: Purpose)
        ensures
            self.was_for().want == Want::Pass(purpose),
    {
        self.purpose
    }

    /// The same as [`Unlock::wrong`].
    pub open(crate) spec fn came_after(self) -> u32 {
        self.wrong
    }

    pub fn wrong(&self) -> (wrong: u32)
        ensures
            wrong == self.came_after(),
    {
        self.wrong
    }
}

/// What has to outlive a restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// How many PINs in a row were wrong, or never turned out to be right.
    pub wrong: u32,
    /// How much time has passed for sure since the last of them.
    pub waited: u64,
    /// The same for each screen alone.
    pub screens: [Tries; SCREENS],
}

/// What has to outlive a restart about one screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tries {
    /// How many PINs in a row from this screen were wrong, or never turned out to be right.
    pub wrong: u32,
    /// How much time has passed for sure since the last of them.
    pub waited: u64,
}

} // verus!
