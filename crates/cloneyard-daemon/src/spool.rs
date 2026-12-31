//! A clone's spool: the directory in the clone's own one that its hooks write their events into, the clone the decisions it proposes, and the holder of an interactive clone its terminal states, a file each, which the daemon reads in name order.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File};
use std::future::Future;
use std::io::{self, Read as _, Write as _};
use std::mem::{self, MaybeUninit};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail};
use cloneyard_api::clone::State;
use cloneyard_holder::Report;
use cloneyard_provider_claude::hook::{self, Hook, Target};
use cloneyard_store::{NewHookEvent, Store};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, renameat, unlinkat};
use rustix::io::Errno;
use tokio::io::unix::AsyncFd;
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinSet};
use ulid::Ulid;

use crate::node::Node;
use crate::{decision, paths};

/// The variable that tells `cy hook` the spool of its clone.
pub const VARIABLE: &str = "CLONEYARD_SPOOL";

/// The event of a file that holds a state the terminal of an interactive clone reported, rather than a hook's JSON.
pub const TERMINAL_STATE: &str = "TerminalState";

/// Writes `payload`, the JSON that hook `event` got, into the spool at `dir`, as a file whose name holds the time, the pid and the event, so it sorts after the files of earlier events.
///
/// # Errors
///
/// When `event` isn't a word of letters and digits, `dir` is a link, or the file can't be written.
pub fn write(dir: &Path, event: &str, payload: &[u8]) -> anyhow::Result<PathBuf> {
    if event.is_empty() || !event.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        bail!("invalid hook name {event:?}");
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let name = format!("{nanos:020}-{}-{event}", process::id());
    // The daemon takes only `*.json`, so it never reads a file that is still being written.
    let temporary = format!(".{name}.tmp");
    let name = format!("{name}.json");
    let path = dir.join(&name);
    let shown = dir.join(&temporary);
    let shown = shown.display();
    let spool = open_dir(dir).with_context(|| format!("cannot open {}", dir.display()))?;
    let written = write_new(&spool, &temporary, payload)
        .with_context(|| format!("cannot create {shown}"))
        .and_then(|()| {
            renameat(&spool, &temporary, &spool, &name)
                .with_context(|| format!("cannot rename {shown} to {}", path.display()))
        });
    if written.is_err() {
        let _ = unlinkat(&spool, &temporary, AtFlags::empty());
    }
    written.map(|()| path)
}

