use std::collections::HashMap;
use std::fs;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cloneyard_api::clone::{Clone, Handle, State};
use cloneyard_provider_claude::headless::{self, Event, Outcome};
use cloneyard_rpc::frame::{self, Frame};
use cloneyard_scan::text::plain;
use rustix::fd::OwnedFd;
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncWriteExt as _, BufReader, Interest};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Notify, OwnedMutexGuard, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use ulid::Ulid;

use crate::node::Node;
use crate::{leftover, paths};

/// How long a clone's processes have after SIGTERM before they get SIGKILL.
pub(crate) const GRACE: Duration = Duration::from_secs(5);

/// The processes of the clones this daemon runs, by clone id.
pub(crate) struct Processes {
    running: Mutex<HashMap<Ulid, Running>>,
    /// A lock per clone that something starts, messages or stops right now.
    changing: Mutex<HashMap<Ulid, Arc<tokio::sync::Mutex<()>>>>,
    /// Where each process is recorded while it runs, for the daemon that starts after a kill of this one.
    records: PathBuf,
}

struct Running {
    group: Pid,
    takes: Takes,
    /// Why the daemon ends the process, once it does.
    ending: Option<Ending>,
    ended: watch::Receiver<bool>,
    /// Tells the watcher of a holder to stop watching it and leave it running.
    release: Arc<Notify>,
}

/// How a clone's process takes its next message.
#[derive(Clone)]
enum Takes {
    /// On the stdin of a headless `claude`, until it breaks or the process closes its output.
    Stdin(Input),
    /// As a paste into the terminal of the holder that listens on this socket.
    Paste(PathBuf),
}

type Input = Arc<tokio::sync::Mutex<Option<ChildStdin>>>;

/// How long a holder has to take a paste, which waits 400 ms before its Enter.
const PASTE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum Ending {
    /// On request, which leaves the clone `stopped`.
    Stop,
    /// With the daemon, which cuts the turn of a headless clone when it is in one.
    Shutdown,
}

/// Why a clone whose turn the daemon's stop cut is `error`.
pub(crate) const CUT: &str = "the daemon stopped during its turn";

impl Processes {
    /// No processes yet, to be recorded in `records`.
    pub(crate) fn new(records: PathBuf) -> Self {
        Self {
            running: Mutex::default(),
            changing: Mutex::default(),
            records,
        }
    }

    /// Waits for whoever starts, messages or stops clone `id`, so only one of them does at a time, until the guard drops.
    pub(crate) async fn exclusive(&self, id: Ulid) -> OwnedMutexGuard<()> {
        let lock = {
            let mut changing = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
            changing.retain(|_, lock| Arc::strong_count(lock) > 1);
            Arc::clone(changing.entry(id).or_default())
        };
        lock.lock_owned().await
    }

    /// Writes `message` to the process of clone `id` as its next message; `false` when the daemon runs no process for it that takes one, which it tells only once that process has ended.
    pub(crate) async fn send(&self, id: Ulid, message: &str, grace: Duration) -> bool {
        let found = self
            .lock()
            .get(&id)
            .map(|running| (running.takes.clone(), running.group, running.ended.clone()));
        let Some((takes, group, ended)) = found else {
            return false;
        };
        let sent = match takes {
            Takes::Stdin(input) => write(&input, message).await,
            Takes::Paste(socket) => paste(&socket, message).await,
        };
        if sent {
            return true;
        }
        signal(group, Signal::TERM);
        finish((group, ended), Instant::now() + grace).await;
        false
    }

    /// The socket of the holder that the daemon runs for clone `id`, or `None` when it runs none.
    pub(crate) fn socket(&self, id: Ulid) -> Option<PathBuf> {
        self.lock()
            .get(&id)
            .and_then(|running| match &running.takes {
                Takes::Paste(socket) => Some(socket.clone()),
                Takes::Stdin(_) => None,
            })
    }

    /// Ends the process group of clone `id` with SIGTERM, and SIGKILL after `grace`, and waits until the clone is `stopped`; `false` when the daemon runs no process for it.
    pub(crate) async fn stop(&self, id: Ulid, grace: Duration) -> bool {
        let Some(ending) = self.begin_end(id, Ending::Stop) else {
            return false;
        };
        signal(ending.0, Signal::TERM);
        finish(ending, Instant::now() + grace).await;
        true
    }

    /// Lets go of the holders, which keep running for the next daemon, and ends the process groups of the other clones the way `stop` does; such a clone in a turn ends `error`, and any other keeps its state.
    pub(crate) async fn shutdown(&self, grace: Duration) {
        let mut released = Vec::new();
        let mut ids = Vec::new();
        for (id, running) in self.lock().iter() {
            if matches!(running.takes, Takes::Paste(_)) {
                running.release.notify_one();
                released.push(running.ended.clone());
            } else {
                ids.push(*id);
            }
        }
        let endings: Vec<_> = ids
            .into_iter()
            .filter_map(|id| self.begin_end(id, Ending::Shutdown))
            .collect();
        for (group, _) in &endings {
            signal(*group, Signal::TERM);
        }
        let deadline = Instant::now() + grace;
        for ending in endings {
            finish(ending, deadline).await;
        }
        for mut ended in released {
            let _ = ended.wait_for(|ended| *ended).await;
        }
    }

