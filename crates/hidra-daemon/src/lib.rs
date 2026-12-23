//! hidrad internals, split from `main.rs` so integration tests can reach them.

pub mod active_app;
pub mod apply;
pub mod battery;
pub mod dbus;
pub mod divert;
pub mod exec;
#[cfg(test)]
mod fixture;
pub mod input;
pub mod output;
pub mod profiles;
pub(crate) mod setup;
pub mod startup;
pub mod state;
mod transfer;
pub mod validate;
pub mod worker;
