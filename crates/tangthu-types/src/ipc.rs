//! Zero-unsafe, zero-tokio local IPC endpoint naming, framing, and synchronous client
//! for `tangthu-app` and CLI proxies.
//!
//! - Windows: `\\.\pipe\tangthu-<vault_hash16>` via `std::fs::OpenOptions`
//! - Unix: `<temp_dir>/tangthu-<vault_hash16>.sock` via `std::os::unix::net::UnixStream`

use crate::claims::AgentPrincipal;
use crate::fold::{hex_encode_32, sha256_bytes};
use crate::rpc::{DaemonEventDto, RpcRequest, RpcResponse};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

/// Maximum wire frame length (16 MiB) guarding against corrupted or malicious frames.
pub const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("IPC frame exceeds maximum size ({0} bytes)")]
    FrameTooLarge(usize),
    #[error("IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("RPC error ({code}): {message}")]
    Rpc { code: i32, message: String },
    #[error("missing result in RPC response")]
    MissingResult,
}

/// Computes the deterministic per-user, per-vault local IPC endpoint path.
pub fn default_endpoint(vault_root: &Path) -> String {
    let canonical = vault_root
        .canonicalize()
        .unwrap_or_else(|_| vault_root.to_path_buf());
    let norm = canonical.to_string_lossy().to_lowercase();
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "user".to_string());
    let digest = sha256_bytes(format!("{user}::{norm}").as_bytes());
    let hex = hex_encode_32(&digest);
    let short = &hex[..16];

    #[cfg(windows)]
    {
        format!(r"\\.\pipe\tangthu-{short}")
    }
    #[cfg(unix)]
    {
        std::env::temp_dir()
            .join(format!("tangthu-{short}.sock"))
            .to_string_lossy()
            .into_owned()
    }
}

/// Writes one length-delimited frame (`u32` LE + payload).
pub fn write_frame_sync<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), IpcError> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(payload.len()));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

/// Reads one length-delimited frame (`u32` LE + payload).
pub fn read_frame_sync<R: Read>(reader: &mut R) -> Result<Vec<u8>, IpcError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(len));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

#[cfg(windows)]
type RawStream = std::fs::File;

#[cfg(unix)]
type RawStream = std::os::unix::net::UnixStream;

fn connect_raw(endpoint: &str) -> Result<RawStream, IpcError> {
    #[cfg(windows)]
    {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(endpoint)?;
        Ok(file)
    }
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(endpoint)?;
        Ok(stream)
    }
}

/// Synchronous local IPC client safe to hold on a dedicated UI worker thread.
pub struct StdIpcClient {
    endpoint: String,
    principal: AgentPrincipal,
    next_id: AtomicU64,
}

impl StdIpcClient {
    pub fn new(endpoint: impl Into<String>, principal: AgentPrincipal) -> Self {
        Self {
            endpoint: endpoint.into(),
            principal,
            next_id: AtomicU64::new(1),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Probes whether the daemon is currently listening on `self.endpoint`.
    pub fn is_reachable(&self) -> bool {
        connect_raw(&self.endpoint).is_ok()
    }

    /// Executes one request-response RPC call over a fresh short-lived local pipe connection,
    /// avoiding any overlapped read/write contention on Windows.
    pub fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, IpcError> {
        let mut stream = connect_raw(&self.endpoint)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.to_string(),
            principal: Some(self.principal.clone()),
            params: serde_json::to_value(params)?,
        };
        let bytes = serde_json::to_vec(&req)?;
        write_frame_sync(&mut stream, &bytes)?;

        let reply_bytes = read_frame_sync(&mut stream)?;
        let resp: RpcResponse = serde_json::from_slice(&reply_bytes)?;
        if let Some(err) = resp.error {
            return Err(IpcError::Rpc {
                code: err.code,
                message: err.message,
            });
        }
        let val = resp.result.ok_or(IpcError::MissingResult)?;
        Ok(serde_json::from_value(val)?)
    }

    /// Opens a dedicated streaming connection for `tangthu.subscribe_events` and invokes
    /// `on_event` for every pushed [`DaemonEventDto`] until the stream closes or callback returns `false`.
    pub fn subscribe_events<F>(&self, mut on_event: F) -> Result<(), IpcError>
    where
        F: FnMut(DaemonEventDto) -> bool,
    {
        let mut stream = connect_raw(&self.endpoint)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            jsonrpc: "2.0".to_string(),
            id,
            method: "tangthu.subscribe_events".to_string(),
            principal: Some(self.principal.clone()),
            params: serde_json::json!({}),
        };
        write_frame_sync(&mut stream, &serde_json::to_vec(&req)?)?;
        loop {
            let frame = match read_frame_sync(&mut stream) {
                Ok(f) => f,
                Err(IpcError::Io(e))
                    if matches!(
                        e.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            let ev: DaemonEventDto = serde_json::from_slice(&frame)?;
            if !on_event(ev) {
                return Ok(());
            }
        }
    }
}