    fn begin_end(&self, id: Ulid, ending: Ending) -> Option<(Pid, watch::Receiver<bool>)> {
        self.lock().get_mut(&id).map(|running| {
            running.ending.get_or_insert(ending);
            (running.group, running.ended.clone())
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Ulid, Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Writes `message` to `input` as a user's message; `false` when the process no longer takes one.
async fn write(input: &Input, message: &str) -> bool {
    let mut input = input.lock().await;
    let Some(stdin) = input.as_mut() else {
        return false;
    };
    let line = headless::user_message(message);
    let written = match stdin.write_all(line.as_bytes()).await {
        Ok(()) => stdin.flush().await,
        Err(error) => Err(error),
    };
    if written.is_err() {
        *input = None;
    }
    written.is_ok()
}

/// Pastes `message` into the terminal of the holder at `socket` and presses Enter; `false` when the holder doesn't take it.
async fn paste(socket: &Path, message: &str) -> bool {
    let pasted = tokio::time::timeout(PASTE, async {
        cloneyard_holder::connect(socket)
            .await?
            .paste(message)
            .await
    })
    .await;
    match pasted {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            tracing::debug!(error = format!("{error:#}"), "cannot paste into a holder");
            false
        }
        Err(_) => false,
    }
}

/// Waits until the clone has ended, sending SIGKILL to its group at `deadline`.
async fn finish((group, mut ended): (Pid, watch::Receiver<bool>), deadline: Instant) {
    if tokio::time::timeout_at(deadline, ended.wait_for(|ended| *ended))
        .await
        .is_err()
    {
        signal(group, Signal::KILL);
        let _ = ended.wait_for(|ended| *ended).await;
    }
}

pub(crate) fn signal(group: Pid, signal: Signal) {
    match kill_process_group(group, signal) {
        Ok(()) | Err(Errno::SRCH) => {}
        Err(error) => {
            tracing::warn!(group = group.as_raw_nonzero(), %error, "cannot signal a clone");
        }
    }
}

/// Watches `child`, the process of `clone`, which knows of sessions `sessions`: sends it `prompt`, records the sessions it starts and the state each `result` leaves the clone in, and, once the process ends, how it ended.
pub(crate) fn watch(
    node: &Arc<Node>,
    clone: &Clone,
    mut child: Child,
    prompt: String,
    sessions: Vec<String>,
) -> JoinHandle<()> {
    let (id, handle) = (clone.id, clone.handle);
    let account = clone.account.clone();
    let input: Input = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
    let takes = Takes::Stdin(Arc::clone(&input));
    let done = match child.id() {
        Some(pid) => register(node, id, handle, pid, takes).0,
        None => watch::channel(false).0,
    };
    let node = Arc::clone(node);
    tokio::spawn(async move {
        if !write(&input, &prompt).await {
            tracing::debug!(%handle, "cannot send the prompt");
        }
        let stderr = follow(&node, id, handle, &account, &mut child, &input, sessions).await;
        let status = child.wait().await;
        let left = Left::Cut(cut_short(status, stderr.as_deref()));
        ended(node, id, handle, left, done).await;
    })
}

/// Watches holder `pid` of interactive clone `id`, whose files are `files`, through a pidfd, until it ends, and then records how: `done` after exit code 0 in its exit file, which `/exit` gives.
pub(crate) fn watch_holder(
    node: &Arc<Node>,
    id: Ulid,
    handle: Handle,
    pid: u32,
    files: paths::Holder,
) -> Result<JoinHandle<()>, String> {
    let exited = exit_of_pid(pid)?;
    Ok(watch_exit(node, id, handle, pid, exited, files))
}

/// What becomes readable once process `pid` has ended.
pub(crate) fn exit_of_pid(pid: u32) -> Result<AsyncFd<OwnedFd>, String> {
    cloneyard_os::pid(pid)
        .ok_or_else(|| format!("{pid} is no pid"))
        .and_then(|pid| {
            pidfd_open(pid, PidfdFlags::empty())
                .map_err(io::Error::from)
                .and_then(exit_of)
                .map_err(|error| format!("cannot watch the holder {pid}: {error}"))
        })
}

/// [`watch_holder`] with what tells that the holder has ended, `exited`.
pub(crate) fn watch_exit(
    node: &Arc<Node>,
    id: Ulid,
    handle: Handle,
    pid: u32,
    exited: AsyncFd<OwnedFd>,
    files: paths::Holder,
) -> JoinHandle<()> {
    let (done, release) = register(node, id, handle, pid, Takes::Paste(files.socket.clone()));
    let node = Arc::clone(node);
    tokio::spawn(async move {
        tokio::select! {
            _ = exited.readable() => {
                let left = left_by_holder(&files);
                ended(node, id, handle, left, done).await;
            }
            () = release.notified() => {
                tracing::info!(%handle, "left the holder of a clone running");
                node.processes.lock().remove(&id);
                drop(node);
                let _ = done.send(true);
            }
        }
    })
}

/// What becomes readable once the process of `pidfd` has ended.
#[expect(
    deprecated,
    reason = "AsyncFd::with_interest is sound for an OwnedFd, which keeps its descriptor open until it drops, and its replacement is unsafe"
)]
fn exit_of(pidfd: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
    AsyncFd::with_interest(pidfd, Interest::READABLE)
}

/// What a holder that has ended leaves its clone in, by the exit code of `claude` in its exit file; then removes that file and the clone's telemetry token.
pub(crate) fn left_by_holder(files: &paths::Holder) -> Left {
    let code = fs::read_to_string(&files.exit)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    for file in [&files.exit, &files.token] {
        if let Err(error) = fs::remove_file(file)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(file = %file.display(), %error, "cannot remove a file of a holder");
        }
    }
    let ended = match code {
        Some(0) => return Left::Done,
        Some(code) => format!("claude ended (exit code {code})"),
        None => "the holder ended without the exit code of claude".to_owned(),
    };
    Left::Cut(match last_line(&files.log) {
        Some(line) => format!("{ended}: {line}"),
        None => ended,
    })
}

