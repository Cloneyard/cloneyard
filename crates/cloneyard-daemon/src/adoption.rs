//! The holders a daemon finds at its start: those still running, which it adopts when they speak a protocol it does, and the files of those that ended while no daemon ran.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use cloneyard_api::clone::{Handle, Mode, State};
use cloneyard_holder::ConnectError;
use cloneyard_scan::text::plain;
use cloneyard_store::Store;
use rustix::fd::OwnedFd;
use tokio::io::unix::AsyncFd;
use ulid::Ulid;

use crate::node::Node;
use crate::paths;
use crate::process::{self, Left};

/// A running holder of an interactive clone that this daemon takes over.
pub(crate) struct Adopted {
    pub(crate) clone: Ulid,
    pub(crate) handle: Handle,
    pub(crate) pid: u32,
    exited: AsyncFd<OwnedFd>,
    files: paths::Holder,
    clone_dir: PathBuf,
    /// The clone's telemetry token, which its `claude` still sends.
    token: Option<String>,
}

/// What a daemon finds in `holders/` at its start.
pub(crate) struct Found {
    pub(crate) adopted: Vec<Adopted>,
    /// The holders of a protocol this daemon doesn't speak, with their version, which end with the processes left behind.
    pub(crate) unsupported: Vec<(Handle, u32)>,
}

/// Greets the holder on each socket in the runtime dir: one of a running interactive clone of node `node` that speaks a protocol this daemon does is adopted, and a socket nobody listens on is removed.
pub(crate) async fn find(store: &Store, node: Ulid, runtime_dir: &Path) -> anyhow::Result<Found> {
    let mut found = Found {
        adopted: Vec::new(),
        unsupported: Vec::new(),
    };
    for handle in handles(runtime_dir, "sock") {
        let files = paths::holder(runtime_dir, handle);
        let client = match cloneyard_holder::connect(&files.socket).await {
            Ok(client) => client,
            Err(ConnectError::Unsupported { protocol, .. }) => {
                tracing::warn!(
                    %handle,
                    protocol,
                    "a holder speaks a protocol this daemon doesn't, so it ends and its clone starts again at its next message"
                );
                found.unsupported.push((handle, protocol));
                continue;
            }
            Err(ConnectError::Unreachable(_)) => {
                remove(&files.socket);
                continue;
            }
        };
        let Some(clone) = store
            .clone_by_handle(node, handle)
            .await?
            .filter(|clone| clone.mode == Mode::Interactive && !clone.state.ended())
        else {
            continue;
        };
        let Some(clone_dir) = Path::new(&clone.checkout).parent() else {
            continue;
        };
        let exited = match process::exit_of_pid(client.pid()) {
            Ok(exited) => exited,
            Err(reason) => {
                tracing::warn!(%handle, reason, "cannot adopt a holder");
                continue;
            }
        };
        let token = fs::read_to_string(&files.token)
            .ok()
            .map(|token| token.trim().to_owned());
        found.adopted.push(Adopted {
            clone: clone.id,
            handle,
            pid: client.pid(),
            exited,
            clone_dir: clone_dir.to_owned(),
            files,
            token,
        });
    }
    Ok(found)
}

/// Records how each holder that ended while no daemon ran left its clone, by its exit file, unless its clone is in `ended`, as a daemon ended it at this start; then removes the files of every holder but the ones in `adopted`.
pub(crate) async fn settle(
    store: &Store,
    node: Ulid,
    runtime_dir: &Path,
    adopted: &[Handle],
    ended: &[Ulid],
) -> anyhow::Result<()> {
    let mut handles = handles(runtime_dir, "");
    handles.retain(|handle| !adopted.contains(handle));
    for handle in handles {
        let files = paths::holder(runtime_dir, handle);
        // A holder whose end a daemon recorded has no token left.
        if files.token.exists()
            && let Some(clone) = store.clone_by_handle(node, handle).await?
            && !ended.contains(&clone.id)
            && !clone.state.ended()
        {
            match process::left_by_holder(&files) {
                Left::Done => {
                    tracing::info!(%handle, state = %State::Done, "clone state");
                    store.set_clone_state(clone.id, State::Done, None).await?;
                }
                Left::Cut(reason) => {
                    let reason = plain(&reason);
                    if store.cut_turn(clone.id, reason.clone()).await? {
                        tracing::warn!(%handle, reason, "the turn of a clone was cut while the daemon was down");
                    }
                }
            }
        }
        for file in [&files.socket, &files.log, &files.exit, &files.token] {
            remove(file);
        }
    }
    Ok(())
}

