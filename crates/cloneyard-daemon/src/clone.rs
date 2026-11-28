use std::env;
use std::ffi::OsStr;
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use cloneyard_api::clone::{
    Clone, EventsError, EventsParams, EventsResult, HandleParams, ListResult, Mode, RunError,
    RunParams, SendError, SendParams, ShowError, State, StopError,
};
use cloneyard_provider_claude::headless::{self, Session};
use cloneyard_provider_claude::{self as provider, telemetry};
use cloneyard_store::NewClone;
use tokio::process::Command;
use ulid::Ulid;
use uuid::Uuid;

use crate::node::Node;
use crate::process::{self, GRACE};
use crate::sandbox::{self, Sandboxing};
use crate::spool;

/// Records a `working` clone, makes its checkout and starts it; a clone whose checkout or start fails ends `error`, with the reason.
pub(crate) async fn run(
    node: &Arc<Node>,
    params: RunParams,
) -> anyhow::Result<Result<Clone, RunError>> {
    let RunParams {
        project,
        account,
        prompt,
    } = params;
    let Some(project) = node
        .store
        .projects(node.id)
        .await?
        .into_iter()
        .find(|known| known.name == project)
    else {
        return Ok(Err(RunError::UnknownProject { name: project }));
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
    if let Sandboxing::Unavailable { config_file } = &node.sandboxing {
        return Ok(Err(RunError::NoSandbox {
            config: config_file.display().to_string(),
        }));
    }
    let repo = project
        .repos
        .first()
        .with_context(|| format!("project {} has no repo on this node", project.name))?;
    let account_dir = account
        .dir
        .as_deref()
        .with_context(|| format!("account {} has no directory on this node", account.name))?;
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
                mode: Mode::Headless,
                checkout,
                session: session_id.to_string(),
                unsandboxed: node.sandboxing == Sandboxing::Off,
            },
            |handle| format!("cloneyard/{}", handle.to_string().to_lowercase()),
        )
        .await?;
    match start(
        node,
        &clone,
        Path::new(&repo.path),
        Path::new(account_dir),
        session_id,
        prompt,
    )
    .await
    {
        Ok(()) => Ok(Ok(clone)),
        Err(reason) => {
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

/// Makes the checkout of a new clone and starts `claude` in it on a new session, with `prompt` as its first message.
async fn start(
    node: &Arc<Node>,
    clone: &Clone,
    repo: &Path,
    account_dir: &Path,
    session_id: Uuid,
    prompt: String,
) -> Result<(), String> {
    make_checkout(repo, Path::new(&clone.checkout), &clone.branch)
        .await
        .map_err(|error| format!("cannot create the checkout: {error:#}"))?;
    spawn(
        node,
        clone,
        account_dir,
        Session::New(session_id),
        prompt,
        vec![session_id.to_string()],
    )
    .await
}

/// Starts `claude` for a clone the daemon runs no process for, on its last session, with `message` as its first one.
async fn resume(node: &Arc<Node>, clone: &Clone, message: String) -> Result<(), String> {
    let account_dir = node
        .store
        .accounts(node.id)
        .await
        .map_err(|error| format!("cannot read the accounts: {error:#}"))?
        .into_iter()
        .find(|account| account.name == clone.account)
        .and_then(|account| account.dir)
        .ok_or_else(|| format!("account {} has no directory on this node", clone.account))?;
    let sessions: Vec<String> = clone
        .sessions
        .iter()
        .map(|session| session.provider_id.clone())
        .collect();
    let last = sessions
        .last()
        .ok_or_else(|| "it has no session to resume".to_owned())?;
    spawn(
        node,
        clone,
        Path::new(&account_dir),
        Session::Resume(last),
        message,
        sessions.clone(),
    )
    .await
}

/// Starts `claude` in the clone's checkout on `session`, in the sandbox unless the clone is unsandboxed, with `message` as its first one.
async fn spawn(
    node: &Arc<Node>,
    clone: &Clone,
    account_dir: &Path,
    session: Session<'_>,
    message: String,
    sessions: Vec<String>,
) -> Result<(), String> {
    let checkout = Path::new(&clone.checkout);
    let clone_dir = checkout
        .parent()
        .ok_or_else(|| format!("{} has no parent", checkout.display()))?;
    let settings = provider::settings(&node.program, !clone.unsandboxed);
    let mut claude = headless::command(account_dir, session, &settings);
    claude
        .current_dir(checkout)
        .env(spool::VARIABLE, spool::dir(clone_dir));
    let token = node.tokens.issue(clone.id);
    telemetry::send_events(&mut claude, node.telemetry_port, &token);
    let mut command = if clone.unsandboxed {
        claude
    } else {
        let policy = sandbox::policy(node, env::home_dir().as_deref(), clone_dir, account_dir)
            .await
            .map_err(|error| format!("cannot sandbox the clone: {error:#}"))?;
        provider::inside_sandbox(&mut claude);
        sandbox::use_caches(&mut claude, &node.data_dir);
        cloneyard_sandbox::command(Path::new(sandbox::ENTER), &policy, claude.as_std())
            .map(Command::from)
            .map_err(|error| format!("cannot start claude: {error}"))?
    };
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

/// A `git clone --shared` of `repo` at `checkout`, on a new branch `branch`; git runs there only before the agent does.
async fn make_checkout(repo: &Path, checkout: &Path, branch: &str) -> anyhow::Result<()> {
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
    git(&[
        OsStr::new("clone"),
        OsStr::new("--shared"),
        OsStr::new("--quiet"),
        OsStr::new("--"),
        repo.as_os_str(),
        checkout.as_os_str(),
    ])
    .await?;
    git(&[
        OsStr::new("-C"),
        checkout.as_os_str(),
        OsStr::new("switch"),
        OsStr::new("--quiet"),
        OsStr::new("--create"),
        OsStr::new(branch),
    ])
    .await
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

/// Starts a clone's next turn with a message, which goes to its process, or to a new one on its last session when the daemon runs none, and gives the clone as its turn starts.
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
    if let Err(reason) = resume(node, &started, message).await {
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
        self, Clone, Events, EventsError, EventsParams, Handle, HandleParams, List, Mode, Run,
        RunError, RunParams, SendError, SendParams, Show, ShowError, State, Stop, StopError,
    };
    use cloneyard_rpc::ClientError;
    use cloneyard_store::{NewClone, NewHookEvent};
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::make_checkout;
    use crate::node::Node;
    use crate::router::tests::{connect, open_node};
    use crate::sandbox::Sandboxing;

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
        let project = node
            .store
            .add_project(node.id, "app", "app", "/code/app")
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
                    mode: Mode::Headless,
                    checkout: "/data/clones/x/checkout".to_owned(),
                    session: "s1".to_owned(),
                    unsandboxed: false,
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
            account: account.to_owned(),
            prompt: "Say pong".to_owned(),
        }
    }

    #[tokio::test]
    async fn run_names_the_project_or_the_account_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        node.store
            .add_project(node.id, "app", "app", "/code/app")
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
            .add_project(node.id, "app", "app", "/code/app")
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
            Some(
                "cannot sandbox the clone: cannot read \
                 /data/clones/x/checkout/.git/objects/info/alternates: \
                 No such file or directory (os error 2)"
            )
        );
        assert_eq!(kept, [sent]);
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

        make_checkout(&repo, &checkout, "cloneyard/ct-0001")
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
    async fn a_checkout_of_a_path_that_is_no_repo_fails_with_what_git_says() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");
        let checkout = dir.path().join("clones/01K/checkout");

        let error = make_checkout(&missing, &checkout, "cloneyard/ct-0001")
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
