use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File};
use std::io;
use std::iter;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use cloneyard_api::account::Account;
use cloneyard_api::clone::{
    AttachError, Clone, EventsError, EventsParams, EventsResult, HandleParams, ListResult, Mode,
    ResizeError, RunError, RunParams, SendError, SendParams, ShowError, State, StopError,
    TerminalParams,
};
use cloneyard_api::project::{Project, Repo};
use cloneyard_api::property::Key;
use cloneyard_holder::Size;
use cloneyard_provider_claude::{
    self as provider, Session, config, headless, interactive, telemetry,
};
use cloneyard_rpc::{Connection, Upgrade};
use cloneyard_scan::text::plain;
use cloneyard_store::NewClone;
use rustix::process::{Pid, Signal};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::process::{Child, Command};
use tokio::time::Instant;
use ulid::Ulid;
use uuid::Uuid;

use crate::node::Node;
use crate::process::{self, GRACE};
use crate::rules::Written;
use crate::sandbox::{self, Sandboxing};
use crate::{adoption, handoff, paths, property, rules, scope, spool};

/// The size of an interactive clone's terminal until a terminal attaches to it.
const TERMINAL: Size = Size {
    cols: 120,
    rows: 40,
};

/// How long a holder has to greet on its socket.
const HOLDER_START: Duration = Duration::from_secs(10);

/// How often the daemon looks whether a holder greets.
const HOLDER_POLL: Duration = Duration::from_millis(10);

/// Records a `working` clone on the account named or the project's default one, with the handoff it starts from, makes its checkout and starts it; a clone whose checkout or start fails ends `error`, with the reason.
pub(crate) async fn run(
    node: &Arc<Node>,
    params: RunParams,
) -> anyhow::Result<Result<Clone, RunError>> {
    let RunParams {
        project,
        repo,
        account,
        mode,
        prompt,
        from,
    } = params;
    if mode == Mode::Headless && prompt.is_none() {
        return Ok(Err(RunError::NoPrompt { mode }));
    }
    let Picked {
        project,
        repo,
        account,
        start_point,
    } = match pick(node, project, repo, account).await? {
        Ok(picked) => picked,
        Err(error) => return Ok(Err(error)),
    };
    if let Sandboxing::Unavailable { config_file } = &node.sandboxing {
        return Ok(Err(RunError::NoSandbox {
            config: config_file.display().to_string(),
        }));
    }
    let account_dir = account
        .dir
        .as_deref()
        .with_context(|| format!("account {} has no directory on this node", account.name))?;
    let handoff = match handoff::choose(node, &project, &repo, from, handoff::WAIT).await? {
        Ok(handoff) => handoff,
        Err(error) => return Ok(Err(error)),
    };
    let id = Ulid::generate();
    let _exclusive = node.processes.exclusive(id).await;
    let checkout = node
        .data_dir
        .join("clones")
        .join(id.to_string())
        .join("checkout");
    let checkout = checkout
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", checkout.display()))?
        .to_owned();
    let session_id = Uuid::new_v4();
    let clone = node
        .store
        .add_clone(
            node.id,
            NewClone {
                id,
                project_id: project.id,
                repo_id: repo.id,
                account_id: account.id,
                mode,
                checkout,
                session: session_id.to_string(),
                unsandboxed: node.sandboxing == Sandboxing::Off,
                handoff,
            },
            |handle| format!("cloneyard/{}", handle.to_string().to_lowercase()),
        )
        .await?;
    match start(
        node,
        &clone,
        Path::new(&repo.path),
        start_point.as_deref(),
        Path::new(account_dir),
        session_id,
        prompt,
    )
    .await
    {
        Ok(()) => Ok(Ok(clone)),
        Err(reason) => {
            let reason = plain(&reason);
            tracing::warn!(handle = %clone.handle, reason, "clone did not start");
            node.tokens.revoke(id);
            node.store
                .set_clone_state(id, State::Error, Some(reason.clone()))
                .await?;
            Ok(Ok(Clone {
                state: State::Error,
                reason: Some(reason),
                ..clone
            }))
        }
    }
}

/// What a new clone runs on and in.
struct Picked {
    project: Project,
    repo: Repo,
    account: Account,
    /// The commit the clone's branch starts from, or `None` for the repo's `HEAD`.
    start_point: Option<String>,
}

/// The project and the repo that `clone.run` names, the account it names or the project's default one, and the commit of the branch the `branch` property names, or why a clone can't run there, such as an account the project doesn't allow.
async fn pick(
    node: &Node,
    project: String,
    repo: Option<String>,
    account: Option<String>,
) -> anyhow::Result<Result<Picked, RunError>> {
    let Some(project) = node
        .store
        .projects(node.id)
        .await?
        .into_iter()
        .find(|known| known.name == project)
    else {
        return Ok(Err(RunError::UnknownProject { name: project }));
    };
    let repo = match pick_repo(&project, repo) {
        Ok(repo) => repo.clone(),
        Err(error) => return Ok(Err(error)),
    };
    let properties = property::of_repo(node, &project.name, &repo.name).await?;
    let Some(account) =
        account.or_else(|| property::text(&properties, Key::Account).map(str::to_owned))
    else {
        return Ok(Err(RunError::NoAccount {
            project: project.name,
        }));
    };
    let Some(account) = node
        .store
        .accounts(node.id)
        .await?
        .into_iter()
        .find(|known| known.name == account)
    else {
        return Ok(Err(RunError::UnknownAccount { name: account }));
    };
    if let Some(allowed) = property::list(&properties, Key::AllowedAccounts)
        && !allowed.contains(&account.name)
    {
        return Ok(Err(RunError::AccountNotAllowed {
            project: project.name,
            account: account.name,
            allowed: allowed.to_vec(),
        }));
    }
    let start_point = match property::text(&properties, Key::Branch) {
        Some(branch) => match commit_of(Path::new(&repo.path), branch).await? {
            Some(commit) => Some(commit),
            None => {
                return Ok(Err(RunError::NoBranch {
                    repo: repo.name,
                    branch: branch.to_owned(),
                }));
            }
        },
        None => None,
    };
    Ok(Ok(Picked {
        project,
        repo,
        account,
        start_point,
    }))
}

