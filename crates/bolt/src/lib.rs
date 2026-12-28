//! When the bolt may move.
//!
//! Every order to the bolt goes through [`Keeper`], a person's too, and so does auto-lock. `make prove` has the prover check
//! its code for every sequence of events, not only for the tested ones. To see what is proved, read `history.rs`: first what
//! its words mean, then the promises. `keeper.rs` is the code, and `proof.rs` says why it keeps them.
//!
//! No clock, no network, no files: everything comes in as an argument. All times count from the same moment, such as the start
//! of the service, and all in the same unit.
#![no_std]
extern crate alloc;

pub mod history;
mod keeper;
mod latest;
#[cfg(verus_keep_ghost)]
mod proof;
mod words;

pub use keeper::Keeper;
pub use latest::{Latest, Report};
pub use words::{Act, Alert, Bolt, Door, Event, Limits, Look, Outcome, Turn};
