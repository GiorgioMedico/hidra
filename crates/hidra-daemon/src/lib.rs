//! hidrad internals, split from `main.rs` so integration tests can reach them.

pub mod active_app;
mod api_receiver;
pub mod apply;
pub mod battery;
pub mod dbus;
pub mod divert;
pub mod exec;
#[cfg(test)]
mod fixture;
pub mod hotplug;
pub mod input;
pub mod output;
pub mod pairing;
pub mod profiles;
pub mod receiver_ops;
pub mod receivers;
pub(crate) mod setup;
pub mod startup;
pub mod state;
mod transfer;
pub mod validate;
pub mod worker;