/// The commit of the repo's local branch `branch`, or else of its remote-tracking one, if it has either; a shared clone sees only the repo's local branches, so the checkout starts from the commit.
async fn commit_of(repo: &Path, branch: &str) -> anyhow::Result<Option<String>> {
    for refs in ["refs/heads", "refs/remotes"] {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{refs}/{branch}^{{commit}}"))
            .stdin(Stdio::null())
            .output()
            .await
            .context("cannot run git")?;
        match output.status.code() {
            Some(0) => {
                return Ok(Some(
                    String::from_utf8_lossy(&output.stdout).trim().to_owned(),
                ));
            }
            Some(1) => {}
            _ => bail!(
                "cannot read branch {branch} of {}: git rev-parse failed ({}): {}",
                repo.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }
    Ok(None)
}

/// The repo of `project` named `name`, or its only one when no name is given.
fn pick_repo(project: &Project, name: Option<String>) -> Result<&Repo, RunError> {
    match (name, project.repos.as_slice()) {
        (Some(name), repos) => repos
            .iter()
            .find(|known| known.name == name)
            .ok_or_else(|| RunError::UnknownRepo {
                project: project.name.clone(),
                name,
            }),
        (None, [repo]) => Ok(repo),
        (None, []) => Err(RunError::NoRepo {
            project: project.name.clone(),
        }),
        (None, repos) => Err(RunError::SeveralRepos {
            project: project.name.clone(),
            repos: repos.iter().map(|repo| repo.name.clone()).collect(),
        }),
    }
}

/// Makes the checkout of a new clone, on a branch from `start_point` or the repo's `HEAD`, and starts `claude` in it on a new session, with `prompt`, when there is one, as its first message.
async fn start(
    node: &Arc<Node>,
    clone: &Clone,
    repo: &Path,
    start_point: Option<&str>,
    account_dir: &Path,
    session_id: Uuid,
    prompt: Option<String>,
) -> Result<(), String> {
    make_checkout(repo, Path::new(&clone.checkout), &clone.branch, start_point)
        .await
        .map_err(|error| format!("cannot create the checkout: {error:#}"))?;
    let session = Session::New(session_id);
    match clone.mode {
        Mode::Headless => {
            let sessions = vec![session_id.to_string()];
            let prompt = prompt.unwrap_or_default();
            spawn(node, clone, account_dir, session, prompt, sessions).await
        }
        Mode::Interactive => hold(node, clone, account_dir, session, prompt.as_deref()).await,
    }
}

/// Starts `claude` for a clone the daemon runs no process for, on its last session, with `message`, when there is one, as its first one.
async fn resume(node: &Arc<Node>, clone: &Clone, message: Option<String>) -> Result<(), String> {
    let account_dir = account_dir(node, clone).await?;
    let sessions: Vec<String> = clone
        .sessions
        .iter()
        .map(|session| session.provider_id.clone())
        .collect();
    let last = sessions
        .last()
        .ok_or_else(|| "it has no session to resume".to_owned())?;
    let account_dir = Path::new(&account_dir);
    let session = Session::Resume(last);
    match clone.mode {
        Mode::Headless => {
            let message = message.unwrap_or_default();
            spawn(node, clone, account_dir, session, message, sessions.clone()).await
        }
        Mode::Interactive => hold(node, clone, account_dir, session, message.as_deref()).await,
    }
}

/// The directory on this node of the clone's account.
pub(crate) async fn account_dir(node: &Node, clone: &Clone) -> Result<String, String> {
    node.store
        .accounts(node.id)
        .await
        .map_err(|error| format!("cannot read the accounts: {error:#}"))?
        .into_iter()
        .find(|account| account.name == clone.account)
        .and_then(|account| account.dir)
        .ok_or_else(|| format!("account {} has no directory on this node", clone.account))
}

/// The `PATH` that looks in `bin` before the directories of the `inherited` one.
fn path_from(bin: &Path, inherited: Option<OsString>) -> Result<OsString, String> {
    let inherited = inherited.unwrap_or_else(|| "/usr/bin:/bin".into());
    env::join_paths(iter::once(bin.to_owned()).chain(env::split_paths(&inherited)))
        .map_err(|error| format!("cannot put {} on the PATH: {error}", bin.display()))
}

/// Marks the clone's checkout as trusted, without which Claude Code leaves out the repo's `allow` list, and gives `claude` in it, with its spool, `cy` on its `PATH` and its telemetry, in the sandbox, which reads the files `written` for it, unless the clone is unsandboxed, the clone's directory and its telemetry token.
async fn prepare<'a>(
    node: &Node,
    clone: &'a Clone,
    account_dir: &Path,
    written: &Written,
    mut claude: Command,
) -> Result<(Command, &'a Path, String), String> {
    let checkout = Path::new(&clone.checkout);
    let clone_dir = checkout
        .parent()
        .ok_or_else(|| format!("{} has no parent", checkout.display()))?;
    // Claude Code knows a folder by its path without symlinks, as `getcwd` gives it.
    let folder = fs::canonicalize(checkout)
        .map_err(|error| format!("cannot resolve {}: {error}", clone.checkout))?;
    config::trust(account_dir, &folder.to_string_lossy())
        .map_err(|error| format!("cannot trust the checkout: {error:#}"))?;
    claude
        .current_dir(checkout)
        .env(spool::VARIABLE, spool::dir(clone_dir))
        .env(
            "PATH",
            path_from(&paths::bin(&node.data_dir), env::var_os("PATH"))?,
        );
    let token = node.tokens.issue(clone.id);
    telemetry::send_events(&mut claude, node.telemetry_port, &token);
    if clone.unsandboxed {
        return Ok((claude, clone_dir, token));
    }
    let objects = sandbox::borrowed_objects(node, clone)
        .await
        .map_err(|error| format!("cannot sandbox the clone: {error:#}"))?;
    let mut read = written.files();
    read.push(objects);
    let command = sandbox::enter(node, clone_dir, account_dir, &read, claude).await?;
    Ok((command, clone_dir, token))
}

/// The clone's briefing, written anew from the rules as they are now, and its repo's last scan.
async fn briefing(node: &Node, clone: &Clone) -> Result<Written, String> {
    rules::write_briefing(node, clone)
        .await
        .map_err(|error| format!("cannot write its briefing: {error:#}"))
}

/// Starts a headless `claude` on `session`, with `message` as its first one.
async fn spawn(
    node: &Arc<Node>,
    clone: &Clone,
    account_dir: &Path,
    session: Session<'_>,
    message: String,
    sessions: Vec<String>,
) -> Result<(), String> {
    let written = briefing(node, clone).await?;
    let settings = provider::settings(&node.program, !clone.unsandboxed, written.scan.as_slice());
    let claude = headless::command(account_dir, session, &settings, &written.briefing);
    let (mut command, clone_dir, _) = prepare(node, clone, account_dir, &written, claude).await?;
    node.spools
        .watch(clone.id, clone_dir)
        .map_err(|error| format!("cannot set up the spool: {error:#}"))?;
    let child = match command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            node.spools.unwatch(&node.store, clone.id).await;
            return Err(format!("cannot start claude: {error}"));
        }
    };
    tracing::info!(handle = %clone.handle, checkout = clone.checkout, "clone started");
    process::watch(node, clone.id, clone.handle, child, message, sessions);
    Ok(())
}

