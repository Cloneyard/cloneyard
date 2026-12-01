use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_rpc::Client as RpcClient;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::Size;
use crate::protocol::{self, Attach, Hello, Paste, PasteParams, Resize};

/// A connection to a holder that speaks a version of this protocol.
pub struct Client {
    rpc: RpcClient<OwnedReadHalf, OwnedWriteHalf>,
    pid: u32,
}

/// Why [`connect`] gives no client.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// Nothing listens at the socket, or what listens there doesn't greet.
    #[error("{0:#}")]
    Unreachable(anyhow::Error),
    /// The holder greets with a version of the protocol outside [`protocol::SUPPORTED`].
    #[error(
        "the holder at {} speaks protocol {protocol}, which this version of Cloneyard doesn't",
        socket.display()
    )]
    Unsupported { socket: PathBuf, protocol: u32 },
}

/// Connects to the holder at `socket` and checks that it speaks a version of the protocol in [`protocol::SUPPORTED`].
///
/// # Errors
///
/// When nothing listens at `socket` or doesn't greet, or the holder there speaks another version.
pub async fn connect(socket: &Path) -> Result<Client, ConnectError> {
    let (stream, pid) = async {
        let stream = UnixStream::connect(socket)
            .await
            .with_context(|| format!("cannot connect to {}", socket.display()))?;
        let pid = stream
            .peer_cred()
            .ok()
            .and_then(|credentials| credentials.pid())
            .and_then(|pid| u32::try_from(pid).ok())
            .with_context(|| format!("cannot tell the process at {}", socket.display()))?;
        anyhow::Ok((stream, pid))
    }
    .await
    .map_err(ConnectError::Unreachable)?;
    let (reader, writer) = stream.into_split();
    let mut rpc = RpcClient::new(reader, writer);
    let hello = rpc
        .request::<Hello>(())
        .await
        .with_context(|| format!("cannot greet the holder at {}", socket.display()))
        .map_err(ConnectError::Unreachable)?;
    if !protocol::SUPPORTED.contains(&hello.protocol) {
        return Err(ConnectError::Unsupported {
            socket: socket.to_owned(),
            protocol: hello.protocol,
        });
    }
    Ok(Client { rpc, pid })
}

impl Client {
    /// The pid of the holder, as the socket's peer.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Types `text` into the terminal as a bracketed paste and presses Enter.
    ///
    /// # Errors
    ///
    /// When the holder doesn't answer.
    pub async fn paste(&mut self, text: &str) -> anyhow::Result<()> {
        let params = PasteParams {
            text: text.to_owned(),
        };
        Ok(self.rpc.request::<Paste>(params).await?)
    }

    /// Gives the terminal a new size.
    ///
    /// # Errors
    ///
    /// When the holder doesn't answer.
    pub async fn resize(&mut self, size: Size) -> anyhow::Result<()> {
        Ok(self.rpc.request::<Resize>(size).await?)
    }

    /// Attaches at `size` and gives the raw stream of the terminal: its output from the reader, its input to the writer.
    ///
    /// # Errors
    ///
    /// When the holder doesn't answer.
    pub async fn attach(
        mut self,
        size: Size,
    ) -> anyhow::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf)> {
        self.rpc.request::<Attach>(size).await?;
        Ok(self.rpc.into_parts())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use cloneyard_rpc::Router;
    use tempfile::TempDir;
    use tokio::net::UnixListener;

    use super::{ConnectError, connect};
    use crate::protocol::{Hello, HelloResult};

    /// Serves `hello` with `protocol` on `socket`, to every connection.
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

    #[tokio::test]
    async fn connect_names_the_socket_nothing_listens_on() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("CT-0002.sock");

        let error = connect(&socket).await.err().unwrap();

        assert!(matches!(error, ConnectError::Unreachable(_)), "{error:?}");
        assert_eq!(
            format!("{:#}", anyhow::Error::from(error)),
            format!(
                "cannot connect to {}: No such file or directory (os error 2)",
                socket.display()
            )
        );
    }

    #[tokio::test]
    async fn connect_tells_a_holder_of_another_protocol_by_its_version() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("CT-0002.sock");
        greet(&socket, 2);

        let error = connect(&socket).await.err().unwrap();

        assert!(
            matches!(&error, ConnectError::Unsupported { protocol: 2, socket: at } if *at == socket),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "the holder at {} speaks protocol 2, which this version of Cloneyard doesn't",
                socket.display()
            )
        );
    }

    #[tokio::test]
    async fn connect_gives_the_pid_of_the_holder_that_listens() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("CT-0002.sock");
        greet(&socket, 1);

        let client = connect(&socket).await.unwrap();

        assert_eq!(client.pid(), std::process::id());
    }
}
