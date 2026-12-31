use std::env;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use cloneyard_api::clone::Handle;
use cloneyard_store::Store;
use tokio::sync::OnceCell;
use ulid::Ulid;

use crate::handoff::Handoffs;
use crate::otlp::Tokens;
use crate::paths;
use crate::process::{self, Processes};
use crate::sandbox::Sandboxing;
use crate::scope::Holders;
use crate::search::Searches;
use crate::spool::{self, Spools};
use crate::{adoption, leftover, removal, repo, work};

/// The state of the node that the handlers share: its id, its database, its data dir, how it sandboxes its clones, the secrets they get, their processes, the program their hooks run and where their telemetry goes.
pub(crate) struct Node {
    pub(crate) id: Ulid,
    pub(crate) store: Store,
    pub(crate) data_dir: PathBuf,
    /// The daemon's runtime dir, with the sockets of the holders of interactive clones in `holders/`.
    pub(crate) runtime_dir: PathBuf,
    pub(crate) sandboxing: Sandboxing,
    /// The daemon's variables that its clones get although they are named like a secret.
    pub(crate) allowed_secrets: Vec<String>,
    pub(crate) processes: Processes,
    /// The daemon's own binary, as `cy hook` writes a clone's hook events.
    pub(crate) program: String,
    pub(crate) spools: Spools,
    pub(crate) handoffs: Handoffs,
    pub(crate) searches: Searches,
    /// The port on `127.0.0.1` of the receiver of the clones' telemetry.
    pub(crate) telemetry_port: u16,
    pub(crate) tokens: Tokens,
    /// Where the holders start, which the daemon finds out at its first interactive start.
    pub(crate) holders: OnceCell<Holders>,
}

impl Node {
    /// Where the holders start, which the first call finds out and logs.
    pub(crate) async fn holders(&self) -> &Holders {
        self.holders
            .get_or_init(|| async {
                let holders = Holders::find().await;
                match &holders {
                    Holders::InScopes => tracing::info!("holders run in systemd scopes of their own"),
                    Holders::InSessions { reason } => tracing::warn!(
                        reason,
                        "holders run only in sessions of their own, as systemd-run --user --scope fails"
                    ),
                }
                holders
            })
            .await
    }

    /// Opens the database in `data_dir` and reads the node id from it, creating both if they are missing; adopts the holders in `runtime_dir` that still run and speak a protocol it does, ends the other clone processes that `runtime_dir` records as left behind, deletes what is left of removed clones and of killed `cy` commands, takes the hook events the clones' spools hold, records how the holders that ended meanwhile left their clones and then cuts the turns that are still open, but those of the adopted clones, for clones whose telemetry goes to `telemetry_port`; call it inside a tokio runtime.
    pub(crate) async fn open(
        data_dir: &Path,
        runtime_dir: &Path,
        sandboxing: Sandboxing,
        allowed_secrets: Vec<String>,
        telemetry_port: u16,
    ) -> anyhow::Result<Arc<Self>> {
        let program = env::current_exe().context("cannot find the daemon's own binary")?;
        let program = program
            .to_str()
            .with_context(|| format!("{} is not valid UTF-8", program.display()))?
            .to_owned();
        let store = Store::open(&paths::database(data_dir)).await?;
        link_cy(&program, &paths::bin(data_dir))?;
        let id = store.node_id().await?;
        let found = adoption::find(&store, id, runtime_dir).await?;
        let kept: Vec<Ulid> = found.adopted.iter().map(|adopted| adopted.clone).collect();
        let records = leftover::dir(runtime_dir);
        let ended = leftover::end(&records, process::GRACE, &kept).await;
        if !ended.is_empty() {
            tracing::warn!(
                processes = ended.len(),
                "ended the clone processes that the daemon before left running"
            );
        }
        removal::finish(&store, id, data_dir).await?;
        clear_work(data_dir).await?;
        // The spools go first, as a `Stop` in one says that its clone's turn ended.
        spool::pass_all(&store, data_dir).await;
        let adopted: Vec<Handle> = found.adopted.iter().map(|adopted| adopted.handle).collect();
        adoption::settle(&store, id, runtime_dir, &adopted, &ended).await?;
        let cut = store.cut_turns(id, process::CUT, &kept).await?;
        if !cut.is_empty() {
            let handles: Vec<String> = cut.iter().map(ToString::to_string).collect();
            tracing::warn!(
                clones = handles.join(", "),
                "the turns of clones were cut while the daemon was down"
            );
        }
        repo::fill_remotes(&store, id).await?;
        let spools = Spools::new()?;
        let node = Arc::new(Self {
            id,
            store,
            data_dir: data_dir.to_owned(),
            runtime_dir: runtime_dir.to_owned(),
            sandboxing,
            allowed_secrets,
            processes: Processes::new(records),
            program,
            spools,
            handoffs: Handoffs::default(),
            searches: Searches::default(),
            telemetry_port,
            tokens: Tokens::default(),
            holders: OnceCell::new(),
        });
        adoption::adopt(&node, found.adopted).await;
        Ok(node)
    }
}

/// Removes the working files that killed `cy` commands left in `data_dir`; a failure is only logged, as the daemon needs none of them gone.
async fn clear_work(data_dir: &Path) -> anyhow::Result<()> {
    let data_dir = data_dir.to_owned();
    let cleared = tokio::task::spawn_blocking(move || work::clear(&data_dir)).await?;
    if let Err(error) = cleared {
        tracing::warn!(
            error = format!("{error:#}"),
            "cannot clear the working files of cy"
        );
    }
    Ok(())
}

/// Links `cy` in `bin` to `program`, the daemon's own binary, in place of the link of the daemon before.
fn link_cy(program: &str, bin: &Path) -> anyhow::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(bin)
        .with_context(|| format!("cannot create {}", bin.display()))?;
    let link = bin.join("cy");
    // A rename puts the new link in place at once, as a clone of an adopted holder may be running `cy`.
    let temporary = bin.join(".cy.tmp");
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => symlink(program, &temporary).and_then(|()| fs::rename(&temporary, &link)),
    }
    .with_context(|| format!("cannot link {} to {program}", link.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use tempfile::TempDir;

    use super::link_cy;

    #[test]
    fn cy_links_to_the_binary_of_the_last_daemon_also_after_one_was_cut_between_link_and_rename() {
        let dir = TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        link_cy("/old/cloneyard", &bin).unwrap();
        fs::write(bin.join(".cy.tmp"), "").unwrap();

        link_cy("/new/cloneyard", &bin).unwrap();

        let names: Vec<_> = fs::read_dir(&bin)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["cy"]);
        assert_eq!(
            fs::read_link(bin.join("cy")).unwrap(),
            Path::new("/new/cloneyard")
        );
        assert_eq!(
            fs::metadata(&bin).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
