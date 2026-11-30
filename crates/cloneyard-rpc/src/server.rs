use std::io;

use tokio::io::{AsyncRead, AsyncWrite, BufReader};

use crate::frame::{self, Frame};
use crate::message::{self, Id, Request, Response};
use crate::router::{Connection, Upgrade};
use crate::{Error, Router};

/// Answers requests from `reader` on `writer`, one at a time, until `reader` ends or a method takes the connection over.
///
/// # Errors
///
/// Returns the I/O error that broke the connection.
pub async fn serve<R, W>(router: &Router, reader: R, mut writer: W) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(reader);
    loop {
        let (response, upgrade) = match frame::read(&mut reader).await? {
            Frame::Eof => return Ok(()),
            Frame::TooLong => (
                Some(Response::new(
                    Id::Null,
                    Err(Error::invalid_request(frame::too_long())),
                )),
                None,
            ),
            Frame::Line(line) if line.iter().all(u8::is_ascii_whitespace) => (None, None),
            Frame::Line(line) => answer(router, &line).await,
        };
        if let Some(response) = response {
            frame::write(&mut writer, &response).await?;
        }
        if let Some(upgrade) = upgrade {
            upgrade
                .run(Connection {
                    reader: Box::new(reader),
                    writer: Box::new(writer),
                })
                .await;
            return Ok(());
        }
    }
}

/// The response to one line, and what takes the connection over once it is out; a notification gets neither.
async fn answer(router: &Router, line: &[u8]) -> (Option<Response>, Option<Upgrade>) {
    match message::parse_request(line) {
        Err((id, error)) => (Some(Response::new(id, Err(error))), None),
        Ok(Request {
            method,
            params,
            id: None,
            ..
        }) => {
            if let Err(error) = router.call(&method, params).await.result {
                tracing::debug!(method, %error, "notification failed");
            }
            (None, None)
        }
        Ok(Request {
            method,
            params,
            id: Some(id),
            ..
        }) => {
            let answer = router.call(&method, params).await;
            (Some(Response::new(id, answer.result)), answer.upgrade)
        }
    }
}