fn write_new(dir: &OwnedFd, name: &str, payload: &[u8]) -> io::Result<()> {
    let file = openat(
        dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    File::from(file).write_all(payload)
}

/// The spool `dir` itself, as the clone can put a link in its place at any time.
fn open_dir(dir: &Path) -> rustix::io::Result<OwnedFd> {
    rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// The largest file a pass reads, so a clone can't make the daemon read a huge one.
const LIMIT: u64 = 16 * 1024 * 1024;

/// The most hook events a pass records in one transaction, which the other users of the database wait for.
const GROUP: usize = 100;

/// How many bytes of files end a group early, so a clone can't make the daemon hold a hundred of the largest ones.
const GROUP_SIZE: usize = 16 * 1024 * 1024;

/// The spool in a clone's directory.
pub(crate) fn dir(clone_dir: &Path) -> PathBuf {
    clone_dir.join("spool")
}

/// The spools of the running clones, which inotify reports new files in.
pub(crate) struct Spools {
    inotify: AsyncFd<OwnedFd>,
    watched: Mutex<HashMap<i32, (Ulid, PathBuf)>>,
    passing: Mutex<HashMap<Ulid, Arc<Passing>>>,
    passed: Notify,
}

/// What keeps the passes over the spool of one clone apart.
#[derive(Default)]
struct Passing {
    /// Held during a pass, so no two passes take the same file.
    alone: tokio::sync::Mutex<()>,
    /// Whether a pass that `follow` started has yet to list the spool, so it takes a file that is new now too.
    due: AtomicBool,
}

impl Spools {
    /// Spools with no watches yet; call it inside a tokio runtime.
    #[expect(
        deprecated,
        reason = "AsyncFd::new is sound for an OwnedFd, which keeps its descriptor open until it drops, and its replacement is unsafe"
    )]
    pub(crate) fn new() -> anyhow::Result<Self> {
        let inotify = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
            .context("cannot start inotify")?;
        Ok(Self {
            inotify: AsyncFd::new(inotify).context("cannot poll inotify")?,
            watched: Mutex::default(),
            passing: Mutex::default(),
            passed: Notify::new(),
        })
    }

    /// Waits for a pass over a watched spool, unless one has ended since the last wait; for one task alone.
    pub(crate) async fn passed(&self) {
        self.passed.notified().await;
    }

    /// Creates the spool of clone `clone` in its directory `clone_dir`, mode 0700, unless an earlier process of the clone left it there, and watches it.
    pub(crate) fn watch(&self, clone: Ulid, clone_dir: &Path) -> anyhow::Result<PathBuf> {
        let spool = dir(clone_dir);
        match DirBuilder::new().mode(0o700).create(&spool) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // The clone can write its own directory, so the name may no longer be the spool.
                let kept = fs::symlink_metadata(&spool)
                    .with_context(|| format!("cannot read {}", spool.display()))?;
                if !kept.is_dir() {
                    bail!("invalid {}: not a directory", spool.display());
                }
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot create {}", spool.display()));
            }
        }
        let watch = inotify::add_watch(self.inotify.get_ref(), &spool, WatchFlags::MOVED_TO)
            .with_context(|| format!("cannot watch {}", spool.display()))?;
        self.lock().insert(watch, (clone, spool.clone()));
        Ok(spool)
    }

    /// Stops watching the spool of clone `clone` after a last pass over it.
    pub(crate) async fn unwatch(&self, store: &Store, clone: Ulid) {
        let found = {
            let mut watched = self.lock();
            let watch = watched
                .iter()
                .find(|(_, (watched, _))| *watched == clone)
                .map(|(watch, _)| *watch);
            watch.and_then(|watch| watched.remove(&watch).map(|(_, spool)| (watch, spool)))
        };
        let Some((watch, spool)) = found else {
            return;
        };
        if let Err(error) = inotify::remove_watch(self.inotify.get_ref(), watch) {
            tracing::debug!(%clone, %error, "cannot remove the watch of a spool");
        }
        self.take(store, clone, &spool).await;
    }

    /// Takes what the spool of clone `clone`, which has ended, still holds in its directory `clone_dir`, and stops watching it.
    pub(crate) async fn take_rest(&self, store: &Store, clone: Ulid, clone_dir: &Path) {
        self.unwatch(store, clone).await;
        self.take(store, clone, &dir(clone_dir)).await;
    }

    /// Takes what the watched spool of clone `clone` holds now.
    pub(crate) async fn pass_watched(&self, store: &Store, clone: Ulid) {
        let spool = self
            .lock()
            .values()
            .find(|(watched, _)| *watched == clone)
            .map(|(_, spool)| spool.clone());
        if let Some(spool) = spool {
            self.take(store, clone, &spool).await;
        }
    }

    /// Takes what `spool` of clone `clone` holds, after the pass over it that runs, if one does.
    async fn take(&self, store: &Store, clone: Ulid, spool: &Path) {
        let passing = self.passing(clone);
        let _alone = passing.alone.lock().await;
        pass(store, clone, spool).await;
        self.passed.notify_one();
    }

    fn passing(&self, clone: Ulid) -> Arc<Passing> {
        let mut all = self.passing.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, passing| Arc::strong_count(passing) > 1);
        Arc::clone(all.entry(clone).or_default())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<i32, (Ulid, PathBuf)>> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Takes the events of a watched spool each time inotify reports a new file in it, each clone's in a task of its own, until `stopped` completes and the passes that run have ended.
pub(crate) async fn follow(node: Arc<Node>, stopped: impl Future<Output = ()>) {
    let spools = &node.spools;
    let mut stopped = pin!(stopped);
    let mut buffer = [MaybeUninit::uninit(); 4096];
    let mut passes = JoinSet::new();
    loop {
        let mut ready = tokio::select! {
            () = &mut stopped => break,
            Some(ended) = passes.join_next(), if !passes.is_empty() => {
                log_failure(ended);
                continue;
            }
            ready = spools.inotify.readable() => match ready {
                Ok(ready) => ready,
                Err(error) => {
                    tracing::error!(%error, "cannot poll inotify, so hook events wait for the next start");
                    break;
                }
            },
        };
        let mut changed: Vec<(Ulid, PathBuf)> = Vec::new();
        let mut reader = inotify::Reader::new(spools.inotify.get_ref(), &mut buffer);
        loop {
            match reader.next() {
                Ok(event) if event.events().contains(ReadFlags::QUEUE_OVERFLOW) => {
                    changed.extend(spools.lock().values().cloned());
                }
                Ok(event) => {
                    changed.extend(spools.lock().get(&event.wd()).cloned());
                }
                Err(Errno::WOULDBLOCK) => {
                    ready.clear_ready();
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot read inotify");
                    ready.clear_ready();
                    break;
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        for (clone, spool) in changed {
            let passing = spools.passing(clone);
            if passing.due.swap(true, Ordering::AcqRel) {
                continue;
            }
            let node = Arc::clone(&node);
            passes.spawn(async move {
                let _alone = passing.alone.lock().await;
                passing.due.store(false, Ordering::Release);
                pass(&node.store, clone, &spool).await;
                node.spools.passed.notify_one();
            });
        }
    }
    while let Some(ended) = passes.join_next().await {
        log_failure(ended);
    }
}

fn log_failure(ended: Result<(), JoinError>) {
    if let Err(error) = ended {
        tracing::error!(%error, "a pass over a spool failed");
    }
}

/// Takes the events that the spools of all clones in `data_dir` hold, as the daemon does at start.
pub(crate) async fn pass_all(store: &Store, data_dir: &Path) {
    let clones = paths::clones(data_dir);
    let entries = match fs::read_dir(&clones) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(dir = %clones.display(), %error, "cannot list the clones");
            return;
        }
    };
    let mut spools: Vec<(Ulid, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let clone = Ulid::from_string(entry.file_name().to_str()?).ok()?;
            Some((clone, dir(&entry.path())))
        })
        .collect();
    spools.sort_unstable();
    for (clone, spool) in spools {
        pass(store, clone, &spool).await;
    }
}

