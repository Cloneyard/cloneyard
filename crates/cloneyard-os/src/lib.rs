//! What more than one of Cloneyard's crates needs of processes and files.

use std::ffi::OsStr;
use std::process::Command;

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