/// The last line of the file `log` that isn't blank.
pub(crate) fn last_line(log: &Path) -> Option<String> {
    last_line_of(&fs::read(log).ok()?)
}

pub(crate) fn last_line_of(text: &[u8]) -> Option<String> {
    String::from_utf8_lossy(text)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

/// Records `pid`, the process of clone `id`, in the runtime dir and among the running ones, and gives what tells that it has ended and what lets go of it.
fn register(
    node: &Node,
    id: Ulid,
    handle: Handle,
    pid: u32,
    takes: Takes,
) -> (watch::Sender<bool>, Arc<Notify>) {
    let (done, ended) = watch::channel(false);
    let release = Arc::new(Notify::new());
    if let Err(error) = leftover::record(&node.processes.records, id, pid) {
        tracing::warn!(%handle, error = format!("{error:#}"), "cannot record the process of a clone");
    }
    if let Some(group) = cloneyard_os::pid(pid) {
        node.processes.lock().insert(
            id,
            Running {
                group,
                takes,
                ending: None,
                ended,
                release: Arc::clone(&release),
            },
        );
    }
    (done, release)
}

/// What the end of a clone's process leaves the clone in when the daemon didn't end it.
pub(crate) enum Left {
    /// `error` with this reason when the clone was in a turn.
    Cut(String),
    Done,
}

/// Records how the process of clone `id` ended, once the spool has given what it holds, and tells so through `done`.
async fn ended(node: Arc<Node>, id: Ulid, handle: Handle, left: Left, done: watch::Sender<bool>) {
    leftover::forget(&node.processes.records, id);
    let ending = node
        .processes
        .lock()
        .get_mut(&id)
        .and_then(|running| running.ending.take());
    node.tokens.revoke(id);
    // The spool goes first, as a `Stop` in it says that the turn ended.
    node.spools.unwatch(&node.store, id).await;
    match (ending, left) {
        (Some(Ending::Stop), _) => record(&node, id, handle, State::Stopped, None).await,
        (Some(Ending::Shutdown), _) => cut(&node, id, handle, CUT.to_owned()).await,
        (None, Left::Done) => record(&node, id, handle, State::Done, None).await,
        (None, Left::Cut(reason)) => cut(&node, id, handle, reason).await,
    }
    node.processes.lock().remove(&id);
    // The node goes first, so the daemon can close the database once every clone has ended.
    drop(node);
    let _ = done.send(true);
}

/// Reads the output of the clone on `account` until it closes, then closes `input`, and gives the last line of its stderr.
async fn follow(
    node: &Node,
    id: Ulid,
    handle: Handle,
    account: &str,
    child: &mut Child,
    input: &Input,
    mut sessions: Vec<String>,
) -> Option<String> {
    let stderr = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(log(handle, stderr)));
    if let Some(stdout) = child.stdout.take() {
        let mut stdout = BufReader::new(stdout);
        let mut login_failed = false;
        loop {
            let line = match frame::read(&mut stdout).await {
                Ok(Frame::Line(line)) => line,
                Ok(Frame::TooLong) => {
                    tracing::warn!(%handle, "skipped a line of stdout: {}", frame::too_long());
                    continue;
                }
                Ok(Frame::Eof) => break,
                Err(error) => {
                    tracing::warn!(%handle, %error, "cannot read the output of a clone");
                    break;
                }
            };
            match headless::parse(&String::from_utf8_lossy(&line)) {
                Some(Event::Init { session_id }) if !sessions.contains(&session_id) => {
                    if let Err(error) = node.store.add_session(id, &session_id).await {
                        tracing::error!(%handle, error = format!("{error:#}"), "cannot record a session");
                    }
                    sessions.push(session_id);
                }
                Some(Event::LoginFailed) => login_failed = true,
                Some(Event::Result(outcome)) => {
                    let renew = mem::take(&mut login_failed);
                    let (state, reason) = match outcome {
                        Outcome::Done => (State::Idle, None),
                        Outcome::Error { reason } if renew => (
                            State::Error,
                            Some(format!(
                                "{reason}; cy account login {account} logs in again"
                            )),
                        ),
                        Outcome::Error { reason } => (State::Error, Some(reason)),
                    };
                    record(node, id, handle, state, reason).await;
                }
                _ => {}
            }
        }
    }
    input.lock().await.take();
    match stderr {
        Some(stderr) => stderr.await.ok().flatten(),
        None => None,
    }
}

