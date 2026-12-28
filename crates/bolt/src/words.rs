//! What can happen to a door and its bolt, and what can be done about it.
use vstd::prelude::*;

use crate::latest::Report;

verus! {

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Door {
    Open,
    Closed,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Bolt {
    Locked,
    Unlocked,
    Jammed,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Lock,
    Unlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Auto-lock after this long. `None`: the bolt only moves when a person asks.
    pub delay: Option<u64>,
    /// A door report older than this is worth nothing.
    pub door_max_age: u64,
    /// The same for the bolt.
    pub bolt_max_age: u64,
    /// An order that isn't confirmed after this long is over.
    pub confirm_within: u64,
    /// Auto-lock stops after this many orders in a row that didn't lock.
    pub tries: u8,
    /// When the door wasn't known to be locked for this long, somebody should look.
    pub too_long: u64,
    /// That time only starts over when the door is known to be locked for this long without a break.
    pub believe_after: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Time passed. Send one at least every second or so.
    Tick,
    Door(Report<Door>),
    Bolt(Report<Bolt>),
    /// Somebody who may do so asks for the bolt to move.
    Person(Turn),
    /// The driver took the order on its way: from now on the bolt may move, and what the lock says after this is about this
    /// order.
    Taken,
    /// Nothing known so far can be trusted, such as after the computer slept.
    Forget,
}

/// What to do now, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Send this order to the lock.
    Move(Turn),
    /// The order sent before is over. From now on it may not move the bolt, even if it is still on its way.
    End(Outcome),
    /// The person's order is refused, because the door is open.
    Refuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The lock says the bolt is where it was ordered to be.
    Done,
    Jammed,
    /// The lock didn't say so in time.
    NotConfirmed,
    /// The door opened, or for auto-lock, nobody knows any more that it is closed.
    DoorNotClosed,
    /// A person gave another order.
    Replaced,
    /// Time went backwards, or everything known was thrown away.
    Forgotten,
}

/// Something a person should look at. It ends when the bolt is locked or the door is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
    Jammed,
    /// Auto-lock used up its tries, and the door is still unlocked.
    NotLocking,
}

/// Why somebody should look at the door itself, whatever the reason. It stands beside the [`Alert`], and neither hides the other.
/// It ends only when the door is known to be locked, and stays so for a moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    /// A person asked for the door to be locked, and it didn't come to it.
    pub lock_failed: bool,
    /// It hasn't been known to be locked for too long.
    pub too_long: bool,
}

} // verus!
