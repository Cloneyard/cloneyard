//! The holder of an interactive clone: a PTY with the clone's program on it, which answers the program's status probe, reports its OSC 7501 states and lets the daemon paste, resize and attach over a Unix socket.

pub mod scan;

pub use scan::{Found, Keyboard, Report, Scanner};