/// Watches each adopted holder as one this daemon started, with its spool and its telemetry token.
pub(crate) async fn adopt(node: &Arc<Node>, adopted: Vec<Adopted>) {
    for Adopted {
        clone,
        handle,
        pid,
        exited,
        files,
        clone_dir,
        token,
    } in adopted
    {
        if let Some(token) = token {
            node.tokens.adopt(clone, token);
        } else {
            tracing::warn!(%handle, "no telemetry token for an adopted holder");
        }
        if let Err(error) = node.spools.watch(clone, &clone_dir) {
            tracing::warn!(%handle, error = format!("{error:#}"), "cannot watch the spool of an adopted holder");
        }
        node.spools.pass_watched(&node.store, clone).await;
        tracing::info!(%handle, pid, socket = %files.socket.display(), "adopted the holder of a clone");
        process::watch_exit(node, clone, handle, pid, exited, files);
    }
}

/// Keeps `token`, the telemetry token of a holder's clone, in `file`, which only the user reads, for the daemon that adopts the holder.
pub(crate) fn keep_token(file: &Path, token: &str) -> anyhow::Result<()> {
    File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
        .and_then(|mut opened| opened.write_all(token.as_bytes()))
        .with_context(|| format!("cannot write {}", file.display()))
}

/// The handles of the holders with files in the runtime dir, with `extension` when it isn't empty.
fn handles(runtime_dir: &Path, extension: &str) -> Vec<Handle> {
    let dir = paths::holders(runtime_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "cannot list the holders");
            return Vec::new();
        }
    };
    let mut handles: Vec<Handle> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let found = path.extension()?.to_str()?;
            if !extension.is_empty() && found != extension {
                return None;
            }
            path.file_stem()?.to_str()?.parse().ok()
        })
        .collect();
    handles.sort_unstable_by_key(|handle| handle.number());
    handles.dedup();
    handles
}

