//! The holder of an interactive clone: a PTY with the clone's program on it, which answers the program's status probe, reports its OSC 7501 states and lets the daemon paste, resize and attach over a Unix socket.

mod client;
mod command;
mod holder;
pub mod protocol;
pub mod scan;

pub use client::{Client, ConnectError, connect};
pub use command::command;
pub use holder::{Holder, exit_code};
pub use protocol::Size;
pub use scan::{Found, Keyboard, Report, Scanner};