/// Starts an interactive `claude` on `session` in a holder, with `prompt`, when there is one, as its first message, once the holder greets on its socket.
async fn hold(
    node: &Arc<Node>,
    clone: &Clone,
    account_dir: &Path,
    session: Session<'_>,
    prompt: Option<&str>,
) -> Result<(), String> {
    let holders = paths::holders(&node.runtime_dir);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&holders)
        .map_err(|error| format!("cannot create {}: {error}", holders.display()))?;
    let written = briefing(node, clone).await?;
    let settings = provider::settings(&node.program, !clone.unsandboxed, written.scan.as_slice());
    let claude = interactive::command(account_dir, session, &settings, &written.briefing, prompt);
    let (claude, clone_dir, token) = prepare(node, clone, account_dir, &written, claude).await?;
    let files = paths::holder(&node.runtime_dir, clone.handle);
    adoption::keep_token(&files.token, &token).map_err(|error| format!("{error:#}"))?;
    let holder = cloneyard_holder::command(
        &scope::daemon_binary(),
        &files.socket,
        &spool::dir(clone_dir),
        &files.exit,
        TERMINAL,
        claude.as_std(),
    );
    match fs::remove_file(&files.exit) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot remove {}: {error}", files.exit.display())),
    }
    let mut holder = Command::from(node.holders().await.start(clone.handle, holder));
    let log = File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&files.log)
        .map_err(|error| format!("cannot create {}: {error}", files.log.display()))?;
    node.spools
        .watch(clone.id, clone_dir)
        .map_err(|error| format!("cannot set up the spool: {error:#}"))?;
    // No process group of its own, as the holder starts a session, which a group leader can't.
    let started = match holder
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
    {
        Ok(mut child) => match listening(&mut child, &files).await {
            Ok(()) => Ok(child),
            Err(reason) => Err(reason),
        },
        Err(error) => Err(format!("cannot start the holder: {error}")),
    };
    let token = files.token.clone();
    let mut child = match started {
        Ok(child) => child,
        Err(reason) => {
            let _ = fs::remove_file(&token);
            node.spools.unwatch(&node.store, clone.id).await;
            return Err(reason);
        }
    };
    let socket = files.socket.clone();
    // The child is still unreaped here, so its pid can't name another process yet.
    if let Err(reason) = child
        .id()
        .ok_or_else(|| "the holder ended at once".to_owned())
        .and_then(|pid| process::watch_holder(node, clone.id, clone.handle, pid, files))
    {
        // SIGTERM, as the holder passes it on to `claude`, which leads a session of its own.
        if let Some(group) = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(Pid::from_raw)
        {
            process::signal(group, Signal::TERM);
        }
        let _ = child.wait().await;
        let _ = fs::remove_file(&token);
        node.spools.unwatch(&node.store, clone.id).await;
        return Err(reason);
    }
    tracing::info!(handle = %clone.handle, checkout = clone.checkout, socket = %socket.display(), "clone started");
    Ok(())
}

/// Waits until the holder greets on its socket, or ends it and gives why it didn't start: the last line of its log, when it wrote one.
async fn listening(holder: &mut Child, files: &paths::Holder) -> Result<(), String> {
    let deadline = Instant::now() + HOLDER_START;
    loop {
        if cloneyard_holder::connect(&files.socket).await.is_ok() {
            return Ok(());
        }
        if !matches!(holder.try_wait(), Ok(None)) || Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(HOLDER_POLL).await;
    }
    let _ = holder.start_kill();
    if let Some(group) = holder
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(Pid::from_raw)
    {
        process::signal(group, Signal::KILL);
    }
    let _ = holder.wait().await;
    Err(match process::last_line(&files.log) {
        Some(line) => format!(
            "cannot start the holder: {}",
            line.trim_start_matches("error: ")
        ),
        None => format!(
            "the holder did not listen within {} s",
            HOLDER_START.as_secs()
        ),
    })
}

/// A `git clone --shared` of `repo` at `checkout`, on a new branch `branch` from commit `start_point` or the repo's `HEAD`; git runs there only before the agent does.
async fn make_checkout(
    repo: &Path,
    checkout: &Path,
    branch: &str,
    start_point: Option<&str>,
) -> anyhow::Result<()> {
    let dir = checkout
        .parent()
        .with_context(|| format!("{} has no parent", checkout.display()))?;
    if let Some(clones) = dir.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(clones)
            .with_context(|| format!("cannot create {}", clones.display()))?;
    }
    DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let mut clone = vec![
        OsStr::new("clone"),
        OsStr::new("--shared"),
        OsStr::new("--quiet"),
    ];
    if start_point.is_some() {
        clone.push(OsStr::new("--no-checkout"));
    }
    clone.extend([OsStr::new("--"), repo.as_os_str(), checkout.as_os_str()]);
    git(&clone).await?;
    let mut switch = vec![
        OsStr::new("-C"),
        checkout.as_os_str(),
        OsStr::new("switch"),
        OsStr::new("--quiet"),
        OsStr::new("--create"),
        OsStr::new(branch),
    ];
    switch.extend(start_point.map(OsStr::new));
    git(&switch).await
}

async fn git(args: &[&OsStr]) -> anyhow::Result<()> {
    let output = Command::new("git")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .context("cannot run git")?;
    if !output.status.success() {
        let shown: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        bail!(
            "git {} failed ({}): {}",
            shown.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) async fn list(node: &Node) -> anyhow::Result<ListResult> {
    Ok(ListResult {
        clones: node.store.clones(node.id).await?,
    })
}

pub(crate) async fn show(
    node: &Node,
    params: HandleParams,
) -> anyhow::Result<Result<Clone, ShowError>> {
    let HandleParams { handle } = params;
    Ok(node
        .store
        .clone_by_handle(node.id, handle)
        .await?
        .ok_or(ShowError::UnknownClone { handle }))
}

/// The last `limit` hook events of a clone, oldest first.
pub(crate) async fn events(
    node: &Node,
    params: EventsParams,
) -> anyhow::Result<Result<EventsResult, EventsError>> {
    let EventsParams { handle, limit } = params;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(EventsError::UnknownClone { handle }));
    };
    Ok(Ok(EventsResult {
        events: node.store.hook_events(clone.id, limit).await?,
    }))
}

/// Starts a clone's next turn with a message, which goes to its process, as a paste into the terminal of an interactive one, or to a new one on its last session when the daemon runs none, and gives the clone as its turn starts.
pub(crate) async fn send(
    node: &Arc<Node>,
    params: SendParams,
) -> anyhow::Result<Result<Clone, SendError>> {
    let SendParams { handle, message } = params;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(SendError::UnknownClone { handle }));
    };
    let _exclusive = node.processes.exclusive(clone.id).await;
    if let Err(state) = node.store.start_turn(clone.id).await? {
        return Ok(Err(if state.in_turn() {
            SendError::Busy { handle, state }
        } else {
            SendError::Ended { handle, state }
        }));
    }
    let mut started = Clone {
        state: State::Working,
        reason: None,
        ..clone
    };
    if node.processes.send(started.id, &message, GRACE).await {
        return Ok(Ok(started));
    }
    // A process that ended just now may have cut the turn.
    if let Err(state) = node.store.start_turn(started.id).await?
        && state != State::Working
    {
        started.state = state;
        return Ok(Ok(started));
    }
    if let Err(reason) = resume(node, &started, Some(message)).await {
        let reason = plain(&reason);
        tracing::warn!(%handle, reason, "clone did not start again");
        node.tokens.revoke(started.id);
        node.store
            .set_clone_state(started.id, State::Error, Some(reason.clone()))
            .await?;
        started.state = State::Error;
        started.reason = Some(reason);
    }
    Ok(Ok(started))
}

