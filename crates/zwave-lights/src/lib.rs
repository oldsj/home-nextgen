//! What our service and the program `zwave-lights` share: the words between them, and the keys.
//!
//! The program itself is in `main.rs`. What can reach the radio is only there, so our service can't use
//! it, not even by mistake.

pub mod keys;
pub mod words;
