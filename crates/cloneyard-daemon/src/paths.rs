use std::env;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_api::clone::Handle;
use ulid::Ulid;

/// `$XDG_CONFIG_HOME/cloneyard/node.toml`, or `~/.config/cloneyard/node.toml`.
///
/// # Errors
///
/// When neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn config_file() -> anyhow::Result<PathBuf> {
    let config_home = xdg_dir("XDG_CONFIG_HOME")
        .or_else(|| env::home_dir().map(|home| home.join(".config")))
        .context("neither XDG_CONFIG_HOME nor HOME is set")?;
    Ok(config_home.join("cloneyard").join("node.toml"))
}

// The XDG spec says to ignore a relative path in these variables.
fn xdg_dir(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// `$XDG_DATA_HOME/cloneyard`, or `~/.local/share/cloneyard`, which holds the node's database.
///
/// # Errors
///
/// When neither `XDG_DATA_HOME` nor `HOME` is set.
pub fn data_dir() -> anyhow::Result<PathBuf> {
    let data_home = xdg_dir("XDG_DATA_HOME")
        .or_else(|| env::home_dir().map(|home| home.join(".local").join("share")))
        .context("neither XDG_DATA_HOME nor HOME is set")?;
    Ok(data_home.join("cloneyard"))
}

/// `$XDG_RUNTIME_DIR/cloneyard`, which holds the socket and the lock.
///
/// # Errors
///
/// When `XDG_RUNTIME_DIR` is unset or relative.
pub fn runtime_dir() -> anyhow::Result<PathBuf> {
    let runtime = xdg_dir("XDG_RUNTIME_DIR")
        .context("XDG_RUNTIME_DIR is not an absolute path, and the daemon socket lives there")?;
    Ok(runtime.join("cloneyard"))
}

#[must_use]
pub fn socket(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("daemon.sock")
}

/// The directories of the clones, each named by its clone's id.
pub(crate) fn clones(data_dir: &Path) -> PathBuf {
    data_dir.join("clones")
}

/// The directory of the clone with `id`, with its checkout and its spool.
pub(crate) fn clone(data_dir: &Path, id: Ulid) -> PathBuf {
    clones(data_dir).join(id.to_string())
}

/// Where the turns that Cloneyard runs itself run; they have no tools, so they leave nothing there.
pub(crate) fn turns(data_dir: &Path) -> PathBuf {
    data_dir.join("turns")
}

/// The briefing of the clone with `id`, which the daemon writes at each of its starts: in the data dir, as the clone can write its own directory and a logout clears the runtime dir under an interactive clone.
pub(crate) fn briefing(data_dir: &Path, id: Ulid) -> PathBuf {
    data_dir.join("briefings").join(format!("{id}.md"))
}

/// The last scan of the repo with `id`, as text, which the daemon writes at each start of a clone of the repo: in a directory of its own, as a clone that is shown the file alone would lose it at the next write.
pub(crate) fn scan(data_dir: &Path, id: Ulid) -> PathBuf {
    scan_dir(data_dir, id).join("scan.txt")
}

pub(crate) fn scan_dir(data_dir: &Path, id: Ulid) -> PathBuf {
    data_dir
        .join("briefings")
        .join("scans")
        .join(id.to_string())
}

/// The decisions that hold in the project with `id`, one JSON object a line, which the daemon writes at each start of a clone of the project: in a directory of its own, as the scan.
pub(crate) fn decisions(data_dir: &Path, id: Ulid) -> PathBuf {
    decisions_dir(data_dir, id).join("decisions.jsonl")
}

pub(crate) fn decisions_dir(data_dir: &Path, id: Ulid) -> PathBuf {
    data_dir
        .join("briefings")
        .join("decisions")
        .join(id.to_string())
}

/// Where each running `cy` command keeps its working files, in a directory of its own.
pub(crate) fn work(data_dir: &Path) -> PathBuf {
    data_dir.join("work")
}

/// The directory first on the `PATH` of every clone, which holds `cy` alone.
pub(crate) fn bin(data_dir: &Path) -> PathBuf {
    data_dir.join("bin")
}

/// Where the holders of interactive clones listen, a directory the clones can't write.
pub(crate) fn holders(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("holders")
}

/// The files of the holder of the clone with `handle`, named by the handle, as a ULID would make the path too long for a socket under a deep runtime dir.
pub(crate) fn holder(runtime_dir: &Path, handle: Handle) -> Holder {
    let file = |extension: &str| holders(runtime_dir).join(format!("{handle}.{extension}"));
    Holder {
        socket: file("sock"),
        log: file("log"),
        exit: file("exit"),
        token: file("token"),
    }
}

/// Where a holder listens and what it leaves for the daemon.
pub(crate) struct Holder {
    pub(crate) socket: PathBuf,
    /// Its stderr.
    pub(crate) log: PathBuf,
    /// The exit code of its program, once that has ended.
    pub(crate) exit: PathBuf,
    /// The telemetry token of its clone, while a daemon hasn't recorded its end.
    pub(crate) token: PathBuf,
}

pub(crate) fn lock(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("daemon.lock")
}

pub(crate) fn data_lock(data_dir: &Path) -> PathBuf {
    data_dir.join("cloneyard.lock")
}

pub(crate) fn database(data_dir: &Path) -> PathBuf {
    data_dir.join("cloneyard.db")
}
