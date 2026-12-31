//! What more than one of Cloneyard's crates needs of processes and files.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::AsFd;
use std::process::Command;

use rustix::fs::{Mode, OFlags, openat};
use rustix::io::Errno;
use rustix::path::Arg;
use rustix::process::Pid;

/// Why `read_regular` doesn't give what a file holds.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Open(Errno),
    #[error("not a regular file")]
    NotRegular,
    #[error("too large")]
    TooLarge,
    #[error(transparent)]
    Read(#[from] io::Error),
}

/// What the regular file `name` in `dir` holds, up to `limit` bytes; a clone can put anything there and change it at any time, so the checks are on the descriptor that is read, opened without following a link or waiting for a FIFO's writer.
///
/// # Errors
///
/// When the file can't be opened, which for a link is `Errno::LOOP`, or read, isn't a regular one, or holds more than `limit` bytes.
pub fn read_regular(dir: impl AsFd, name: impl Arg, limit: u64) -> Result<Vec<u8>, ReadError> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(openat(dir, name, flags, Mode::empty()).map_err(ReadError::Open)?);
    if !file.metadata()?.is_file() {
        return Err(ReadError::NotRegular);
    }
    let mut file = file.take(limit + 1);
    let mut held = Vec::new();
    file.read_to_end(&mut held)?;
    if file.limit() == 0 {
        return Err(ReadError::TooLarge);
    }
    Ok(held)
}

/// The pid `raw`, as `std` and `tokio` give it, for `rustix`, or `None` when no process can have it.
#[must_use]
pub fn pid(raw: u32) -> Option<Pid> {
    i32::try_from(raw).ok().and_then(Pid::from_raw)
}

/// Ends `outer` with `-- <program> <args>`, with the arguments of `inner`, and gives it the environment and directory of `inner`.
pub fn wrap(outer: &mut Command, program: impl AsRef<OsStr>, inner: &Command) {
    outer.arg("--").arg(program).args(inner.get_args());
    for (name, value) in inner.get_envs() {
        match value {
            Some(value) => outer.env(name, value),
            None => outer.env_remove(name),
        };
    }
    if let Some(dir) = inner.get_current_dir() {
        outer.current_dir(dir);
    }
}
