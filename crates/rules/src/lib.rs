//! What the house decides. No clock, no network, no files: everything comes in as an argument.
//!
//! - [`device`]: what there is, what state it can be in, and what can be asked of it.
//! - [`access`]: who may ask for what. The only place an order to unlock can come from.
//! - [`lock`]: every order to the bolt goes through [`lock::Keeper`], and so does auto-lock.
//! - [`goal`]: the same for an order to a garage door or an alarm. No rule gives one.
//! - [`pins`]: every try with a parent's PIN goes through [`pins::Guard`], for a device or for a pass.
//! - [`passes`]: what else a parent's PIN opens, and for how long.
//! - [`heats_again`]: turning a plug off when what is behind it heats again.
//! - [`on_too_long`]: turning a fan, a light or a plug off when it has been on for too long.
//! - [`timed`]: turning things off or on at a set time of day.

pub mod access;
pub mod device;
pub mod goal;
pub mod heats_again;
pub mod lock;
pub mod on_too_long;
pub mod passes;
pub mod pins;
pub mod timed;
mod tries;

pub use access::{Allowed, BoltOrder, Caller, Denied, GoalOrder, Permission};
pub use device::{Alarm, Bolt, Command, Door, Fan, Garage, Kind, Leak, Level, Light, Setting};
pub use device::{State, Turn};
pub use goal::Goal;