fn remove(file: &Path) {
    match fs::remove_file(file) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(file = %file.display(), %error, "cannot remove a file of a holder");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener as StdListener;
    use std::path::Path;
    use std::sync::Arc;

    use cloneyard_api::clone::{Clone, Handle, Mode, State};
    use cloneyard_holder::protocol::{Hello, HelloResult};
    use cloneyard_rpc::Router;
    use tempfile::TempDir;
    use tokio::net::UnixListener;
    use ulid::Ulid;

    use super::{find, settle};
    use crate::node::Node;
    use crate::router::tests::open_node;
    use crate::spool::tests::add_clone_in;
    use crate::usage::tests::add_out_of_range;

    /// Serves `hello` with `protocol` on `socket`, as a holder of that version would.
    fn greet(socket: &Path, protocol: u32) {
        let listener = UnixListener::bind(socket).unwrap();
        let router = Arc::new(
            Router::new().handle::<Hello>(move |()| async move { Ok(HelloResult { protocol }) }),
        );
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let router = Arc::clone(&router);
                tokio::spawn(async move {
                    let (reader, writer) = stream.into_split();
                    cloneyard_rpc::serve(&router, reader, writer).await
                });
            }
        });
    }

    async fn interactive(node: &Node, dir: &TempDir, state: State) -> Clone {
        let session = Ulid::generate().to_string();
        let (clone, _) = add_clone_in(node, dir.path(), &session, Mode::Interactive).await;
        node.store
            .set_clone_state(clone.id, state, None)
            .await
            .unwrap();
        clone
    }

    async fn shown(node: &Node, handle: u32) -> (State, Option<String>) {
        let clone = node
            .store
            .clone_by_handle(node.id, Handle::new(handle))
            .await
            .unwrap()
            .unwrap();
        (clone.state, clone.reason)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_start_adopts_a_holder_of_a_protocol_it_speaks_tells_one_of_another_and_removes_a_socket_nobody_listens_on()
     {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let clone = interactive(&node, &dir, State::Working).await;
        for _ in 0..2 {
            interactive(&node, &dir, State::Working).await;
        }
        let runtime_dir = dir.path().join("run");
        let holders = runtime_dir.join("holders");
        fs::create_dir_all(&holders).unwrap();
        greet(&holders.join("CT-0001.sock"), 1);
        greet(&holders.join("CT-0002.sock"), 2);
        drop(StdListener::bind(holders.join("CT-0003.sock")).unwrap());
        fs::write(holders.join("CT-0001.token"), "t1\n").unwrap();

        let found = find(&node.store, node.id, &runtime_dir).await.unwrap();

        let adopted: Vec<(Ulid, Handle, u32, Option<&str>)> = found
            .adopted
            .iter()
            .map(|adopted| {
                (
                    adopted.clone,
                    adopted.handle,
                    adopted.pid,
                    adopted.token.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            adopted,
            [(clone.id, Handle::new(1), std::process::id(), Some("t1"))]
        );
        assert_eq!(found.unsupported, [(Handle::new(2), 2)]);
        assert_eq!(
            names(&holders),
            ["CT-0001.sock", "CT-0001.token", "CT-0002.sock"]
        );
    }

    #[tokio::test]
    async fn a_start_records_how_the_holders_that_ended_meanwhile_left_their_clones_and_removes_their_files()
     {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let holders = dir.path().join("run/holders");
        fs::create_dir_all(&holders).unwrap();
        let mut ended = Vec::new();
        for (state, files) in [
            (State::Idle, &[("token", "t1"), ("exit", "0\n")][..]),
            (
                State::Working,
                &[("token", "t2"), ("exit", "137\n"), ("log", "boom\n")],
            ),
            (State::Working, &[("token", "t3")]),
            (State::Working, &[("token", "t4"), ("exit", "143\n")]),
            (State::Working, &[("token", "t5"), ("sock", "")]),
            (State::Idle, &[("log", "an earlier holder\n")]),
        ] {
            let clone = interactive(&node, &dir, state).await;
            for (extension, text) in files {
                fs::write(holders.join(format!("{}.{extension}", clone.handle)), text).unwrap();
            }
            if clone.handle == Handle::new(4) {
                ended.push(clone.id);
            }
        }

        settle(
            &node.store,
            node.id,
            &dir.path().join("run"),
            &[Handle::new(5)],
            &ended,
        )
        .await
        .unwrap();

        let mut states = Vec::new();
        for handle in 1..=6 {
            states.push(shown(&node, handle).await);
        }
        assert_eq!(
            states,
            [
                (State::Done, None),
                (
                    State::Error,
                    Some("claude ended (exit code 137): boom".to_owned())
                ),
                (
                    State::Error,
                    Some("the holder ended without the exit code of claude".to_owned())
                ),
                (State::Working, None),
                (State::Working, None),
                (State::Idle, None),
            ]
        );
        assert_eq!(names(&holders), ["CT-0005.sock", "CT-0005.token"]);
    }

    #[tokio::test]
    async fn a_start_adopts_and_settles_holders_whatever_the_telemetry_of_their_clones_says() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let runtime_dir = dir.path().join("run");
        let holders = runtime_dir.join("holders");
        fs::create_dir_all(&holders).unwrap();
        for _ in 0..2 {
            let clone = interactive(&node, &dir, State::Idle).await;
            add_out_of_range(&node, &clone).await;
        }
        greet(&holders.join("CT-0001.sock"), 1);
        fs::write(holders.join("CT-0002.token"), "t2").unwrap();
        fs::write(holders.join("CT-0002.exit"), "0\n").unwrap();

        let found = find(&node.store, node.id, &runtime_dir).await.unwrap();
        let adopted: Vec<Handle> = found.adopted.iter().map(|adopted| adopted.handle).collect();
        settle(&node.store, node.id, &runtime_dir, &adopted, &[])
            .await
            .unwrap();

        assert_eq!(adopted, [Handle::new(1)]);
        assert_eq!(shown(&node, 2).await, (State::Done, None));
    }

    #[tokio::test]
    async fn a_start_records_the_last_line_a_holder_logged_without_control_characters() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let holders = dir.path().join("run/holders");
        fs::create_dir_all(&holders).unwrap();
        interactive(&node, &dir, State::Working).await;
        fs::write(holders.join("CT-0001.token"), "t1").unwrap();
        fs::write(
            holders.join("CT-0001.log"),
            "boom \u{1b}]0;planted\u{7}\u{1b}[31mred\n",
        )
        .unwrap();

        settle(&node.store, node.id, &dir.path().join("run"), &[], &[])
            .await
            .unwrap();

        let reason = "the holder ended without the exit code of claude: boom ]0;planted [31mred";
        assert_eq!(
            shown(&node, 1).await,
            (State::Error, Some(reason.to_owned()))
        );
    }
}
