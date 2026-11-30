use std::path::Path;

use anyhow::{Context as _, bail};
use cloneyard_rpc::Client as RpcClient;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::Size;
use crate::protocol::{self, Attach, Hello, Paste, PasteParams, Resize};

/// A connection to a holder that speaks this protocol.
pub struct Client(RpcClient<OwnedReadHalf, OwnedWriteHalf>);

/// Connects to the holder at `socket` and checks that it speaks this version of the protocol.
///
/// # Errors
///
/// When nothing listens at `socket`, or the holder there speaks another version.
pub async fn connect(socket: &Path) -> anyhow::Result<Client> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("cannot connect to {}", socket.display()))?;
    let (reader, writer) = stream.into_split();
    let mut client = RpcClient::new(reader, writer);
    let hello = client
        .request::<Hello>(())
        .await
        .with_context(|| format!("cannot greet the holder at {}", socket.display()))?;
    if hello.protocol != protocol::VERSION {
        bail!(
            "the holder at {} speaks protocol {}, not {}",
            socket.display(),
            hello.protocol,
            protocol::VERSION
        );
    }
    Ok(Client(client))
}

impl Client {
    /// Types `text` into the terminal as a bracketed paste and presses Enter.
    ///
    /// # Errors
    ///
    /// When the holder doesn't answer.
    pub async fn paste(&mut self, text: &str) -> anyhow::Result<()> {
        let params = PasteParams {
            text: text.to_owned(),
        };
        Ok(self.0.request::<Paste>(params).await?)
    }

    /// Gives the terminal a new size.
    ///
    /// # Errors
    ///
    /// When the holder doesn't answer.
    pub async fn resize(&mut self, size: Size) -> anyhow::Result<()> {
        Ok(self.0.request::<Resize>(size).await?)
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
        self.0.request::<Attach>(size).await?;
        Ok(self.0.into_parts())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cloneyard_rpc::Router;
    use tempfile::TempDir;
    use tokio::net::UnixListener;

    use super::connect;
    use crate::protocol::{Hello, HelloResult};

    #[tokio::test]
    async fn connect_names_the_socket_nothing_listens_on() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("CT-0002.sock");

        let error = connect(&socket).await.err().unwrap();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "cannot connect to {}: No such file or directory (os error 2)",
                socket.display()
            )
        );
    }

    #[tokio::test]
    async fn connect_refuses_a_holder_of_another_protocol() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("CT-0002.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let router =
            Arc::new(Router::new().handle::<Hello>(|()| async { Ok(HelloResult { protocol: 2 }) }));
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            cloneyard_rpc::serve(&router, reader, writer).await
        });

        let error = connect(&socket).await.err().unwrap();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "the holder at {} speaks protocol 2, not 1",
                socket.display()
            )
        );
    }
}
