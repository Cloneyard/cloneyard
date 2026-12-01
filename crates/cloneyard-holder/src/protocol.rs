//! The methods a holder serves on its socket, in JSON-RPC as the daemon's own are; `attach` turns the connection into the raw bytes of the terminal.

use std::ops::RangeInclusive;

use cloneyard_api::{Method, NoError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The version of this protocol, which `hello` gives, so a daemon can tell a holder that an older one started.
pub const VERSION: u32 = 1;

/// The versions a client of this protocol talks to; a change of the protocol keeps the version before it here for a release, so a daemon after an upgrade still reaches the holders that the one before started.
pub const SUPPORTED: RangeInclusive<u32> = 1..=VERSION;

/// The size of a terminal, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl From<Size> for pty_process::Size {
    fn from(size: Size) -> Self {
        Self::new(size.rows, size.cols)
    }
}

pub struct Hello;

impl Method for Hello {
    const NAME: &'static str = "hello";
    type Params = ();
    type Result = HelloResult;
    type Error = NoError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloResult {
    pub protocol: u32,
}

/// Types `text` into the terminal as a bracketed paste and presses Enter.
pub struct Paste;

impl Method for Paste {
    const NAME: &'static str = "paste";
    type Params = PasteParams;
    type Result = ();
    type Error = NoError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PasteParams {
    pub text: String,
}

/// Gives the terminal a new size.
pub struct Resize;

impl Method for Resize {
    const NAME: &'static str = "resize";
    type Params = Size;
    type Result = ();
    type Error = NoError;
}

/// Gives the terminal the size of the client's, and from the response on the connection carries the terminal's bytes both ways.
pub struct Attach;

impl Method for Attach {
    const NAME: &'static str = "attach";
    type Params = Size;
    type Result = ();
    type Error = NoError;
}