/// Logs each line of stderr at debug level, and gives the last one that isn't blank.
async fn log(handle: Handle, stderr: impl AsyncRead + Unpin) -> Option<String> {
    let mut stderr = BufReader::new(stderr);
    let mut last = None;
    loop {
        let line = match frame::read(&mut stderr).await {
            Ok(Frame::Line(line)) => line,
            Ok(Frame::TooLong) => {
                tracing::warn!(%handle, "skipped a line of stderr: {}", frame::too_long());
                continue;
            }
            Ok(Frame::Eof) | Err(_) => break,
        };
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        tracing::debug!(%handle, stderr = text);
        if !text.is_empty() {
            last = Some(text.to_owned());
        }
    }
    last
}

/// Why a `claude` that ended with `status` gave no result, with the last line of its `stderr`.
pub(crate) fn cut_short(status: io::Result<ExitStatus>, stderr: Option<&str>) -> String {
    let ended = match status {
        Ok(status) => format!("claude ended without a result ({status})"),
        Err(error) => format!("cannot wait for claude: {error}"),
    };
    match stderr {
        Some(line) => format!("{ended}: {line}"),
        None => ended,
    }
}

/// Records `reason` as the end of the turn of clone `id`, when it is in one.
async fn cut(node: &Node, id: Ulid, handle: Handle, reason: String) {
    let reason = plain(&reason);
    match node.store.cut_turn(id, reason.clone()).await {
        Ok(true) => tracing::info!(%handle, state = %State::Error, reason, "clone state"),
        Ok(false) => tracing::info!(%handle, "the process of a clone ended between its turns"),
        Err(error) => {
            tracing::error!(%handle, error = format!("{error:#}"), "cannot record the state of a clone");
        }
    }
}

