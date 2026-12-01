use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, bail};
use cloneyard_daemon::paths;
use cloneyard_rpc::Client;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

const TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) type DaemonClient = Client<OwnedReadHalf, OwnedWriteHalf>;

/// Connects to the daemon and makes `calls` on the connection, which must finish within the timeout.
pub(crate) fn with_client<T>(
    calls: impl AsyncFnOnce(&mut DaemonClient) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    with_client_within(TIMEOUT, calls)
}

/// [`with_client`] with a timeout of its own, for calls that take longer than most.
pub(crate) fn with_client_within<T>(
    timeout: Duration,
    calls: impl AsyncFnOnce(&mut DaemonClient) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let socket = socket()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    runtime.block_on(async {
        let mut client = connect(&socket).await?;
        tokio::time::timeout(timeout, calls(&mut client))
            .await
            .with_context(|| format!("the daemon did not answer within {} s", timeout.as_secs()))?
    })
}

/// The daemon's socket.
pub(crate) fn socket() -> anyhow::Result<PathBuf> {
    Ok(paths::socket(&paths::runtime_dir()?))
}

/// A new connection to the daemon at `socket`.
pub(crate) async fn connect(socket: &Path) -> anyhow::Result<DaemonClient> {
    let stream = match UnixStream::connect(socket).await {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            bail!("cloneyard daemon is not running ({})", socket.display())
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot connect to {}", socket.display()));
        }
    };
    let (reader, writer) = stream.into_split();
    Ok(Client::new(reader, writer))
}
