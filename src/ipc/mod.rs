//! Unix domain socket IPC, single-instance `flock` lock, and bar spacer formatting.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

use crate::model::{AppKey, Visibility};

/// Maximum accepted bytes for a single newline-delimited JSON IPC message.
pub const MAX_IPC_LINE_BYTES: usize = 64 * 1024;

/// Default runtime directory: `$XDG_RUNTIME_DIR` if absolute, otherwise `/tmp/better-trayer-<uid>`.
#[must_use]
pub fn default_runtime_dir() -> PathBuf {
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        let path = PathBuf::from(dir);
        if path.is_absolute() {
            return path;
        }
    }
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/better-trayer-{uid}"))
}

/// Default Unix domain socket path for daemon IPC.
#[must_use]
pub fn default_socket_path() -> PathBuf {
    default_runtime_dir().join("better-trayer.sock")
}

/// Default single-instance lock file path.
#[must_use]
pub fn default_lock_path() -> PathBuf {
    default_runtime_dir().join("better-trayer.lock")
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    Ok(())
}

/// Exclusive OS `flock` guard ensuring a single daemon instance per lock file.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Acquire a non-blocking exclusive `flock` on `path`, creating parent directories if needed.
    ///
    /// # Errors
    /// Returns an error if directories or the lock file cannot be created, if another daemon
    /// already holds the lock, or if `flock` fails.
    pub fn acquire(path: &Path) -> Result<Self> {
        ensure_parent_dir(path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("failed to open lock file {}", path.display()))?;

        loop {
            // SAFETY: `file` is a valid open file descriptor owned by this function,
            // and `LOCK_EX | LOCK_NB` are valid `flock(2)` operation flags.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
            {
                bail!(
                    "another better-trayer daemon is already running (lock: {})",
                    path.display()
                );
            }
            return Err(err).with_context(|| format!("failed to lock {}", path.display()));
        }
    }
}

/// Output format for status bar spacer emitters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpacerFormat {
    Polybar,
    Xmobar,
    Plain,
    Json,
}

/// Current tray bar dimensions and item counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub width: u32,
    pub visible: usize,
    pub collapsed: usize,
    pub hidden: usize,
    pub open: bool,
}

/// Summary of a tracked tray application returned by [`IpcResponse::List`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcAppSummary {
    pub id: AppKey,
    pub name: String,
    pub visibility: Visibility,
    pub running: bool,
}

/// Client-to-daemon JSON-line IPC command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Toggle,
    Open,
    Close,
    Status,
    SubscribeSpacer,
    List,
    SetVisibility { id: String, visibility: Visibility },
    Reload,
}

/// Daemon-to-client JSON-line IPC reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok,
    Status(StatusSnapshot),
    List { items: Vec<IpcAppSummary> },
    Error { message: String },
}

/// Format a [`StatusSnapshot`] as a bar spacer token or JSON payload.
///
/// # Panics
/// Panics if [`StatusSnapshot`] serialization fails (infallible for its primitive fields).
#[must_use]
pub fn format_spacer(status: &StatusSnapshot, format: SpacerFormat) -> String {
    match format {
        SpacerFormat::Polybar => format!("%{{O{}}}", status.width),
        SpacerFormat::Xmobar => format!("<hspace={}/>", status.width),
        SpacerFormat::Plain => status.width.to_string(),
        SpacerFormat::Json => serde_json::to_string(status).expect("StatusSnapshot serializes"),
    }
}