/// Attaches a terminal to an interactive clone: starts its holder again on its last session when the daemon runs none, attaches to it at the terminal's size, and gives the clone with what carries the terminal's bytes between the connection and the holder once the response is out.
pub(crate) async fn attach(
    node: &Arc<Node>,
    params: TerminalParams,
) -> anyhow::Result<Result<(Clone, Upgrade), AttachError>> {
    let TerminalParams { handle, cols, rows } = params;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(AttachError::UnknownClone { handle }));
    };
    if clone.mode != Mode::Interactive {
        return Ok(Err(AttachError::NotInteractive { handle }));
    }
    // Held only until the bridge starts, so a stop or a message never waits on an attached terminal.
    let exclusive = node.processes.exclusive(clone.id).await;
    let clone = node
        .store
        .clone_by_handle(node.id, handle)
        .await?
        .with_context(|| format!("no clone {handle}"))?;
    if clone.state.ended() {
        return Ok(Err(AttachError::Ended {
            handle,
            state: clone.state,
        }));
    }
    let socket = if let Some(socket) = node.processes.socket(clone.id) {
        socket
    } else {
        if let Err(reason) = resume(node, &clone, None).await {
            let reason = plain(&reason);
            tracing::warn!(%handle, reason, "clone did not start again");
            node.tokens.revoke(clone.id);
            node.store
                .set_clone_state(clone.id, State::Error, Some(reason.clone()))
                .await?;
            return Ok(Err(AttachError::NotStarted { handle, reason }));
        }
        paths::holder(&node.runtime_dir, handle).socket
    };
    let (from_holder, to_holder) = cloneyard_holder::connect(&socket)
        .await?
        .attach(Size { cols, rows })
        .await?;
    drop(exclusive);
    let clone = node
        .store
        .clone_by_handle(node.id, handle)
        .await?
        .with_context(|| format!("no clone {handle}"))?;
    Ok(Ok((
        clone,
        Upgrade::new(move |terminal| bridge(terminal, from_holder, to_holder)),
    )))
}

/// Carries bytes between an attached terminal and the holder until either side closes, then closes the other.
async fn bridge(
    terminal: Connection,
    mut from_holder: impl AsyncRead + Unpin,
    mut to_holder: impl AsyncWrite + Unpin,
) {
    let Connection {
        reader: mut from_terminal,
        writer: mut to_terminal,
    } = terminal;
    tokio::select! {
        _ = tokio::io::copy(&mut from_terminal, &mut to_holder) => {}
        _ = tokio::io::copy(&mut from_holder, &mut to_terminal) => {}
    }
    let _ = to_holder.shutdown().await;
    let _ = to_terminal.shutdown().await;
}

/// Gives the terminal of an interactive clone a new size.
pub(crate) async fn resize(
    node: &Node,
    params: TerminalParams,
) -> anyhow::Result<Result<(), ResizeError>> {
    let TerminalParams { handle, cols, rows } = params;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(ResizeError::UnknownClone { handle }));
    };
    if clone.mode != Mode::Interactive {
        return Ok(Err(ResizeError::NotInteractive { handle }));
    }
    if clone.state.ended() {
        return Ok(Err(ResizeError::Ended {
            handle,
            state: clone.state,
        }));
    }
    let Some(socket) = node.processes.socket(clone.id) else {
        return Ok(Err(ResizeError::NotRunning {
            handle,
            state: clone.state,
        }));
    };
    cloneyard_holder::connect(&socket)
        .await?
        .resize(Size { cols, rows })
        .await?;
    Ok(Ok(()))
}