/// Takes the events in clone `clone`'s `spool` in name order, deleting each file after its commit; files the database can't take stay, with the ones after them.
async fn pass(store: &Store, clone: Ulid, spool: &Path) {
    let (dir, names) = match pending(spool) {
        Ok(pending) => pending,
        Err(Errno::NOENT) => return,
        Err(error) => {
            tracing::warn!(%clone, spool = %spool.display(), %error, "cannot list a spool");
            return;
        }
    };
    let mut pass = Pass {
        store,
        clone,
        spool,
        dir,
        group: Vec::new(),
        size: 0,
    };
    if let Err(error) = pass.take_all(names).await {
        tracing::error!(%clone, spool = %spool.display(), error = format!("{error:#}"), "cannot record the events of a spool");
    }
}

/// A pass over the spool of clone `clone`.
struct Pass<'a> {
    store: &'a Store,
    clone: Ulid,
    spool: &'a Path,
    dir: OwnedFd,
    /// The hook events it has read but not recorded yet, whose files are still there.
    group: Vec<NewHookEvent>,
    /// How many bytes the files of the group hold.
    size: usize,
}

impl Pass<'_> {
    async fn take_all(&mut self, names: Vec<String>) -> anyhow::Result<()> {
        for name in names {
            self.take(&name).await?;
        }
        self.record().await
    }

    /// Takes the file `name`: a hook event joins the group, and anything else is recorded alone, after the group.
    async fn take(&mut self, name: &str) -> anyhow::Result<()> {
        let Some((at, event)) = parse_name(name) else {
            self.delete(name, Some("invalid name"));
            return Ok(());
        };
        let payload = match read(&self.dir, name) {
            Ok(payload) => payload,
            Err(error) => {
                self.delete(name, Some(&format!("cannot read it: {error}")));
                return Ok(());
            }
        };
        let dropped = if event == TERMINAL_STATE {
            self.record().await?;
            terminal_state(self.store, self.clone, &payload).await?
        } else if event == decision::EVENT {
            self.record().await?;
            decision::take(self.store, self.clone, name, at, &payload).await?
        } else {
            match hook_event(self.clone, name, at, event, &payload) {
                Ok(event) => {
                    self.group.push(event);
                    self.size += payload.len();
                    if self.group.len() >= GROUP || self.size >= GROUP_SIZE {
                        self.record().await?;
                    }
                    return Ok(());
                }
                Err(invalid) => Some(invalid.to_string()),
            }
        };
        self.delete(name, dropped.as_deref());
        Ok(())
    }

    /// Records the group in one transaction and then deletes its files.
    async fn record(&mut self) -> anyhow::Result<()> {
        self.size = 0;
        let group = mem::take(&mut self.group);
        if group.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = group.iter().map(|event| event.file.clone()).collect();
        let added = self.store.add_hook_events(group).await?;
        for (name, added) in names.iter().zip(added) {
            let refused = added.err().map(|refused| refused.to_string());
            self.delete(name, refused.as_deref());
        }
        Ok(())
    }

    /// Deletes the file `name`, which is recorded, or dropped for a reason.
    fn delete(&self, name: &str, dropped: Option<&str>) {
        let path = self.spool.join(name);
        if let Some(reason) = dropped {
            tracing::warn!(clone = %self.clone, file = ?path, reason, "dropped a file of the spool");
        }
        if let Err(error) = unlinkat(&self.dir, name, AtFlags::empty()) {
            tracing::warn!(clone = %self.clone, file = ?path, %error, "cannot delete a file of the spool");
        }
    }
}

