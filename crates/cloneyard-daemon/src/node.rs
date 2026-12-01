use std::env;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_store::Store;
use tokio::sync::OnceCell;
use ulid::Ulid;

use crate::leftover;
use crate::otlp::Tokens;
use crate::paths;
use crate::process::{self, Processes};
use crate::sandbox::Sandboxing;
use crate::scope::Holders;
use crate::spool::{self, Spools};

/// The state of the node that the handlers share: its id, its database, its data dir, how it sandboxes its clones, their processes, the program their hooks run and where their telemetry goes.
pub(crate) struct Node {
    pub(crate) id: Ulid,
    pub(crate) store: Store,
    pub(crate) data_dir: PathBuf,
    /// The daemon's runtime dir, with the sockets of the holders of interactive clones in `holders/`.
    pub(crate) runtime_dir: PathBuf,
    pub(crate) sandboxing: Sandboxing,
    pub(crate) processes: Processes,
    /// The daemon's own binary, as `cy hook` writes a clone's hook events.
    pub(crate) program: String,
    pub(crate) spools: Spools,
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

    /// Opens the database in `data_dir` and reads the node id from it, creating both if they are missing, ends the clone processes that `runtime_dir` records as left behind, takes the hook events the clones' spools hold and then cuts the turns that are still open, for clones whose telemetry goes to `telemetry_port`; call it inside a tokio runtime.
    pub(crate) async fn open(
        data_dir: &Path,
        runtime_dir: &Path,
        sandboxing: Sandboxing,
        telemetry_port: u16,
    ) -> anyhow::Result<Self> {
        let program = env::current_exe().context("cannot find the daemon's own binary")?;
        let program = program
            .to_str()
            .with_context(|| format!("{} is not valid UTF-8", program.display()))?
            .to_owned();
        let store = Store::open(&paths::database(data_dir)).await?;
        let id = store.node_id().await?;
        let records = leftover::dir(runtime_dir);
        let ended = leftover::end(&records, process::GRACE).await;
        if ended > 0 {
            tracing::warn!(
                processes = ended,
                "ended the clone processes that the daemon before left running"
            );
        }
        // The spools go first, as a `Stop` in one says that its clone's turn ended.
        spool::pass_all(&store, data_dir).await;
        let cut = store.cut_turns(id, process::CUT).await?;
        if !cut.is_empty() {
            let handles: Vec<String> = cut.iter().map(ToString::to_string).collect();
            tracing::warn!(
                clones = handles.join(", "),
                "the turns of clones were cut while the daemon was down"
            );
        }
        let spools = Spools::new()?;
        Ok(Self {
            id,
            store,
            data_dir: data_dir.to_owned(),
            runtime_dir: runtime_dir.to_owned(),
            sandboxing,
            processes: Processes::new(records),
            program,
            spools,
            telemetry_port,
            tokens: Tokens::default(),
            holders: OnceCell::new(),
        })
    }
}