/// Ends a clone for good and gives it back `stopped`: with its processes, when the daemon runs any for it.
pub(crate) async fn stop(
    node: &Node,
    params: HandleParams,
) -> anyhow::Result<Result<Clone, StopError>> {
    let HandleParams { handle } = params;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(StopError::UnknownClone { handle }));
    };
    let _exclusive = node.processes.exclusive(clone.id).await;
    let clone = node
        .store
        .clone_by_handle(node.id, handle)
        .await?
        .with_context(|| format!("no clone {handle}"))?;
    if clone.state.ended() {
        return Ok(Err(StopError::NotRunning {
            handle,
            state: clone.state,
        }));
    }
    if !node.processes.stop(clone.id, GRACE).await {
        node.store
            .set_clone_state(clone.id, State::Stopped, None)
            .await?;
    }
    node.store
        .clone_by_handle(node.id, handle)
        .await?
        .with_context(|| format!("no clone {handle}"))
        .map(Ok)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;

    use cloneyard_api::account::Provider;
    use cloneyard_api::clone::{
        self, Attach, AttachError, Clone, Events, EventsError, EventsParams, Handle, HandleParams,
        List, Mode, Resize, ResizeError, Run, RunError, RunParams, SendError, SendParams, Show,
        ShowError, State, Stop, StopError, TerminalParams,
    };
    use cloneyard_api::property::{Key, Value};
    use cloneyard_rpc::ClientError;
    use cloneyard_store::{NewClone, NewHookEvent};
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{commit_of, make_checkout, path_from};
    use crate::node::Node;
    use crate::paths;
    use crate::router::tests::{connect, new_repo, open_node};
    use crate::sandbox::{Sandboxing, objects_of};
    use crate::spool::tests::add_clone_in;

    #[test]
    fn the_path_of_a_clone_starts_with_the_directory_of_cy_also_without_an_inherited_one() {
        let paths = [Some("/opt/bin:/usr/bin".into()), None]
            .map(|inherited| path_from(Path::new("/data/bin"), inherited).unwrap());

        assert_eq!(
            paths,
            ["/data/bin:/opt/bin:/usr/bin", "/data/bin:/usr/bin:/bin"]
        );
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// A git repo at `path` with one commit on `main`.
    fn repo(path: &Path) -> PathBuf {
        fs::create_dir_all(path).unwrap();
        git(path, &["init", "--quiet", "--initial-branch=main"]);
        fs::write(path.join("README.md"), "app\n").unwrap();
        git(path, &["add", "README.md"]);
        git(path, &["commit", "--quiet", "-m", "first"]);
        fs::canonicalize(path).unwrap()
    }

    async fn with_clone(node: &Node, state: State) -> Clone {
        with_clone_in(node, state, Mode::Headless).await
    }

    async fn with_clone_in(node: &Node, state: State, mode: Mode) -> Clone {
        let project = node
            .store
            .add_project(node.id, "app", Some(new_repo("app", "/code/app")))
            .await
            .unwrap()
            .unwrap();
        let account = node
            .store
            .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        let clone = node
            .store
            .add_clone(
                node.id,
                NewClone {
                    id: Ulid::generate(),
                    project_id: project.id,
                    repo_id: project.repos[0].id,
                    account_id: account.id,
                    mode,
                    checkout: "/data/clones/x/checkout".to_owned(),
                    session: "s1".to_owned(),
                    unsandboxed: false,
                    handoff: None,
                },
                |handle| format!("branch-{handle}"),
            )
            .await
            .unwrap();
        node.store
            .set_clone_state(clone.id, state, None)
            .await
            .unwrap();
        Clone { state, ..clone }
    }

    fn params(project: &str, account: &str) -> RunParams {
        RunParams {
            project: project.to_owned(),
            repo: None,
            account: Some(account.to_owned()),
            mode: Mode::Headless,
            prompt: Some("Say pong".to_owned()),
            from: None,
        }
    }

    #[tokio::test]
    async fn run_refuses_a_headless_clone_without_a_prompt_and_records_none() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let mut client = connect(Arc::clone(&node));

        let result = client
            .request::<Run>(RunParams {
                prompt: None,
                ..params("app", "personal")
            })
            .await;

        assert!(
            matches!(
                &result,
                Err(ClientError::Method(RunError::NoPrompt {
                    mode: Mode::Headless
                }))
            ),
            "{result:?}"
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    #[tokio::test]
    async fn run_names_the_project_or_the_account_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        node.store
            .add_project(node.id, "app", Some(new_repo("app", "/code/app")))
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(node);

        let mut errors = Vec::new();
        for params in [params("web", "personal"), params("app", "personal")] {
            match client.request::<Run>(params).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of clone.run, got {other:?}"),
            }
        }

        assert_eq!(
            errors,
            [
                RunError::UnknownProject {
                    name: "web".to_owned()
                },
                RunError::UnknownAccount {
                    name: "personal".to_owned()
                },
            ]
        );
    }

    #[tokio::test]
    async fn run_refuses_a_project_without_a_repo_and_records_no_clone() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        node.store
            .add_project(node.id, "crm", None)
            .await
            .unwrap()
            .unwrap();
        node.store
            .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(Arc::clone(&node));

        let result = client.request::<Run>(params("crm", "personal")).await;

        assert!(
            matches!(
                &result,
                Err(ClientError::Method(RunError::NoRepo { project })) if project == "crm"
            ),
            "{result:?}"
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    #[tokio::test]
    async fn run_refuses_a_repo_the_project_does_not_have_and_needs_one_in_a_project_with_several()
    {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        node.store
            .add_project(node.id, "crm", None)
            .await
            .unwrap()
            .unwrap();
        for name in ["crm-frontend", "crm-backend"] {
            node.store
                .add_repo(node.id, "crm", new_repo(name, &format!("/code/{name}")))
                .await
                .unwrap()
                .unwrap();
        }
        node.store
            .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(Arc::clone(&node));

        let mut errors = Vec::new();
        for repo in [Some("web"), None] {
            let params = RunParams {
                repo: repo.map(str::to_owned),
                ..params("crm", "personal")
            };
            match client.request::<Run>(params).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of clone.run, got {other:?}"),
            }
        }

        assert_eq!(
            errors,
            [
                RunError::UnknownRepo {
                    project: "crm".to_owned(),
                    name: "web".to_owned()
                },
                RunError::SeveralRepos {
                    project: "crm".to_owned(),
                    repos: vec!["crm-backend".to_owned(), "crm-frontend".to_owned()]
                },
            ]
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    #[tokio::test]
    async fn run_refuses_on_a_kernel_without_landlock_and_records_no_clone() {
        let dir = TempDir::new().unwrap();
        let node = Arc::new(
            Node::open(
                dir.path(),
                &dir.path().join("run"),
                Sandboxing::Unavailable {
                    config_file: PathBuf::from("/home/me/.config/cloneyard/node.toml"),
                },
                0,
            )
            .await
            .unwrap(),
        );
        node.store
            .add_project(node.id, "app", Some(new_repo("app", "/code/app")))
            .await
            .unwrap()
            .unwrap();
        node.store
            .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(Arc::clone(&node));

        let result = client.request::<Run>(params("app", "personal")).await;

        assert!(
            matches!(
                &result,
                Err(ClientError::Method(RunError::NoSandbox { config }))
                    if config == "/home/me/.config/cloneyard/node.toml"
            ),
            "{result:?}"
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    /// A node with project `app`, whose repo `app` is no repo, and accounts `personal` and `work`.
    async fn with_app_and_accounts(dir: &TempDir) -> Arc<Node> {
        let node = open_node(dir).await;
        node.store
            .add_project(node.id, "app", Some(new_repo("app", "/code/app")))
            .await
            .unwrap()
            .unwrap();
        for name in ["personal", "work"] {
            node.store
                .add_account(
                    node.id,
                    name,
                    Provider::ClaudeCode,
                    &format!("/data/{name}"),
                )
                .await
                .unwrap()
                .unwrap();
        }
        node
    }

    async fn set_account(node: &Node, project: Option<&str>, name: &str) {
        node.store
            .set_property(
                project.map(str::to_owned),
                None,
                Key::Account,
                Value::Text(name.to_owned()),
            )
            .await
            .unwrap()
            .unwrap();
    }

    fn without_account() -> RunParams {
        RunParams {
            account: None,
            ..params("app", "")
        }
    }

    #[tokio::test]
    async fn run_without_an_account_takes_the_default_of_the_profile_and_the_projects_over_it() {
        let dir = TempDir::new().unwrap();
        let node = with_app_and_accounts(&dir).await;
        let mut client = connect(Arc::clone(&node));
        set_account(&node, None, "personal").await;

        let profiles = client.request::<Run>(without_account()).await.unwrap();
        set_account(&node, Some("app"), "work").await;
        let projects = client.request::<Run>(without_account()).await.unwrap();
        let named = client
            .request::<Run>(params("app", "personal"))
            .await
            .unwrap();

        assert_eq!(
            [profiles, projects, named].map(|clone| clone.account),
            ["personal", "work", "personal"]
        );
    }

    #[tokio::test]
    async fn run_without_an_account_or_a_default_one_refuses_and_records_no_clone() {
        let dir = TempDir::new().unwrap();
        let node = with_app_and_accounts(&dir).await;
        let mut client = connect(Arc::clone(&node));

        let result = client.request::<Run>(without_account()).await;

        assert!(
            matches!(
                &result,
                Err(ClientError::Method(RunError::NoAccount { project })) if project == "app"
            ),
            "{result:?}"
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    #[tokio::test]
    async fn run_refuses_an_account_named_or_default_that_the_project_does_not_allow_and_records_no_clone()
     {
        let dir = TempDir::new().unwrap();
        let node = with_app_and_accounts(&dir).await;
        node.store
            .set_property(
                Some("app".to_owned()),
                None,
                Key::AllowedAccounts,
                Value::List(vec!["personal".to_owned()]),
            )
            .await
            .unwrap()
            .unwrap();
        set_account(&node, None, "work").await;
        let mut client = connect(Arc::clone(&node));

        let mut errors = Vec::new();
        for params in [params("app", "work"), without_account()] {
            match client.request::<Run>(params).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of clone.run, got {other:?}"),
            }
        }

        let refused = RunError::AccountNotAllowed {
            project: "app".to_owned(),
            account: "work".to_owned(),
            allowed: vec!["personal".to_owned()],
        };
        assert_eq!(errors, [refused.clone(), refused]);
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
        let allowed = client
            .request::<Run>(params("app", "personal"))
            .await
            .unwrap();
        assert_eq!(allowed.account, "personal");
    }

    #[tokio::test]
    async fn run_names_a_default_account_that_no_account_has() {
        let dir = TempDir::new().unwrap();
        let node = with_app_and_accounts(&dir).await;
        let database = rusqlite::Connection::open(paths::database(dir.path())).unwrap();
        database
            .execute(
                "INSERT INTO property (id, key, value) \
                 VALUES ('01K9Z3V6Y8Q2N5M7P4R1T0W3Y0', 'account', 'gone')",
                [],
            )
            .unwrap();
        let mut client = connect(Arc::clone(&node));

        let result = client.request::<Run>(without_account()).await;

        assert!(
            matches!(
                &result,
                Err(ClientError::Method(RunError::UnknownAccount { name })) if name == "gone"
            ),
            "{result:?}"
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    #[tokio::test]
    async fn show_and_list_give_the_clones_and_show_names_a_handle_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = with_clone(&node, State::Done).await;
        let mut client = connect(node);

        let shown = client
            .request::<Show>(HandleParams {
                handle: clone.handle,
            })
            .await
            .unwrap();
        let listed = client.request::<List>(()).await.unwrap().clones;
        let unknown = client
            .request::<Show>(HandleParams {
                handle: Handle::new(2),
            })
            .await;

        assert_eq!(shown, clone);
        assert_eq!(listed, [clone]);
        assert!(
            matches!(
                unknown,
                Err(ClientError::Method(ShowError::UnknownClone { handle })) if handle == Handle::new(2)
            ),
            "{unknown:?}"
        );
    }

    #[tokio::test]
    async fn stop_refuses_a_clone_that_is_not_working_and_names_a_handle_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = with_clone(&node, State::Done).await;
        let mut client = connect(node);

        let mut errors = Vec::new();
        for handle in [clone.handle, Handle::new(2)] {
            match client.request::<Stop>(HandleParams { handle }).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of clone.stop, got {other:?}"),
            }
        }

        assert_eq!(
            errors,
            [
                StopError::NotRunning {
                    handle: clone.handle,
                    state: State::Done
                },
                StopError::UnknownClone {
                    handle: Handle::new(2)
                },
            ]
        );
    }

    #[tokio::test]
    async fn send_refuses_a_clone_in_a_turn_or_one_that_has_ended_and_names_a_handle_it_does_not_know()
     {
        let mut errors = Vec::new();
        for state in [State::Working, State::Blocked, State::Stopped, State::Done] {
            let dir = TempDir::new().unwrap();
            let node = open_node(&dir).await;
            let clone = with_clone(&node, state).await;
            let mut client = connect(Arc::clone(&node));
            for handle in [clone.handle, Handle::new(2)] {
                let params = SendParams {
                    handle,
                    message: "And again".to_owned(),
                };
                match client.request::<clone::Send>(params).await {
                    Err(ClientError::Method(error)) => errors.push(error),
                    other => panic!("expected an error of clone.send, got {other:?}"),
                }
            }
            let kept = node.store.clones(node.id).await.unwrap();
            assert_eq!(kept[0].state, state);
        }

        let handle = Handle::new(1);
        let unknown = SendError::UnknownClone {
            handle: Handle::new(2),
        };
        assert_eq!(
            errors,
            [
                SendError::Busy {
                    handle,
                    state: State::Working
                },
                unknown.clone(),
                SendError::Busy {
                    handle,
                    state: State::Blocked
                },
                unknown.clone(),
                SendError::Ended {
                    handle,
                    state: State::Stopped
                },
                unknown.clone(),
                SendError::Ended {
                    handle,
                    state: State::Done
                },
                unknown,
            ]
        );
    }

    #[tokio::test]
    async fn send_gives_a_clone_that_does_not_start_again_as_error_with_the_reason() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = with_clone(&node, State::Idle).await;
        let mut client = connect(Arc::clone(&node));

        let sent = client
            .request::<clone::Send>(SendParams {
                handle: clone.handle,
                message: "And again".to_owned(),
            })
            .await
            .unwrap();

        let kept = node.store.clones(node.id).await.unwrap();
        assert_eq!(sent.state, State::Error);
        assert_eq!(
            sent.reason.as_deref(),
            Some("cannot resolve /data/clones/x/checkout: No such file or directory (os error 2)")
        );
        assert_eq!(kept, [sent]);
    }

    fn terminal(handle: Handle) -> TerminalParams {
        TerminalParams {
            handle,
            cols: 100,
            rows: 30,
        }
    }

    #[tokio::test]
    async fn attach_and_resize_refuse_an_unknown_a_headless_and_an_ended_clone() {
        let mut errors = Vec::new();
        for (mode, state) in [
            (Mode::Headless, State::Idle),
            (Mode::Interactive, State::Stopped),
            (Mode::Interactive, State::Done),
        ] {
            let dir = TempDir::new().unwrap();
            let node = open_node(&dir).await;
            let clone = with_clone_in(&node, state, mode).await;
            let mut client = connect(node);
            for handle in [clone.handle, Handle::new(2)] {
                let attached = client.request::<Attach>(terminal(handle)).await;
                let resized = client.request::<Resize>(terminal(handle)).await;
                match (attached, resized) {
                    (Err(ClientError::Method(attach)), Err(ClientError::Method(resize))) => {
                        errors.push((attach, resize));
                    }
                    other => panic!("expected errors, got {other:?}"),
                }
            }
        }

        let handle = Handle::new(1);
        let unknown = (
            AttachError::UnknownClone {
                handle: Handle::new(2),
            },
            ResizeError::UnknownClone {
                handle: Handle::new(2),
            },
        );
        let ended = |state| {
            (
                AttachError::Ended { handle, state },
                ResizeError::Ended { handle, state },
            )
        };
        assert_eq!(
            errors,
            [
                (
                    AttachError::NotInteractive { handle },
                    ResizeError::NotInteractive { handle }
                ),
                unknown.clone(),
                ended(State::Stopped),
                unknown.clone(),
                ended(State::Done),
                unknown,
            ]
        );
    }

    #[tokio::test]
    async fn attach_gives_a_clone_that_does_not_start_again_as_error_with_the_reason() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = with_clone_in(&node, State::Idle, Mode::Interactive).await;
        let mut client = connect(Arc::clone(&node));

        let attached = client.request::<Attach>(terminal(clone.handle)).await;

        let reason =
            "cannot resolve /data/clones/x/checkout: No such file or directory (os error 2)";
        let kept = node.store.clones(node.id).await.unwrap().remove(0);
        assert!(
            matches!(
                &attached,
                Err(ClientError::Method(AttachError::NotStarted { handle, reason: given }))
                    if *handle == clone.handle && given == reason
            ),
            "{attached:?}"
        );
        assert_eq!(
            (kept.state, kept.reason.as_deref()),
            (State::Error, Some(reason))
        );
    }

    #[tokio::test]
    async fn run_gives_and_keeps_the_reason_without_control_characters() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let repo = new_repo("app", "/code/\u{1b}[31mapp\u{7}");
        node.store
            .add_project(node.id, "app", Some(repo))
            .await
            .unwrap()
            .unwrap();
        node.store
            .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(Arc::clone(&node));

        let clone = client
            .request::<Run>(params("app", "personal"))
            .await
            .unwrap();

        let reason = clone.reason.clone().unwrap();
        assert!(
            reason.starts_with(
                "cannot create the checkout: git clone --shared --quiet -- /code/ [31mapp /"
            ),
            "{reason:?}"
        );
        assert!(!reason.contains(char::is_control), "{reason:?}");
        assert_eq!(node.store.clones(node.id).await.unwrap(), [clone]);
    }

    /// An idle clone in `mode` of a repo that is gone from a path with escape sequences and a bell.
    async fn with_escapes_in_its_repos_path(dir: &TempDir, mode: Mode) -> (Arc<Node>, Clone) {
        let node = open_node(dir).await;
        let account = dir.path().join("personal");
        fs::create_dir(&account).unwrap();
        node.store
            .add_account(
                node.id,
                "personal",
                Provider::ClaudeCode,
                account.to_str().unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let repo = new_repo("app", "/code/\u{1b}]0;planted\u{7}\u{1b}[31mred");
        node.store
            .add_project(node.id, "app", Some(repo))
            .await
            .unwrap()
            .unwrap();
        let (clone, _) = add_clone_in(&node, dir.path(), "s1", mode).await;
        fs::create_dir_all(&clone.checkout).unwrap();
        node.store
            .set_clone_state(clone.id, State::Idle, None)
            .await
            .unwrap();
        (node, clone)
    }

    /// Whether `reason` names the path of that repo, before what git says in the user's language, and holds no control character.
    fn names_the_repo_plain(reason: Option<&str>) -> bool {
        reason.is_some_and(|reason| {
            reason.starts_with(
                "cannot sandbox the clone: cannot find the objects of /code/ ]0;planted [31mred: ",
            ) && !reason.contains(char::is_control)
        })
    }

    #[tokio::test]
    async fn send_gives_and_keeps_the_reason_without_control_characters() {
        let dir = TempDir::new().unwrap();
        let (node, clone) = with_escapes_in_its_repos_path(&dir, Mode::Headless).await;
        let mut client = connect(Arc::clone(&node));

        let sent = client
            .request::<clone::Send>(SendParams {
                handle: clone.handle,
                message: "And again".to_owned(),
            })
            .await
            .unwrap();

        assert!(names_the_repo_plain(sent.reason.as_deref()), "{sent:?}");
        assert_eq!(node.store.clones(node.id).await.unwrap(), [sent]);
    }

    #[tokio::test]
    async fn attach_gives_and_keeps_the_reason_without_control_characters() {
        let dir = TempDir::new().unwrap();
        let (node, clone) = with_escapes_in_its_repos_path(&dir, Mode::Interactive).await;
        let mut client = connect(Arc::clone(&node));

        let attached = client.request::<Attach>(terminal(clone.handle)).await;

        let kept = node.store.clones(node.id).await.unwrap().remove(0);
        assert!(
            matches!(
                &attached,
                Err(ClientError::Method(AttachError::NotStarted { reason, .. }))
                    if kept.reason.as_ref() == Some(reason)
            ),
            "{attached:?}"
        );
        assert!(names_the_repo_plain(kept.reason.as_deref()), "{kept:?}");
    }

    #[tokio::test]
    async fn resize_refuses_an_interactive_clone_without_a_process() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = with_clone_in(&node, State::Idle, Mode::Interactive).await;
        let mut client = connect(node);

        let resized = client.request::<Resize>(terminal(clone.handle)).await;

        assert!(
            matches!(
                resized,
                Err(ClientError::Method(ResizeError::NotRunning {
                    handle,
                    state: State::Idle
                })) if handle == clone.handle
            ),
            "{resized:?}"
        );
    }

    #[tokio::test]
    async fn events_gives_a_clones_last_hook_events_and_names_a_handle_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = with_clone(&node, State::Done).await;
        for (file, hook) in [("1", "SessionStart"), ("2", "PreToolUse"), ("3", "Stop")] {
            node.store
                .add_hook_event(NewHookEvent {
                    clone_id: clone.id,
                    session: "s1".to_owned(),
                    hook: hook.to_owned(),
                    tool: None,
                    tool_use_id: None,
                    command: None,
                    path: None,
                    at: 1,
                    file: file.to_owned(),
                    payload: "{}".to_owned(),
                    state: None,
                    hands_off: false,
                })
                .await
                .unwrap()
                .unwrap();
        }
        let mut client = connect(node);

        let events = client
            .request::<Events>(EventsParams {
                handle: clone.handle,
                limit: 2,
            })
            .await
            .unwrap()
            .events;
        let unknown = client
            .request::<Events>(EventsParams {
                handle: Handle::new(2),
                limit: 2,
            })
            .await;

        let hooks: Vec<&str> = events.iter().map(|event| event.hook.as_str()).collect();
        assert_eq!(hooks, ["PreToolUse", "Stop"]);
        assert!(
            matches!(
                unknown,
                Err(ClientError::Method(EventsError::UnknownClone { handle })) if handle == Handle::new(2)
            ),
            "{unknown:?}"
        );
    }

    #[tokio::test]
    async fn stop_ends_a_clone_without_a_process_at_once_and_refuses_one_that_has_ended() {
        let mut stopped = Vec::new();
        for state in [State::Idle, State::Error, State::Stopped, State::Done] {
            let dir = TempDir::new().unwrap();
            let node = open_node(&dir).await;
            let clone = with_clone(&node, state).await;
            let mut client = connect(Arc::clone(&node));
            let handle = clone.handle;

            let result = client.request::<Stop>(HandleParams { handle }).await;

            let kept = node.store.clones(node.id).await.unwrap().remove(0);
            stopped.push(match result {
                Ok(clone) if clone == kept => Ok(clone.state),
                Err(ClientError::Method(error)) => Err((error, kept.state)),
                other => panic!("{other:?}"),
            });
        }

        let handle = Handle::new(1);
        assert_eq!(
            stopped,
            [
                Ok(State::Stopped),
                Ok(State::Stopped),
                Err((
                    StopError::NotRunning {
                        handle,
                        state: State::Stopped
                    },
                    State::Stopped
                )),
                Err((
                    StopError::NotRunning {
                        handle,
                        state: State::Done
                    },
                    State::Done
                )),
            ]
        );
    }

    #[tokio::test]
    async fn the_node_cuts_the_turn_of_a_clone_that_was_in_one_when_it_closed_and_keeps_an_idle_one()
     {
        let mut reopened = Vec::new();
        for state in [State::Working, State::Blocked, State::Idle] {
            let dir = TempDir::new().unwrap();
            let node = open_node(&dir).await;
            let clone = with_clone(&node, state).await;
            drop(node);

            let node = open_node(&dir).await;

            let shown = node
                .store
                .clone_by_handle(node.id, clone.handle)
                .await
                .unwrap()
                .unwrap();
            reopened.push((shown.state, shown.reason));
        }

        let cut = Some("the daemon stopped during its turn".to_owned());
        assert_eq!(
            reopened,
            [
                (State::Error, cut.clone()),
                (State::Error, cut),
                (State::Idle, None),
            ]
        );
    }

    #[tokio::test]
    async fn the_checkout_is_a_shared_clone_on_a_branch_of_its_own_and_leaves_the_repo_alone() {
        let dir = TempDir::new().unwrap();
        let repo = repo(&dir.path().join("app"));
        let before = git(&repo, &["for-each-ref"]);
        let checkout = dir.path().join("data/clones/01K/checkout");

        make_checkout(&repo, &checkout, "cloneyard/ct-0001", None)
            .await
            .unwrap();
        git(
            &checkout,
            &["commit", "--quiet", "--allow-empty", "-m", "by the clone"],
        );

        let head = git(&checkout, &["rev-parse", "HEAD"]);
        let alternates = fs::read_to_string(checkout.join(".git/objects/info/alternates")).unwrap();
        let in_repo = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["cat-file", "-e", head.trim()])
            .status()
            .unwrap();
        assert_eq!(
            git(&checkout, &["branch", "--show-current"]),
            "cloneyard/ct-0001\n"
        );
        assert_eq!(
            alternates.trim(),
            repo.join(".git/objects").to_str().unwrap()
        );
        assert_eq!(git(&repo, &["for-each-ref"]), before);
        assert_eq!(git(&repo, &["status", "--porcelain"]), "");
        assert!(!in_repo.success());
        let mode = fs::metadata(checkout.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
    }

    #[tokio::test]
    async fn the_checkout_borrows_the_objects_the_sandbox_shows_also_from_a_worktree_or_a_repo_that_borrows()
     {
        let dir = TempDir::new().unwrap();
        let app = repo(&dir.path().join("app"));
        let dir = app.parent().unwrap();
        git(dir, &["clone", "--quiet", "--shared", "app", "borrowing"]);
        git(dir, &["clone", "--quiet", "--bare", "app", "bare.git"]);
        git(&app, &["worktree", "add", "--quiet", "../linked"]);
        let of_bare = ["worktree", "add", "--quiet", "../of-bare", "main"];
        git(&dir.join("bare.git"), &of_bare);
        let mut borrowed = Vec::new();
        let mut shown = Vec::new();

        for name in ["app", "borrowing", "linked", "of-bare"] {
            let checkout = dir.join("clones").join(name).join("checkout");
            make_checkout(&dir.join(name), &checkout, "cloneyard/ct-0001", None)
                .await
                .unwrap();
            borrowed.push(
                fs::read_to_string(checkout.join(".git/objects/info/alternates"))
                    .unwrap()
                    .trim()
                    .to_owned(),
            );
            let objects = objects_of(&dir.join(name)).await.unwrap();
            shown.push(objects.to_str().unwrap().to_owned());
        }

        assert_eq!(shown, borrowed);
        assert_eq!(
            shown,
            [
                "app/.git/objects",
                "borrowing/.git/objects",
                "app/.git/objects",
                "bare.git/objects"
            ]
            .map(|objects| dir.join(objects).to_str().unwrap().to_owned())
        );
    }

    /// Repo `app` in `dir`, cloned from `upstream`, whose `origin/main` is a commit ahead of its `main` and which sits on `feature`, a commit ahead of `main` too; and the commits of `main`, `origin/main` and `feature`.
    fn repo_with_branches(dir: &Path) -> (PathBuf, [String; 3]) {
        let upstream = repo(&dir.join("upstream"));
        let app = dir.join("app");
        let cloned = Command::new("git")
            .args(["clone", "--quiet"])
            .arg(&upstream)
            .arg(&app)
            .status()
            .unwrap();
        assert!(cloned.success());
        git(
            &upstream,
            &["commit", "--quiet", "--allow-empty", "-m", "upstream"],
        );
        git(&app, &["fetch", "--quiet"]);
        git(&app, &["switch", "--quiet", "--create", "feature"]);
        git(
            &app,
            &["commit", "--quiet", "--allow-empty", "-m", "feature"],
        );
        let commits = ["main", "origin/main", "feature"]
            .map(|branch| git(&app, &["rev-parse", branch]).trim().to_owned());
        (fs::canonicalize(app).unwrap(), commits)
    }

    #[tokio::test]
    async fn a_branch_is_the_commit_of_the_local_branch_or_else_of_the_remote_tracking_one() {
        let dir = TempDir::new().unwrap();
        let (repo, [main, upstream, _]) = repo_with_branches(dir.path());

        let found = [
            commit_of(&repo, "main").await.unwrap(),
            commit_of(&repo, "origin/main").await.unwrap(),
            commit_of(&repo, "release").await.unwrap(),
            commit_of(&repo, "-x").await.unwrap(),
        ];

        assert_eq!(found, [Some(main), Some(upstream), None, None]);
    }

    #[tokio::test]
    async fn reading_a_branch_of_a_path_that_is_no_repo_fails_with_what_git_says() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");

        let error = commit_of(&missing, "main").await.unwrap_err();

        let message = format!("{error:#}");
        assert!(
            message.starts_with(&format!(
                "cannot read branch main of {}: git rev-parse failed (exit status: 128): fatal: ",
                missing.display()
            )),
            "{message}"
        );
    }

    #[tokio::test]
    async fn the_checkout_starts_from_a_commit_of_the_repo_that_its_head_does_not_reach_and_leaves_the_repo_alone()
     {
        let dir = TempDir::new().unwrap();
        let (repo, [main, upstream, _]) = repo_with_branches(dir.path());
        let before = (
            git(&repo, &["for-each-ref"]),
            git(&repo, &["status", "--porcelain"]),
        );

        let mut checkouts = Vec::new();
        for (at, start_point) in [&main, &upstream].into_iter().enumerate() {
            let checkout = dir.path().join(format!("data/clones/{at}/checkout"));
            make_checkout(&repo, &checkout, "cloneyard/ct-0001", Some(start_point))
                .await
                .unwrap();
            checkouts.push((
                git(&checkout, &["rev-parse", "HEAD"]).trim().to_owned(),
                git(&checkout, &["branch", "--show-current"]),
                git(&checkout, &["status", "--porcelain"]),
            ));
        }

        assert_eq!(
            checkouts,
            [
                (main, "cloneyard/ct-0001\n".to_owned(), String::new()),
                (upstream, "cloneyard/ct-0001\n".to_owned(), String::new()),
            ]
        );
        assert_eq!(
            (
                git(&repo, &["for-each-ref"]),
                git(&repo, &["status", "--porcelain"]),
            ),
            before
        );
    }

    #[tokio::test]
    async fn run_refuses_a_branch_property_that_the_repo_has_no_branch_for_and_records_no_clone() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (repo, _) = repo_with_branches(dir.path());
        node.store
            .add_project(
                node.id,
                "app",
                Some(new_repo("app", repo.to_str().unwrap())),
            )
            .await
            .unwrap()
            .unwrap();
        node.store
            .add_account(node.id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        node.store
            .set_property(
                Some("app".to_owned()),
                None,
                Key::Branch,
                Value::Text("release".to_owned()),
            )
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(Arc::clone(&node));

        let result = client.request::<Run>(params("app", "personal")).await;

        assert!(
            matches!(
                &result,
                Err(ClientError::Method(RunError::NoBranch { repo, branch }))
                    if repo == "app" && branch == "release"
            ),
            "{result:?}"
        );
        assert_eq!(node.store.clones(node.id).await.unwrap(), []);
    }

    #[tokio::test]
    async fn a_checkout_of_a_path_that_is_no_repo_fails_with_what_git_says() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");
        let checkout = dir.path().join("clones/01K/checkout");

        let error = make_checkout(&missing, &checkout, "cloneyard/ct-0001", None)
            .await
            .unwrap_err();

        let message = format!("{error:#}");
        assert!(
            message.starts_with(&format!(
                "git clone --shared --quiet -- {} {} failed (exit status: 128): fatal: ",
                missing.display(),
                checkout.display()
            )),
            "{message}"
        );
    }
}
