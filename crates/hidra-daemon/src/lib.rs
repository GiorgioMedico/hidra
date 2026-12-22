//! hidrad internals, split from `main.rs` so integration tests can reach them.

pub mod apply;
pub mod battery;
pub mod dbus;
pub mod divert;
pub mod exec;
pub mod input;
pub mod output;
pub(crate) mod setup;
pub mod startup;
pub mod state;
pub mod validate;
pub mod worker;
