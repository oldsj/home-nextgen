//! When a PIN may be looked at, and when it unlocks a door, opens a garage, turns an alarm off or gives a pass.
//!
//! Every try with a PIN goes through one [`Guard`], whatever it is for. It counts the wrong ones from all screens together, and
//! those from each screen alone. It never sees a PIN: somebody else compares it, and only when the guard says so. `make prove` has
//! the prover check its code for every sequence of events, not only for the tested ones. To see what is proved, read `history.rs`:
//! first what its words mean, then the promises. `guard.rs` is the code, and `proof.rs` says why it keeps them.
//!
//! No clock, no network, no files: everything comes in as an argument. All times are in nanoseconds, and count from the same
//! moment, such as the start of the service.
#![no_std]

mod guard;
pub mod history;
#[cfg(verus_keep_ghost)]
mod proof;
mod words;

pub use guard::Guard;
pub use words::{
    AlarmOff, Answer, Event, OpenGarage, Pass, Purpose, Saved, Ticket, Tries, Unlock, Want,
};
pub use words::{FIRST_PAUSE, LONGEST_PAUSE, SCREENS, TICKET_LASTS, TRIES};
