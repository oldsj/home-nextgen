//! What the house decides. No clock, no network, no files: everything comes in as an argument.
//!
//! - [`device`]: what there is, what state it can be in, and what can be asked of it.
//! - [`access`]: who may ask for what. The only place an order to unlock can come from.
//! - [`lock`]: every order to the bolt goes through [`lock::Keeper`], and so does auto-lock.
//! - [`fans`]: the morning fan rule.

pub mod access;
pub mod device;
pub mod fans;
pub mod lock;

pub use access::{Allowed, BoltOrder, Caller, Denied, Permission};
pub use device::{Bolt, Command, Door, Fan, Kind, Leak, Level, Light, Setting, State, Turn};
