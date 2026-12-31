//! The `cloneyard daemon` process: settings, the socket and the methods it serves.

mod account;
mod adoption;
mod clone;
mod config;
mod daemon;
pub mod decision;
mod environment;
mod git;
mod handoff;
mod leftover;
mod node;
mod otlp;
pub mod paths;
mod process;
mod project;
mod property;
mod proposal;
mod removal;
mod repo;
mod retention;
mod router;
mod rules;
mod run;
mod sandbox;
mod scope;
mod search;
pub mod spool;
mod turn;
mod usage;
pub mod work;

pub use config::{Config, Log, Retention, Telemetry};
pub use daemon::Daemon;
pub use run::run;
pub use sandbox::Sandboxing;