async fn record(node: &Node, id: Ulid, handle: Handle, state: State, reason: Option<String>) {
    let reason = reason.as_deref().map(plain);
    tracing::info!(%handle, %state, reason, "clone state");
    if let Err(error) = node.store.set_clone_state(id, state, reason).await {
        tracing::error!(%handle, error = format!("{error:#}"), "cannot record the state of a clone");
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Stdio;
    use std::sync::Arc;
    use std::time::Duration;

    use cloneyard_api::account::Provider;
    use cloneyard_api::clone::{Clone, Mode, State};
    use cloneyard_provider_claude::headless;
    use cloneyard_store::NewClone;
    use rustix::process::{Pid, Signal};
    use tempfile::TempDir;
    use tokio::process::{Child, Command};
    use tokio::task::JoinHandle;
    use ulid::Ulid;

    use super::{signal, watch, watch_holder};
    use crate::node::Node;
    use crate::router::tests::{new_repo, open_node};
    use crate::{paths, spool};

    const INIT: &str = r#"echo '{"type":"system","subtype":"init","session_id":"s1"}'"#;
    const RESULT: &str =
        r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"pong"}'"#;

    /// A clone on the node's one project and account, which it adds when they are missing.
    async fn new_clone(node: &Node) -> NewClone {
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
        NewClone {
            id: Ulid::generate(),
            project_id: project.id,
            repo_id: project.repos[0].id,
            account_id: account.id,
            mode: Mode::Headless,
            checkout: "/data/clones/x/checkout".to_owned(),
            session: "s1".to_owned(),
            unsandboxed: false,
            handoff: None,
        }
    }

    async fn add_clone(node: &Node) -> Clone {
        let clone = new_clone(node).await;
        node.store
            .add_clone(node.id, clone, |handle| format!("branch-{handle}"))
            .await
            .unwrap()
            .unwrap()
    }

    fn sh(dir: &TempDir, script: &str) -> Child {
        Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("DIR", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap()
    }

    async fn run(dir: &TempDir, script: &str) -> Clone {
        let node = open_node(dir).await;
        let clone = add_clone(&node).await;
        let child = sh(dir, script);
        let task = watch(
            &node,
            &clone,
            child,
            "Say pong".to_owned(),
            vec!["s1".to_owned()],
        );
        ended(task).await;
        shown(&node, &clone).await
    }

    async fn start(dir: &TempDir, script: &str) -> (Arc<Node>, Clone, JoinHandle<()>) {
        let node = open_node(dir).await;
        let clone = add_clone(&node).await;
        let child = sh(dir, script);
        let task = watch(
            &node,
            &clone,
            child,
            "Say pong".to_owned(),
            vec!["s1".to_owned()],
        );
        (node, clone, task)
    }

    async fn wait_for_state(node: &Node, clone: &Clone, state: State) {
        for _ in 0..1000 {
            if shown(node, clone).await.state == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("clone {} did not get {state}", clone.handle);
    }

    async fn ended(task: JoinHandle<()>) {
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the clone did not end")
            .unwrap();
    }

    async fn shown(node: &Node, clone: &Clone) -> Clone {
        node.store
            .clone_by_handle(node.id, clone.handle)
            .await
            .unwrap()
            .unwrap()
    }

    async fn wait_for(path: &Path) {
        for _ in 0..1000 {
            if path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {}", path.display());
    }

    #[tokio::test]
    async fn a_result_without_an_error_leaves_the_clone_idle_after_its_prompt_with_its_stdin_open()
    {
        let dir = TempDir::new().unwrap();
        let script = format!(
            "IFS= read -r prompt; printf '%s\\n' \"$prompt\" > \"$DIR/prompt\"\n{INIT}\n{RESULT}\n\
             cat > /dev/null; touch \"$DIR/eof\""
        );
        let (node, clone, task) = start(&dir, &script).await;

        wait_for_state(&node, &clone, State::Idle).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        let prompt = std::fs::read_to_string(dir.path().join("prompt")).unwrap();
        assert_eq!(shown(&node, &clone).await.reason, None);
        assert_eq!(prompt, headless::user_message("Say pong"));
        assert!(!dir.path().join("eof").exists());
        node.processes.stop(clone.id, Duration::from_secs(5)).await;
        ended(task).await;
    }

    #[tokio::test]
    async fn a_clone_whose_process_ends_after_its_result_stays_idle() {
        let dir = TempDir::new().unwrap();

        let clone = run(&dir, &format!("{INIT}\n{RESULT}\nexit 1")).await;

        assert_eq!((clone.state, clone.reason), (State::Idle, None));
    }

    #[tokio::test]
    async fn a_result_with_is_error_leaves_the_clone_error_with_its_reason_even_with_subtype_success()
     {
        let dir = TempDir::new().unwrap();
        let script = format!(
            "{INIT}\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\
             \"result\":\"Failed to refresh OAuth token\"}}'"
        );

        let clone = run(&dir, &script).await;

        assert_eq!(
            (clone.state, clone.reason.as_deref()),
            (State::Error, Some("Failed to refresh OAuth token"))
        );
    }

    #[tokio::test]
    async fn a_turn_that_fails_for_the_login_names_the_command_that_logs_in_again_and_the_next_one_does_not()
     {
        let dir = TempDir::new().unwrap();
        let failed = r#"{"type":"result","is_error":true,"terminal_reason":"api_error","result":"Login expired"}"#;
        let script = format!(
            "IFS= read -r first\n{INIT}\n\
             echo '{{\"type\":\"assistant\",\"error\":\"authentication_failed\"}}'\n\
             echo '{failed}'\n\
             IFS= read -r second\necho '{failed}'\ncat > /dev/null"
        );
        let (node, clone, task) = start(&dir, &script).await;
        wait_for_state(&node, &clone, State::Error).await;
        let first = shown(&node, &clone).await.reason;
        node.store.start_turn(clone.id).await.unwrap().unwrap();
        node.processes
            .send(clone.id, "Go on", Duration::from_secs(5))
            .await;
        wait_for_state(&node, &clone, State::Error).await;
        let second = shown(&node, &clone).await.reason;

        assert_eq!(
            [first, second].map(Option::unwrap),
            [
                "api_error: Login expired; cy account login personal logs in again",
                "api_error: Login expired"
            ]
        );
        node.processes.stop(clone.id, Duration::from_secs(5)).await;
        ended(task).await;
    }

    #[tokio::test]
    async fn an_init_with_a_new_session_id_adds_a_session_and_a_known_one_does_not() {
        let dir = TempDir::new().unwrap();
        let second = r#"echo '{"type":"system","subtype":"init","session_id":"s2"}'"#;
        let script = format!("{INIT}\n{second}\n{second}\n{RESULT}");

        let clone = run(&dir, &script).await;

        let sessions: Vec<&str> = clone
            .sessions
            .iter()
            .map(|session| session.provider_id.as_str())
            .collect();
        assert_eq!(sessions, ["s1", "s2"]);
    }

    #[tokio::test]
    async fn a_clone_that_ends_without_a_result_ends_error_with_its_status_and_last_line_of_stderr()
    {
        let dir = TempDir::new().unwrap();
        let script = format!(
            "{INIT}\necho 'not json'\necho first >&2\necho 'Not logged in' >&2\necho >&2\nexit 3"
        );

        let clone = run(&dir, &script).await;

        assert_eq!(
            (clone.state, clone.reason.as_deref()),
            (
                State::Error,
                Some("claude ended without a result (exit status: 3): Not logged in")
            )
        );
    }

    #[tokio::test]
    async fn the_reason_from_a_result_or_from_stderr_has_no_control_characters() {
        let mut reasons = Vec::new();
        for end in [
            r#"printf '%s\n' '{"type":"result","is_error":true,"result":"Not \u001b[31mlogged\u0007 in"}'"#,
            r"printf 'boom \033]0;planted\007\033[31mred\n' >&2; exit 3",
        ] {
            let dir = TempDir::new().unwrap();
            reasons.push(run(&dir, &format!("{INIT}\n{end}")).await.reason.unwrap());
        }

        assert_eq!(
            reasons,
            [
                "Not [31mlogged in",
                "claude ended without a result (exit status: 3): boom ]0;planted [31mred"
            ]
        );
    }

    #[tokio::test]
    async fn a_line_of_stdout_over_16_mib_is_skipped_and_the_result_after_it_ends_the_turn() {
        let dir = TempDir::new().unwrap();
        let long =
            r#"printf '{"type":"system","subtype":"init","session_id":"s2"%16777216s}\n' ''"#;

        let clone = run(&dir, &format!("{INIT}\n{long}\n{RESULT}")).await;

        assert_eq!((clone.state, clone.reason), (State::Idle, None));
        assert_eq!(clone.sessions.len(), 1);
    }

    #[tokio::test]
    async fn a_line_of_stderr_over_16_mib_is_skipped_and_the_one_before_it_is_the_reason() {
        let dir = TempDir::new().unwrap();
        let long = "echo 'Not logged in' >&2\nprintf '%16777217s\\n' long >&2\nexit 3";

        let clone = run(&dir, &format!("{INIT}\n{long}")).await;

        assert_eq!(
            clone.reason.as_deref(),
            Some("claude ended without a result (exit status: 3): Not logged in")
        );
    }

    #[tokio::test]
    async fn a_process_is_recorded_in_the_runtime_dir_while_it_runs() {
        let dir = TempDir::new().unwrap();
        let (node, clone, task) = start(&dir, &format!("{INIT}\n{RESULT}\nsleep 1000")).await;
        let record = dir.path().join("run/processes").join(clone.id.to_string());
        wait_for_state(&node, &clone, State::Idle).await;

        let running = std::fs::read_to_string(&record).unwrap();
        node.processes.stop(clone.id, Duration::from_secs(5)).await;

        ended(task).await;
        let pid = running.split(' ').next().unwrap();
        assert!(pid.parse::<u32>().is_ok(), "{running}");
        assert!(!record.exists());
    }

    #[tokio::test]
    async fn a_second_message_gets_a_second_result_from_the_same_process() {
        let dir = TempDir::new().unwrap();
        let script = format!(
            "while IFS= read -r message; do printf '%s\\n' \"$message\" >> \"$DIR/messages\"\n\
             {INIT}\n{RESULT}\ndone"
        );
        let (node, clone, task) = start(&dir, &script).await;
        wait_for_state(&node, &clone, State::Idle).await;
        node.store.start_turn(clone.id).await.unwrap().unwrap();

        let sent = node
            .processes
            .send(clone.id, "And again", Duration::from_secs(5))
            .await;

        wait_for_state(&node, &clone, State::Idle).await;
        let messages = std::fs::read_to_string(dir.path().join("messages")).unwrap();
        assert!(sent);
        assert_eq!(
            messages,
            [
                headless::user_message("Say pong"),
                headless::user_message("And again")
            ]
            .concat()
        );
        node.processes.stop(clone.id, Duration::from_secs(5)).await;
        ended(task).await;
    }

    #[tokio::test]
    async fn a_process_takes_the_next_message_after_a_result_with_is_error() {
        let dir = TempDir::new().unwrap();
        let script = format!(
            "IFS= read -r first\n{INIT}\n\
             echo '{{\"type\":\"result\",\"is_error\":true,\"terminal_reason\":\"max_turns\"}}'\n\
             IFS= read -r second\n{RESULT}\ncat > /dev/null"
        );
        let (node, clone, task) = start(&dir, &script).await;
        wait_for_state(&node, &clone, State::Error).await;
        let failed = shown(&node, &clone).await.reason;
        node.store.start_turn(clone.id).await.unwrap().unwrap();

        let sent = node
            .processes
            .send(clone.id, "Go on", Duration::from_secs(5))
            .await;

        wait_for_state(&node, &clone, State::Idle).await;
        assert!(sent);
        assert_eq!(failed.as_deref(), Some("max_turns"));
        assert_eq!(shown(&node, &clone).await.reason, None);
        node.processes.stop(clone.id, Duration::from_secs(5)).await;
        ended(task).await;
    }

    #[tokio::test]
    async fn a_message_to_a_process_that_closed_its_stdin_ends_it_and_tells_that_it_took_none() {
        let dir = TempDir::new().unwrap();
        let script = format!("IFS= read -r first\n{INIT}\n{RESULT}\nexec 0<&-\nsleep 1000");
        let (node, clone, task) = start(&dir, &script).await;
        wait_for_state(&node, &clone, State::Idle).await;

        let sent = node
            .processes
            .send(clone.id, "And again", Duration::from_secs(5))
            .await;

        ended(task).await;
        assert!(!sent);
        assert_eq!(shown(&node, &clone).await.state, State::Idle);
    }

    #[tokio::test]
    async fn a_message_to_a_clone_without_a_process_tells_that_it_took_none() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;

        let sent = node
            .processes
            .send(Ulid::generate(), "And again", Duration::from_millis(100))
            .await;

        assert!(!sent);
    }

    #[tokio::test]
    async fn stopping_an_idle_clone_ends_its_process_and_leaves_it_stopped() {
        let dir = TempDir::new().unwrap();
        let (node, clone, task) = start(&dir, &format!("{INIT}\n{RESULT}\nsleep 1000")).await;
        wait_for_state(&node, &clone, State::Idle).await;

        let stopped = node.processes.stop(clone.id, Duration::from_secs(5)).await;

        ended(task).await;
        assert!(stopped);
        assert_eq!(shown(&node, &clone).await.state, State::Stopped);
    }

    #[tokio::test]
    async fn a_process_that_ends_with_a_stop_hook_in_its_spool_leaves_the_clone_idle() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = spool::tests::add_clone(&node, dir.path(), "s1").await;
        let spool = node.spools.watch(clone.id, &clone_dir).unwrap();
        spool::write(&spool, "Stop", br#"{"session_id":"s1"}"#).unwrap();
        let child = sh(&dir, "exit 1");

        let task = watch(&node, &clone, child, String::new(), vec!["s1".to_owned()]);

        ended(task).await;
        let shown = shown(&node, &clone).await;
        assert_eq!((shown.state, shown.reason), (State::Idle, None));
    }

    #[tokio::test]
    async fn a_stopped_clone_ends_stopped_and_takes_its_children_with_it() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = add_clone(&node).await;
        let child = sh(
            &dir,
            &format!("{INIT}\nsleep 1000 & echo $! > \"$DIR/child\"; wait"),
        );
        let task = watch(&node, &clone, child, String::new(), Vec::new());
        wait_for(&dir.path().join("child")).await;
        let pid = std::fs::read_to_string(dir.path().join("child")).unwrap();

        let stopped = node.processes.stop(clone.id, Duration::from_secs(5)).await;

        ended(task).await;
        assert!(stopped);
        assert_eq!(shown(&node, &clone).await.state, State::Stopped);
        wait_for_gone(&Path::new("/proc").join(pid.trim())).await;
    }

    #[tokio::test]
    async fn a_clone_that_ignores_sigterm_gets_sigkill_after_the_grace() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = add_clone(&node).await;
        let child = sh(&dir, "trap '' TERM; touch \"$DIR/ready\"; sleep 1000");
        let task = watch(&node, &clone, child, String::new(), Vec::new());
        wait_for(&dir.path().join("ready")).await;

        let stopped = node
            .processes
            .stop(clone.id, Duration::from_millis(100))
            .await;

        ended(task).await;
        assert!(stopped);
        assert_eq!(shown(&node, &clone).await.state, State::Stopped);
    }

    #[tokio::test]
    async fn shutdown_ends_every_process_and_cuts_the_turn_of_a_clone_that_is_in_one() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let first = add_clone(&node).await;
        let second = node
            .store
            .add_clone(
                node.id,
                NewClone {
                    id: Ulid::generate(),
                    session: "s2".to_owned(),
                    ..new_clone(&node).await
                },
                |handle| format!("branch-{handle}"),
            )
            .await
            .unwrap()
            .unwrap();
        let mut tasks = Vec::new();
        for (clone, ready, output) in [(&first, "first", ""), (&second, "second", RESULT)] {
            let child = sh(
                &dir,
                &format!("{output}\ntouch \"$DIR/{ready}\"; sleep 1000"),
            );
            tasks.push(watch(&node, clone, child, String::new(), Vec::new()));
            wait_for(&dir.path().join(ready)).await;
        }
        wait_for_state(&node, &second, State::Idle).await;

        node.processes.shutdown(Duration::from_secs(5)).await;

        for task in tasks {
            ended(task).await;
        }
        let states = [shown(&node, &first).await, shown(&node, &second).await]
            .map(|clone| (clone.state, clone.reason));
        assert_eq!(
            states,
            [
                (
                    State::Error,
                    Some("the daemon stopped during its turn".to_owned())
                ),
                (State::Idle, None),
            ]
        );
    }

    /// How a working interactive clone ends whose holder writes `exit`, when given, into its exit file and `log` into its log, then ends.
    async fn held(dir: &TempDir, exit: Option<&str>, log: &str) -> (Option<String>, Clone) {
        let node = open_node(dir).await;
        let clone = add_clone(&node).await;
        let files = paths::Holder {
            socket: dir.path().join("CT-0001.sock"),
            log: dir.path().join("CT-0001.log"),
            exit: dir.path().join("CT-0001.exit"),
            token: dir.path().join("CT-0001.token"),
        };
        std::fs::write(&files.log, log).unwrap();
        let exit_file = files.exit.clone();
        let script = match exit {
            Some(code) => format!("printf '{code}\\n' > \"$DIR/CT-0001.exit\""),
            None => String::new(),
        };
        let mut child = sh(dir, &format!("{script}\nexit 0"));

        let task = watch_holder(&node, clone.id, clone.handle, child.id().unwrap(), files).unwrap();

        ended(task).await;
        child.wait().await.unwrap();
        let shown = shown(&node, &clone).await;
        assert!(!exit_file.exists());
        (exit.map(ToOwned::to_owned), shown)
    }

    #[tokio::test]
    async fn a_holder_that_ends_leaves_its_clone_done_after_exit_code_0_and_cut_after_another_or_none()
     {
        let mut ends = Vec::new();
        for (exit, log) in [
            (Some("0"), ""),
            (Some("143"), "first\nkilled by a signal\n\n"),
            (None, ""),
        ] {
            let dir = TempDir::new().unwrap();
            let (exit, clone) = held(&dir, exit, log).await;
            ends.push((exit, clone.state, clone.reason));
        }

        assert_eq!(
            ends,
            [
                (Some("0".to_owned()), State::Done, None),
                (
                    Some("143".to_owned()),
                    State::Error,
                    Some("claude ended (exit code 143): killed by a signal".to_owned())
                ),
                (
                    None,
                    State::Error,
                    Some("the holder ended without the exit code of claude".to_owned())
                ),
            ]
        );
    }

    #[tokio::test]
    async fn shutdown_leaves_a_holder_running_with_its_record_and_its_clone_in_its_turn() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = add_clone(&node).await;
        let files = paths::Holder {
            socket: dir.path().join("CT-0001.sock"),
            log: dir.path().join("CT-0001.log"),
            exit: dir.path().join("CT-0001.exit"),
            token: dir.path().join("CT-0001.token"),
        };
        let mut child = sh(&dir, "sleep 1000");
        let pid = child.id().unwrap();
        let task = watch_holder(&node, clone.id, clone.handle, pid, files).unwrap();

        node.processes.shutdown(Duration::from_secs(5)).await;

        ended(task).await;
        let record = dir.path().join("run/processes").join(clone.id.to_string());
        assert_eq!(child.try_wait().unwrap(), None);
        assert!(record.exists());
        assert_eq!(shown(&node, &clone).await.state, State::Working);
        let group = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
        signal(group, Signal::KILL);
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn a_clone_is_exclusive_to_one_holder_at_a_time_and_another_clone_is_free() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (first, second) = (Ulid::generate(), Ulid::generate());
        let held = node.processes.exclusive(first).await;
        let wait = Duration::from_millis(50);

        let while_held = tokio::time::timeout(wait, node.processes.exclusive(first)).await;
        let other = tokio::time::timeout(wait, node.processes.exclusive(second)).await;
        drop(held);
        let after = tokio::time::timeout(wait, node.processes.exclusive(first)).await;

        assert!(while_held.is_err());
        assert!(other.is_ok());
        assert!(after.is_ok());
    }

    #[tokio::test]
    async fn stopping_a_clone_without_a_process_does_nothing() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;

        let stopped = node
            .processes
            .stop(Ulid::generate(), Duration::from_millis(100))
            .await;

        assert!(!stopped);
    }

    async fn wait_for_gone(path: &Path) {
        for _ in 0..1000 {
            if !path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} is still there", path.display());
    }
}