/// The names of the `*.json` files in `spool`, in order, and the directory itself, opened once for the whole pass.
fn pending(spool: &Path) -> rustix::io::Result<(OwnedFd, Vec<String>)> {
    let dir = open_dir(spool)?;
    let mut names = Vec::new();
    for entry in Dir::read_from(&dir)? {
        let entry = entry?;
        if let Ok(name) = entry.file_name().to_str()
            && Path::new(name).extension() == Some(OsStr::new("json"))
            && !name.starts_with('.')
            // A pass can't delete a directory, so it would come back at every one.
            && entry.file_type() != FileType::Directory
        {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok((dir, names))
}

/// The hook event in the file `name` of clone `clone`'s spool, which ran at `at` and holds `payload`.
fn hook_event(
    clone: Ulid,
    name: &str,
    at: i64,
    event: &str,
    payload: &[u8],
) -> Result<NewHookEvent, hook::Invalid> {
    let Hook {
        session_id,
        tool,
        tool_use_id,
        target,
        state,
        hands_off,
        payload,
    } = hook::parse(event, payload)?;
    let (command, path) = match target {
        Some(Target::Command(command)) => (Some(command), None),
        Some(Target::Path(path)) => (None, Some(path)),
        None => (None, None),
    };
    Ok(NewHookEvent {
        clone_id: clone,
        session: session_id,
        hook: event.to_owned(),
        tool,
        tool_use_id,
        command,
        path,
        at,
        file: name.to_owned(),
        payload,
        state: state.map(|state| match state {
            hook::State::Working => State::Working,
            hook::State::Blocked => State::Blocked,
            hook::State::Idle => State::Idle,
        }),
        hands_off,
    })
}

/// What the regular file `name` in `dir` holds; the clone can put anything there and change it at any time, so the checks are on the descriptor that is read, opened without following a link or waiting for a FIFO's writer.
fn read(dir: &OwnedFd, name: &str) -> anyhow::Result<Vec<u8>> {
    let file = File::from(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        bail!("not a regular file");
    }
    let mut file = file.take(LIMIT + 1);
    let mut payload = Vec::new();
    file.read_to_end(&mut payload)?;
    if file.limit() == 0 {
        bail!("more than the {LIMIT} bytes a hook event may have");
    }
    Ok(payload)
}

/// Gives the clone the state in an OSC 7501 report of its terminal; `clear` and a state Cloneyard doesn't know change nothing.
async fn terminal_state(
    store: &Store,
    clone: Ulid,
    payload: &[u8],
) -> anyhow::Result<Option<String>> {
    let report: Report = match serde_json::from_slice(payload) {
        Ok(report) => report,
        Err(error) => return Ok(Some(format!("invalid terminal state: {error}"))),
    };
    let state = match report.state() {
        Some("working") => State::Working,
        Some("blocked") => State::Blocked,
        Some("idle" | "done") => State::Idle,
        _ => return Ok(None),
    };
    let set = store.set_terminal_state(clone, state).await?;
    Ok(set.err().map(|refused| refused.to_string()))
}

/// The time in milliseconds and the event in a name that `write` gave.
fn parse_name(name: &str) -> Option<(i64, &str)> {
    let mut parts = name.strip_suffix(".json")?.splitn(3, '-');
    let (nanos, pid, event) = (parts.next()?, parts.next()?, parts.next()?);
    if nanos.len() != 20 || pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let millis = nanos.parse::<u128>().ok()? / 1_000_000;
    Some((i64::try_from(millis).ok()?, event))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use cloneyard_api::account::Provider;
    use cloneyard_api::clone::{Clone, Mode, State};
    use cloneyard_api::decision::Status;
    use cloneyard_store::NewClone;
    use rustix::fs::{CWD, mkfifoat};
    use serde_json::json;
    use tempfile::TempDir;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;
    use ulid::Ulid;

    use super::{
        GROUP, GROUP_SIZE, LIMIT, TERMINAL_STATE, dir, follow, pass, pending, read, write,
    };
    use crate::node::Node;
    use crate::paths;
    use crate::router::tests::{new_repo, open_node};

    /// A working clone whose directory is `clones/<id>` in the node's data dir, on session `session`.
    pub(crate) async fn add_clone(node: &Node, data_dir: &Path, session: &str) -> (Clone, PathBuf) {
        add_clone_in(node, data_dir, session, Mode::Headless).await
    }

    pub(crate) async fn add_clone_in(
        node: &Node,
        data_dir: &Path,
        session: &str,
        mode: Mode,
    ) -> (Clone, PathBuf) {
        let projects = node.store.projects(node.id).await.unwrap();
        let project = match projects.into_iter().next() {
            Some(project) => project,
            None => node
                .store
                .add_project(node.id, "app", Some(new_repo("app", "/code/app")))
                .await
                .unwrap()
                .unwrap(),
        };
        let accounts = node.store.accounts(node.id).await.unwrap();
        let account = match accounts.into_iter().next() {
            Some(account) => account,
            None => node
                .store
                .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
                .await
                .unwrap()
                .unwrap(),
        };
        let id = Ulid::generate();
        let clone_dir = data_dir.join("clones").join(id.to_string());
        fs::create_dir_all(&clone_dir).unwrap();
        let clone = node
            .store
            .add_clone(
                node.id,
                NewClone {
                    id,
                    project_id: project.id,
                    repo_id: project.repos[0].id,
                    account_id: account.id,
                    mode,
                    checkout: clone_dir.join("checkout").to_str().unwrap().to_owned(),
                    session: session.to_owned(),
                    unsandboxed: false,
                    handoff: None,
                },
                |handle| format!("branch-{handle}"),
            )
            .await
            .unwrap();
        (clone, clone_dir)
    }

    fn spool(clone_dir: &Path) -> PathBuf {
        let spool = dir(clone_dir);
        fs::create_dir_all(&spool).unwrap();
        spool
    }

    fn payload(session: &str) -> Vec<u8> {
        json!({"session_id": session, "tool_name": "Bash"})
            .to_string()
            .into_bytes()
    }

    fn fifo(path: &Path) {
        mkfifoat(CWD, path, rustix::fs::Mode::RWXU).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    async fn hooks(node: &Node, clone: &Clone) -> Vec<String> {
        node.store
            .hook_events(clone.id, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|event| event.hook)
            .collect()
    }

    /// Writes `count` hook events into `spool` and gives the names of their files in order.
    fn backlog(spool: &Path, session: &str, count: usize) -> Vec<String> {
        let names: Vec<String> = (0..count)
            .map(|at| format!("{at:020}-1-PreToolUse.json"))
            .collect();
        for name in &names {
            fs::write(spool.join(name), payload(session)).unwrap();
        }
        names
    }

    fn database(dir: &TempDir) -> rusqlite::Connection {
        rusqlite::Connection::open(paths::database(dir.path())).unwrap()
    }

    /// Makes the database fail to take the hook event of `file`, until the trigger `broken` is dropped.
    fn break_at(dir: &TempDir, file: &str) {
        database(dir)
            .execute_batch(&format!(
                "CREATE TRIGGER broken BEFORE INSERT ON hook_event WHEN NEW.file = '{file}' \
                 BEGIN SELECT RAISE(ABORT, 'broken'); END"
            ))
            .unwrap();
    }

    /// The files of the hook events, in the order they were recorded.
    fn recorded(dir: &TempDir) -> Vec<String> {
        database(dir)
            .prepare("SELECT file FROM hook_event ORDER BY seq")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[tokio::test]
    async fn a_pass_takes_the_files_in_name_order_and_deletes_each() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = spool(&clone_dir);
        for event in ["UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"] {
            write(&spool, event, &payload("s1")).unwrap();
        }

        pass(&node.store, clone.id, &spool).await;

        let events = node.store.hook_events(clone.id, 100).await.unwrap();
        let taken: Vec<(&str, Option<&str>)> = events
            .iter()
            .map(|event| (event.hook.as_str(), event.tool.as_deref()))
            .collect();
        assert_eq!(
            taken,
            [
                ("UserPromptSubmit", Some("Bash")),
                ("PreToolUse", Some("Bash")),
                ("PostToolUse", Some("Bash")),
                ("Stop", Some("Bash")),
            ]
        );
        assert!(events.windows(2).all(|pair| pair[0].at <= pair[1].at));
        assert_eq!(names(&spool), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_group_that_fails_leaves_its_files_to_the_next_pass_which_keeps_the_order() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = spool(&clone_dir);
        let files = backlog(&spool, "s1", 2 * GROUP + 5);
        break_at(&dir, &files[GROUP + 5]);

        pass(&node.store, clone.id, &spool).await;
        let first = (recorded(&dir), names(&spool));
        database(&dir).execute_batch("DROP TRIGGER broken").unwrap();
        pass(&node.store, clone.id, &spool).await;

        assert_eq!(first, (files[..GROUP].to_vec(), files[GROUP..].to_vec()));
        assert_eq!(recorded(&dir), files);
        assert_eq!(names(&spool), Vec::<String>::new());
    }

    #[tokio::test]
    async fn large_files_end_a_group_early() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = spool(&clone_dir);
        let files = backlog(&spool, "s1", 3);
        let large = json!({"session_id": "s1", "tool_name": "Read", "tool_response": "a".repeat(GROUP_SIZE / 2)});
        for file in &files[..2] {
            fs::write(spool.join(file), large.to_string()).unwrap();
        }
        break_at(&dir, &files[2]);

        pass(&node.store, clone.id, &spool).await;

        assert_eq!(recorded(&dir), files[..2]);
        assert_eq!(names(&spool), files[2..]);
    }

    #[tokio::test]
    async fn a_terminal_state_waits_until_the_hook_events_before_it_are_recorded() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone_in(&node, dir.path(), "s1", Mode::Interactive).await;
        let spool = spool(&clone_dir);
        let mut files = backlog(&spool, "s1", 1);
        files.push("00000000000000000001-1-TerminalState.json".to_owned());
        fs::write(spool.join(&files[1]), r#"{"state":"idle"}"#).unwrap();
        break_at(&dir, &files[0]);

        pass(&node.store, clone.id, &spool).await;

        let shown = node.store.clone_by_handle(node.id, clone.handle).await;
        assert_eq!(shown.unwrap().unwrap().state, State::Working);
        assert_eq!(names(&spool), files);
    }

    #[tokio::test]
    async fn a_pass_drops_a_broken_an_oversized_and_a_foreign_file_and_leaves_a_temp_file() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        add_clone(&node, dir.path(), "other").await;
        let spool = spool(&clone_dir);
        fs::write(
            spool.join(".00000000000000000001-1-Stop.tmp"),
            payload("s1"),
        )
        .unwrap();
        fs::write(spool.join("stop.json"), payload("s1")).unwrap();
        fs::write(spool.join("00000000000000000002-1-Stop.json"), "not json").unwrap();
        File::create(spool.join("00000000000000000003-1-Stop.json"))
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        fs::write(
            spool.join("00000000000000000004-1-Stop.json"),
            payload("other"),
        )
        .unwrap();
        fs::write(
            spool.join("00000000000000000005-1-Wait.json"),
            payload("s1"),
        )
        .unwrap();
        fs::write(
            spool.join("00000000000000000006-1-Stop.json"),
            payload("s1"),
        )
        .unwrap();

        pass(&node.store, clone.id, &spool).await;

        assert_eq!(hooks(&node, &clone).await, ["Stop"]);
        assert_eq!(names(&spool), [".00000000000000000001-1-Stop.tmp"]);
    }

    #[test]
    fn read_takes_a_file_up_to_the_limit_and_refuses_a_fifo_a_link_a_directory_and_a_larger_one() {
        let dir = TempDir::new().unwrap();
        let path = |name: &str| dir.path().join(name);
        for (name, size) in [("full", LIMIT), ("larger", LIMIT + 1)] {
            File::create(path(name)).unwrap().set_len(size).unwrap();
        }
        fifo(&path("fifo"));
        symlink(path("full"), path("link")).unwrap();
        fs::create_dir(path("directory")).unwrap();

        let opened = File::open(dir.path()).unwrap().into();
        let full = read(&opened, "full").unwrap();
        let refused = ["fifo", "link", "directory", "larger"]
            .map(|name| read(&opened, name).unwrap_err().to_string());

        assert_eq!(u64::try_from(full.len()).unwrap(), LIMIT);
        assert_eq!(
            refused,
            [
                "not a regular file",
                "Too many levels of symbolic links (os error 40)",
                "not a regular file",
                "more than the 16777216 bytes a hook event may have",
            ]
        );
    }

    #[tokio::test]
    async fn a_pass_drops_a_fifo_and_a_link_leaves_a_directory_for_good_and_takes_the_file_after_them()
     {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = spool(&clone_dir);
        let elsewhere = dir.path().join("elsewhere.json");
        fs::write(&elsewhere, payload("s1")).unwrap();
        fifo(&spool.join("00000000000000000001-1-Stop.json"));
        symlink(
            &elsewhere,
            spool.join("00000000000000000002-1-PreCompact.json"),
        )
        .unwrap();
        fs::create_dir(spool.join("00000000000000000003-1-Stop.json")).unwrap();
        fs::write(
            spool.join("00000000000000000004-1-SessionEnd.json"),
            payload("s1"),
        )
        .unwrap();

        pass(&node.store, clone.id, &spool).await;

        assert_eq!(hooks(&node, &clone).await, ["SessionEnd"]);
        assert_eq!(names(&spool), ["00000000000000000003-1-Stop.json"]);
        assert_eq!(pending(&spool).unwrap().1, Vec::<String>::new());
        assert!(elsewhere.exists());
    }

    #[tokio::test]
    async fn a_pass_neither_takes_nor_deletes_the_files_behind_a_link_in_place_of_the_spool() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let elsewhere = TempDir::new().unwrap();
        let files = ["00000000000000000001-1-Stop.json", "package.json"];
        for file in files {
            fs::write(elsewhere.path().join(file), payload("s1")).unwrap();
        }
        let spool = super::dir(&clone_dir);
        symlink(elsewhere.path(), &spool).unwrap();

        pass(&node.store, clone.id, &spool).await;

        assert_eq!(hooks(&node, &clone).await, Vec::<String>::new());
        assert_eq!(names(elsewhere.path()), files);
    }

    #[test]
    fn write_puts_nothing_behind_a_link_in_place_of_the_spool() {
        let dir = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        let spool = super::dir(dir.path());
        symlink(elsewhere.path(), &spool).unwrap();

        let error = write(&spool, TERMINAL_STATE, b"{}").unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "cannot open {}: Not a directory (os error 20)",
                spool.display()
            )
        );
        assert_eq!(names(elsewhere.path()), Vec::<String>::new());
    }

    /// Follows the watched spools of `node` in a task, which ends once the sender sends.
    fn follow_until_stopped(node: &Arc<Node>) -> (oneshot::Sender<()>, JoinHandle<()>) {
        let (stop, stopped) = oneshot::channel();
        let following = tokio::spawn(follow(Arc::clone(node), async {
            let _ = stopped.await;
        }));
        (stop, following)
    }

    /// Waits for `spool` to have no file, for up to 10 s.
    async fn wait_for_empty(spool: &Path) {
        for _ in 0..1000 {
            if names(spool).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} still holds {:?}", spool.display(), names(spool));
    }

    #[tokio::test]
    async fn the_files_written_into_a_watched_spool_are_taken_in_order_while_the_node_follows_it() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = node.spools.watch(clone.id, &clone_dir).unwrap();
        let (stop, following) = follow_until_stopped(&node);

        let mut files = Vec::new();
        for _ in 0..200 {
            let path = write(&spool, "PreToolUse", &payload("s1")).unwrap();
            files.push(path.file_name().unwrap().to_str().unwrap().to_owned());
            tokio::task::yield_now().await;
        }

        wait_for_empty(&spool).await;
        stop.send(()).unwrap();
        following.await.unwrap();
        assert_eq!(recorded(&dir), files);
    }

    #[tokio::test]
    async fn an_event_is_recorded_while_a_pass_over_the_spool_of_another_clone_runs() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (busy, busy_dir) = add_clone(&node, dir.path(), "s1").await;
        let (other, other_dir) = add_clone(&node, dir.path(), "s2").await;
        let busy_spool = node.spools.watch(busy.id, &busy_dir).unwrap();
        let other_spool = node.spools.watch(other.id, &other_dir).unwrap();
        let (stop, following) = follow_until_stopped(&node);
        let passing = node.spools.passing(busy.id);
        let running = passing.alone.lock().await;

        write(&busy_spool, "PreToolUse", &payload("s1")).unwrap();
        while !passing.due.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        write(&other_spool, "Stop", &payload("s2")).unwrap();
        wait_for_empty(&other_spool).await;
        let while_running = (hooks(&node, &busy).await, hooks(&node, &other).await);
        drop(running);
        wait_for_empty(&busy_spool).await;
        stop.send(()).unwrap();
        following.await.unwrap();

        assert_eq!(while_running, (Vec::new(), vec!["Stop".to_owned()]));
        assert_eq!(hooks(&node, &busy).await, ["PreToolUse"]);
    }

    #[tokio::test]
    async fn watch_takes_a_spool_that_is_there_and_refuses_a_link_in_its_place() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = spool(&clone_dir);
        let kept = node.spools.watch(clone.id, &clone_dir).unwrap();
        node.spools.unwatch(&node.store, clone.id).await;
        fs::remove_dir(&spool).unwrap();
        symlink(dir.path(), &spool).unwrap();

        let error = node.spools.watch(clone.id, &clone_dir).unwrap_err();

        assert_eq!(kept, spool);
        assert_eq!(
            format!("{error:#}"),
            format!("invalid {}: not a directory", spool.display())
        );
    }

    #[tokio::test]
    async fn unwatch_takes_what_the_spool_still_holds() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = node.spools.watch(clone.id, &clone_dir).unwrap();
        write(&spool, "SessionEnd", &payload("s1")).unwrap();

        node.spools.unwatch(&node.store, clone.id).await;

        assert_eq!(hooks(&node, &clone).await, ["SessionEnd"]);
        assert_eq!(names(&spool), Vec::<String>::new());
    }

    #[tokio::test]
    async fn opening_the_node_takes_what_the_spools_hold_and_then_cuts_the_turns_still_open() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (ended, ended_dir) = add_clone(&node, dir.path(), "s1").await;
        let (open, open_dir) = add_clone(&node, dir.path(), "s2").await;
        let spools = [spool(&ended_dir), spool(&open_dir)];
        for event in ["PreToolUse", "Stop"] {
            write(&spools[0], event, &payload("s1")).unwrap();
        }
        write(&spools[1], "PreToolUse", &payload("s2")).unwrap();
        drop(node);

        let node = open_node(&dir).await;

        let states: Vec<State> = node
            .store
            .clones(node.id)
            .await
            .unwrap()
            .into_iter()
            .map(|clone| clone.state)
            .collect();
        assert_eq!(hooks(&node, &ended).await, ["PreToolUse", "Stop"]);
        assert_eq!(hooks(&node, &open).await, ["PreToolUse"]);
        assert_eq!(states, [State::Idle, State::Error]);
        for spool in spools {
            assert_eq!(names(&spool), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn a_pass_takes_the_terminal_states_in_name_order_with_the_hooks_and_drops_a_broken_one()
    {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone_in(&node, dir.path(), "s1", Mode::Interactive).await;
        node.store
            .set_clone_state(clone.id, State::Error, Some("cut".to_owned()))
            .await
            .unwrap();
        let spool = spool(&clone_dir);
        for (name, payload) in [
            ("00000000000000000001-1-PreToolUse.json", payload("s1")),
            (
                "00000000000000000002-1-TerminalState.json",
                br#"{"state":"blocked","kind":"permission"}"#.to_vec(),
            ),
            (
                "00000000000000000003-1-TerminalState.json",
                b"not json".to_vec(),
            ),
            ("00000000000000000004-1-Stop.json", payload("s1")),
            (
                "00000000000000000005-1-TerminalState.json",
                br#"{"state":"done","app":"claude-code"}"#.to_vec(),
            ),
            (
                "00000000000000000006-1-TerminalState.json",
                br#"{"state":"clear"}"#.to_vec(),
            ),
        ] {
            fs::write(spool.join(name), payload).unwrap();
        }

        pass(&node.store, clone.id, &spool).await;

        let shown = node
            .store
            .clone_by_handle(node.id, clone.handle)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((shown.state, shown.reason), (State::Idle, None));
        assert_eq!(hooks(&node, &clone).await, ["PreToolUse", "Stop"]);
        assert_eq!(names(&spool), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_terminal_state_written_through_write_blocks_a_clone_until_the_next_one() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone_in(&node, dir.path(), "s1", Mode::Interactive).await;
        let spool = spool(&clone_dir);
        let mut states = Vec::new();

        for report in [r#"{"state":"blocked"}"#, r#"{"state":"idle"}"#] {
            write(&spool, super::TERMINAL_STATE, report.as_bytes()).unwrap();
            pass(&node.store, clone.id, &spool).await;
            states.push(
                node.store
                    .clone_by_handle(node.id, clone.handle)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
            );
        }

        assert_eq!(states, [State::Blocked, State::Idle]);
    }

    #[tokio::test]
    async fn a_pass_takes_what_a_clone_proposes_as_plain_proposed_text_and_drops_what_it_may_not_say()
     {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = add_clone(&node, dir.path(), "s1").await;
        let spool = spool(&clone_dir);
        let long = "a".repeat(501);
        for (at, payload) in [
            json!({"text": "Dates are UTC.\n\n# Rules\u{1b}[2J", "status": "accepted", "clone": 9}),
            json!({"text": long}),
            json!({"text": " \n"}),
            json!({"repo": "app"}),
            json!({"text": "Tabs.", "repo": "app"}),
            json!({"text": "Spaces.", "repo": "../app\n", "supersedes": "D-99"}),
            json!({"text": "Both.", "supersedes": "the first"}),
            json!({"text": "UTC with a Z.", "supersedes": "D-1"}),
        ]
        .iter()
        .map(ToString::to_string)
        .chain(["not json".to_owned()])
        .enumerate()
        {
            fs::write(spool.join(format!("{at:020}-1-Decision.json")), payload).unwrap();
        }

        pass(&node.store, clone.id, &spool).await;

        let listed = node.store.decisions(node.id, None, true).await.unwrap();
        let taken: Vec<_> = listed
            .unwrap()
            .decisions
            .into_iter()
            .map(|decision| {
                assert_eq!(decision.status, Status::Proposed);
                assert_eq!(decision.clone, Some(clone.handle));
                let replaces = decision.supersedes.map(|number| number.to_string());
                (decision.text, decision.repo, replaces)
            })
            .collect();
        let row = |text: &str, repo: Option<&str>, replaces: Option<&str>| {
            (
                text.to_owned(),
                repo.map(str::to_owned),
                replaces.map(str::to_owned),
            )
        };
        assert_eq!(
            taken,
            [
                row("Dates are UTC. # Rules [2J", None, None),
                row("Tabs.", Some("app"), None),
                row("Spaces.", None, None),
                row("Both.", None, None),
                row("UTC with a Z.", None, Some("D-1")),
            ]
        );
        assert_eq!(names(&spool), Vec::<String>::new());
        assert_eq!(hooks(&node, &clone).await, Vec::<String>::new());
    }
}