async fn read_bounded_line_opt<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<String>> {
    let mut buf = Vec::new();
    let read = reader
        .take((MAX_IPC_LINE_BYTES + 1) as u64)
        .read_until(b'\n', &mut buf)
        .await
        .context("failed to read IPC line")?;
    if read == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_IPC_LINE_BYTES {
        bail!("IPC line exceeds maximum length of {MAX_IPC_LINE_BYTES} bytes");
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    let line = String::from_utf8(buf).context("IPC line is not valid UTF-8")?;
    Ok(Some(line))
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<String> {
    read_bounded_line_opt(reader)
        .await?
        .ok_or_else(|| anyhow!("unexpected EOF while reading IPC message"))
}

async fn write_json_line<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<()> {
    let mut payload = serde_json::to_vec(value).context("failed to serialize IPC message")?;
    payload.push(b'\n');
    stream
        .write_all(&payload)
        .await
        .context("failed to write IPC message")?;
    stream.flush().await.context("failed to flush IPC stream")?;
    Ok(())
}

fn is_disconnect(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

async fn try_write_json_line<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<bool> {
    let mut payload = serde_json::to_vec(value).context("failed to serialize IPC message")?;
    payload.push(b'\n');
    if let Err(err) = stream.write_all(&payload).await {
        return if is_disconnect(&err) {
            Ok(false)
        } else {
            Err(err).context("failed to write IPC stream")
        };
    }
    if let Err(err) = stream.flush().await {
        return if is_disconnect(&err) {
            Ok(false)
        } else {
            Err(err).context("failed to flush IPC stream")
        };
    }
    Ok(true)
}

/// Async Unix domain socket IPC server that cleans up its socket file on drop.
#[derive(Debug)]
pub struct IpcServer {
    listener: UnixListener,
    path: PathBuf,
}

impl IpcServer {
    /// Bind a Unix domain socket at `path`, unlinking a stale socket only if `path` is a socket.
    ///
    /// # Errors
    /// Returns an error if parent directories cannot be created, if `path` exists and is not a
    /// Unix socket, if a stale socket cannot be unlinked, or if binding fails.
    pub fn bind(path: &Path) -> Result<Self> {
        ensure_parent_dir(path)?;
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() {
                    bail!("refusing to remove non-socket file at {}", path.display());
                }
                fs::remove_file(path)
                    .with_context(|| format!("failed to remove stale socket {}", path.display()))?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to inspect socket path {}", path.display()));
            }
        }
        let listener = UnixListener::bind(path)
            .with_context(|| format!("failed to bind IPC socket {}", path.display()))?;
        Ok(Self {
            listener,
            path: path.to_path_buf(),
        })
    }

    /// Accept one client connection and decode a single bounded JSON-line [`IpcRequest`].
    ///
    /// # Errors
    /// Returns an error if accepting fails, if the client disconnects before sending a line,
    /// if the line exceeds [`MAX_IPC_LINE_BYTES`], or if JSON decoding fails.
    pub async fn accept_one(&self) -> Result<(IpcRequest, IpcResponder)> {
        let (stream, _addr) = self
            .listener
            .accept()
            .await
            .context("failed to accept IPC connection")?;
        let mut reader = BufReader::new(stream);
        let line = read_bounded_line(&mut reader).await?;
        let req: IpcRequest = serde_json::from_str(&line).context("failed to parse IPC request")?;
        Ok((
            req,
            IpcResponder {
                stream: reader.into_inner(),
            },
        ))
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.path)
            && meta.file_type().is_socket()
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Active client connection handle used by the daemon to reply to an [`IpcRequest`].
#[derive(Debug)]
pub struct IpcResponder {
    stream: UnixStream,
}

impl IpcResponder {
    /// Send a single JSON-line [`IpcResponse`] and flush the stream.
    ///
    /// # Errors
    /// Returns an error if serialization, writing, or flushing fails.
    pub async fn send(mut self, resp: &IpcResponse) -> Result<()> {
        write_json_line(&mut self.stream, resp).await
    }

    /// Stream the current and subsequent [`StatusSnapshot`] updates until disconnect or close.
    ///
    /// # Errors
    /// Returns an error if serialization fails or an unexpected socket I/O error occurs.
    pub async fn serve_spacer_stream(
        mut self,
        mut rx: watch::Receiver<StatusSnapshot>,
    ) -> Result<()> {
        let initial = *rx.borrow_and_update();
        if !try_write_json_line(&mut self.stream, &initial).await? {
            return Ok(());
        }
        while rx.changed().await.is_ok() {
            let snapshot = *rx.borrow_and_update();
            if !try_write_json_line(&mut self.stream, &snapshot).await? {
                return Ok(());
            }
        }
        Ok(())
    }
}

/// Connect to the daemon socket, send one [`IpcRequest`], and read one [`IpcResponse`].
///
/// # Errors
/// Returns an error if connecting, writing, reading a bounded line, or JSON decoding fails.
pub async fn send_request(sock_path: &Path, req: &IpcRequest) -> Result<IpcResponse> {
    let mut stream = UnixStream::connect(sock_path)
        .await
        .with_context(|| format!("failed to connect to IPC socket {}", sock_path.display()))?;
    write_json_line(&mut stream, req).await?;
    let mut reader = BufReader::new(stream);
    let line = read_bounded_line(&mut reader).await?;
    serde_json::from_str(&line).context("failed to parse IPC response")
}

/// Subscribe to daemon spacer updates and write formatted spacer lines to `out` until EOF.
///
/// # Errors
/// Returns an error if connecting, subscribing, reading bounded JSON lines, parsing snapshots,
/// or writing/flushing `out` fails.
pub async fn stream_spacer<W: io::Write>(
    sock_path: &Path,
    format: SpacerFormat,
    out: &mut W,
) -> Result<()> {
    let mut stream = UnixStream::connect(sock_path)
        .await
        .with_context(|| format!("failed to connect to IPC socket {}", sock_path.display()))?;
    write_json_line(&mut stream, &IpcRequest::SubscribeSpacer).await?;
    let mut reader = BufReader::new(stream);
    while let Some(line) = read_bounded_line_opt(&mut reader).await? {
        let snapshot: StatusSnapshot =
            serde_json::from_str(&line).context("failed to parse spacer status snapshot")?;
        writeln!(out, "{}", format_spacer(&snapshot, format))
            .context("failed to write spacer output")?;
        out.flush().context("failed to flush spacer output")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write};
    use std::os::unix::fs as unix_fs;

    use tempfile::tempdir;
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixStream;
    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::model::{AppKey, Visibility};

    const _: () = {
        const fn assert_send<T: Send>() {}
        assert_send::<InstanceLock>();
        assert_send::<IpcServer>();
        assert_send::<IpcResponder>();
    };

    struct SignalingWriter {
        buf: Vec<u8>,
        flushed: mpsc::UnboundedSender<()>,
    }

    impl Write for SignalingWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.buf.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            let _ = self.flushed.send(());
            Ok(())
        }
    }

    #[test]
    fn formats_bar_spacers_accurately() {
        let status = StatusSnapshot {
            width: 56,
            visible: 2,
            collapsed: 3,
            hidden: 1,
            open: true,
        };

        assert_eq!(format_spacer(&status, SpacerFormat::Polybar), "%{O56}");
        assert_eq!(format_spacer(&status, SpacerFormat::Xmobar), "<hspace=56/>");
        assert_eq!(format_spacer(&status, SpacerFormat::Plain), "56");

        let json = format_spacer(&status, SpacerFormat::Json);
        let parsed: StatusSnapshot =
            serde_json::from_str(&json).expect("spacer JSON deserializes to StatusSnapshot");
        assert_eq!(parsed, status);

        assert!(default_runtime_dir().is_absolute());
        assert_eq!(
            default_socket_path().file_name().and_then(|n| n.to_str()),
            Some("better-trayer.sock")
        );
        assert_eq!(
            default_lock_path().file_name().and_then(|n| n.to_str()),
            Some("better-trayer.lock")
        );
    }

    #[tokio::test]
    async fn ipc_round_trip_and_single_instance_lock() {
        let dir = tempdir().expect("tempdir");
        let lock_path = dir.path().join("nested").join("better-trayer.lock");
        let sock_path = dir.path().join("nested").join("better-trayer.sock");

        let first_lock = InstanceLock::acquire(&lock_path).expect("acquire initial lock");
        let err = InstanceLock::acquire(&lock_path).expect_err("second lock while held must fail");
        assert!(
            err.to_string().contains("already running"),
            "unexpected lock contention error: {err:#}"
        );
        drop(first_lock);
        let _reacquired = InstanceLock::acquire(&lock_path).expect("reacquire released lock");

        let server = IpcServer::bind(&sock_path).expect("bind IPC server");
        let server_task = tokio::spawn(async move {
            let (req, responder) = server.accept_one().await.expect("accept Toggle");
            assert_eq!(req, IpcRequest::Toggle);
            responder.send(&IpcResponse::Ok).await.expect("send Ok");

            let (req, responder) = server.accept_one().await.expect("accept List");
            assert_eq!(req, IpcRequest::List);
            responder
                .send(&IpcResponse::List {
                    items: vec![IpcAppSummary {
                        id: AppKey::try_new("copyq").expect("valid key"),
                        name: "CopyQ".to_owned(),
                        visibility: Visibility::Collapsed,
                        running: true,
                    }],
                })
                .await
                .expect("send List");
            drop(server);
        });

        let resp = send_request(&sock_path, &IpcRequest::Toggle)
            .await
            .expect("send Toggle");
        assert_eq!(resp, IpcResponse::Ok);

        let list_resp = send_request(&sock_path, &IpcRequest::List)
            .await
            .expect("send List");
        assert_eq!(
            list_resp,
            IpcResponse::List {
                items: vec![IpcAppSummary {
                    id: AppKey::try_new("copyq").expect("valid key"),
                    name: "CopyQ".to_owned(),
                    visibility: Visibility::Collapsed,
                    running: true,
                }],
            }
        );

        server_task.await.expect("server task joined");
        assert!(!sock_path.exists(), "socket file removed when server drops");
    }

    #[tokio::test]
    async fn rejects_oversized_ipc_line() {
        let dir = tempdir().expect("tempdir");
        let sock_path = dir.path().join("better-trayer.sock");
        let server = IpcServer::bind(&sock_path).expect("bind IPC server");

        let oversized_client = tokio::spawn({
            let sock_path = sock_path.clone();
            async move {
                let mut stream = UnixStream::connect(&sock_path).await.expect("connect");
                let mut junk = vec![b'x'; MAX_IPC_LINE_BYTES + 128];
                junk.push(b'\n');
                let _ = stream.write_all(&junk).await;
                let _ = stream.flush().await;
            }
        });

        let accept_err = server
            .accept_one()
            .await
            .expect_err("oversized IPC line must be rejected");
        assert!(
            accept_err.to_string().contains("exceeds"),
            "unexpected oversized error: {accept_err:#}"
        );
        oversized_client.await.expect("oversized client finished");

        // Also reject immediate EOF without data.
        let eof_client = tokio::spawn({
            let sock_path = sock_path.clone();
            async move {
                let _stream = UnixStream::connect(&sock_path).await.expect("connect");
            }
        });
        let eof_err = server
            .accept_one()
            .await
            .expect_err("empty EOF connection must be rejected");
        assert!(
            eof_err.to_string().contains("EOF"),
            "unexpected EOF error: {eof_err:#}"
        );
        eof_client.await.expect("eof client finished");

        // Server remains healthy and serves subsequent valid requests.
        let expected_status = StatusSnapshot {
            width: 32,
            visible: 1,
            collapsed: 2,
            hidden: 0,
            open: false,
        };
        let valid_client = tokio::spawn({
            let sock_path = sock_path.clone();
            async move { send_request(&sock_path, &IpcRequest::Status).await }
        });

        let (req, responder) = server
            .accept_one()
            .await
            .expect("accept follow-up Status after oversized line");
        assert_eq!(req, IpcRequest::Status);
        responder
            .send(&IpcResponse::Status(expected_status))
            .await
            .expect("send Status");

        let resp = valid_client
            .await
            .expect("valid client joined")
            .expect("valid Status response");
        assert_eq!(resp, IpcResponse::Status(expected_status));
    }

    #[tokio::test]
    async fn spacer_subscription_streams_initial_and_updated_widths() {
        let dir = tempdir().expect("tempdir");
        let sock_path = dir.path().join("better-trayer.sock");
        let server = IpcServer::bind(&sock_path).expect("bind IPC server");

        let initial = StatusSnapshot {
            width: 28,
            visible: 1,
            collapsed: 0,
            hidden: 0,
            open: false,
        };
        let (tx, rx) = watch::channel(initial);
        let (flushed_tx, mut flushed_rx) = mpsc::unbounded_channel();

        let server_task = tokio::spawn(async move {
            let (req, responder) = server.accept_one().await.expect("accept SubscribeSpacer");
            assert_eq!(req, IpcRequest::SubscribeSpacer);
            responder
                .serve_spacer_stream(rx)
                .await
                .expect("serve spacer stream");
        });

        let client_task = tokio::spawn({
            let sock_path = sock_path.clone();
            async move {
                let mut out = SignalingWriter {
                    buf: Vec::new(),
                    flushed: flushed_tx,
                };
                stream_spacer(&sock_path, SpacerFormat::Polybar, &mut out)
                    .await
                    .expect("stream spacer");
                String::from_utf8(out.buf).expect("UTF-8 spacer output")
            }
        });

        flushed_rx.recv().await.expect("initial spacer flushed");
        tx.send(StatusSnapshot {
            width: 80,
            visible: 3,
            collapsed: 1,
            hidden: 0,
            open: true,
        })
        .expect("send updated status");
        flushed_rx.recv().await.expect("updated spacer flushed");
        drop(tx);

        server_task.await.expect("server task joined");
        let output = client_task.await.expect("client task joined");
        assert_eq!(output, "%{O28}\n%{O80}\n");
    }

    #[test]
    fn bind_refuses_to_unlink_regular_file() {
        let dir = tempdir().expect("tempdir");
        let regular_path = dir.path().join("not-a-socket");
        fs::write(&regular_path, b"keep-me").expect("write regular file");

        let err =
            IpcServer::bind(&regular_path).expect_err("bind must refuse to unlink a regular file");
        assert!(
            err.to_string().contains("non-socket"),
            "unexpected bind error: {err:#}"
        );
        assert_eq!(
            fs::read(&regular_path).expect("regular file preserved"),
            b"keep-me"
        );

        let symlink_path = dir.path().join("symlink-not-a-socket");
        unix_fs::symlink(&regular_path, &symlink_path).expect("create symlink");
        assert!(IpcServer::bind(&symlink_path).is_err());
        assert!(
            fs::symlink_metadata(&symlink_path)
                .expect("symlink preserved")
                .file_type()
                .is_symlink()
        );
    }
}
