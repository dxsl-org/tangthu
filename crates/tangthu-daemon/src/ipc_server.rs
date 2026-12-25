//! Zero-unsafe cross-platform Local IPC server (`tokio::net::windows::named_pipe` on Windows,
//! `tokio::net::UnixListener` on Unix) serving `< 0.5 ms` length-delimited JSON-RPC frames.

use crate::service::DaemonState;
use std::io;
use std::sync::Arc;
use tangthu_types::ipc::MAX_IPC_FRAME_BYTES;
use tangthu_types::rpc::{RpcRequest, RpcResponse};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::broadcast;

async fn read_frame_async<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

async fn write_frame_async<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> io::Result<()> {
    let len = data.len() as u32;
    writer.write_all(&len.to_le_bytes()).await?;
    writer.write_all(data).await?;
    writer.flush().await
}

async fn handle_connection<S>(mut stream: S, state: Arc<DaemonState>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let Some(frame) = (match read_frame_async(&mut stream).await {
            Ok(f) => f,
            Err(_) => return,
        }) else {
            return;
        };

        let req: RpcRequest = match serde_json::from_slice(&frame) {
            Ok(r) => r,
            Err(e) => {
                let err = RpcResponse::err(0, -32700, format!("parse error: {e}"));
                if let Ok(bytes) = serde_json::to_vec(&err) {
                    let _ = write_frame_async(&mut stream, &bytes).await;
                }
                continue;
            }
        };

        // Streaming event subscription dedicated connection for `tangthu-app`
        if req.method == "tangthu.subscribe_events" {
            let mut rx = state.subscribe();
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if let Ok(bytes) = serde_json::to_vec(&ev) {
                            if write_frame_async(&mut stream, &bytes).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        }

        let state_clone = Arc::clone(&state);
        let resp = tokio::task::spawn_blocking(move || state_clone.dispatch(req))
            .await
            .unwrap_or_else(|e| RpcResponse::err(0, -32603, format!("task join error: {e}")));

        if let Ok(bytes) = serde_json::to_vec(&resp) {
            if write_frame_async(&mut stream, &bytes).await.is_err() {
                return;
            }
        }
    }
}

/// Runs the local IPC accept loop until `shutdown` fires.
#[cfg(windows)]
pub async fn run_ipc_server(
    endpoint: String,
    state: Arc<DaemonState>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&endpoint)?;

    loop {
        tokio::select! {
            res = server.connect() => {
                res?;
                let connected = server;
                // Create the next listening instance immediately so concurrent clients never hit PIPE_BUSY
                server = ServerOptions::new().create(&endpoint)?;
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    handle_connection(connected, st).await;
                });
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Runs the local IPC accept loop until `shutdown` fires (Unix Domain Socket).
#[cfg(unix)]
pub async fn run_ipc_server(
    endpoint: String,
    state: Arc<DaemonState>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    use tokio::net::UnixListener;

    if std::path::Path::new(&endpoint).exists() {
        let _ = std::fs::remove_file(&endpoint);
    }
    let listener = UnixListener::bind(&endpoint)?;

    loop {
        tokio::select! {
            res = listener.accept() => {
                let (stream, _) = res?;
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    handle_connection(stream, st).await;
                });
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    let _ = std::fs::remove_file(&endpoint);
    Ok(())
}
