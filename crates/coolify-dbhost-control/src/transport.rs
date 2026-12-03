//! How coolify-rs reaches a database host (ADR 0016, section 5): Coolify's own SSH connection, with fixed
//! scripts only. A request travels as base64 in a quoted heredoc ([`Request::script`]); the scripts that
//! install the agent are built from constant paths. Nothing a user, a server or a request supplies becomes
//! shell syntax.
//!
//! [`Request::script`]: coolify_dbhost::protocol::Request::script

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use coolify_remote::exec::RemoteRead;
use coolify_remote::{Remote, RunOptions, Target};
use tokio::io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The standard output of a running script, line by line.
pub type Output = Box<dyn AsyncBufRead + Send + Unpin>;

/// A failed SSH call: the message upstream's remote process would show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TransportError(pub String);

pub trait Transport: Send + Sync {
    /// Runs `script` and returns its standard output.
    fn run<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
        op: &'static str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, TransportError>>;

    /// Writes the local file `local` to `remote` on the server. `remote` is built from constant paths and a
    /// checked id, never from what a user typed; the transport quotes it all the same.
    fn upload<'a>(
        &'a self,
        target: &'a Target,
        local: &'a Path,
        remote: &'a str,
    ) -> BoxFuture<'a, Result<(), TransportError>>;

    /// Runs `script` and streams its standard output until it ends or the stream is dropped.
    fn stream<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
    ) -> BoxFuture<'a, Result<Output, TransportError>>;
}

/// [`Transport`] over coolify-rs's [`Remote`].
#[derive(Debug, Clone)]
pub struct RemoteTransport {
    remote: Remote,
}

impl RemoteTransport {
    pub fn new(remote: Remote) -> Self {
        Self { remote }
    }
}

/// Keeps the ssh process of a [`RemoteRead`] alive while its output is read.
struct Running(RemoteRead);

impl AsyncRead for Running {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().0.stdout).poll_read(cx, buf)
    }
}

impl Transport for RemoteTransport {
    fn run<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
        op: &'static str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, TransportError>> {
        Box::pin(async move {
            self.remote
                .run(
                    target,
                    &[script],
                    RunOptions::op(op).timeout(timeout).no_sudo(),
                )
                .await
                .map(Option::unwrap_or_default)
                .map_err(|e| TransportError(e.message))
        })
    }

    fn upload<'a>(
        &'a self,
        target: &'a Target,
        local: &'a Path,
        remote: &'a str,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.remote
                .copy_file(target, local, remote)
                .await
                .map_err(|e| TransportError(e.message))
        })
    }

    fn stream<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
    ) -> BoxFuture<'a, Result<Output, TransportError>> {
        Box::pin(async move {
            let read = self
                .remote
                .open_command(target, script)
                .await
                .map_err(|e| TransportError(e.message))?;
            Ok(Box::new(BufReader::new(Running(read))) as Output)
        })
    }
}
