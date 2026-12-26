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
use std::path::{Path, PathBuf};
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

fn normalized_path_for_hash(path: &Path) -> String {
    if let Ok(canon) = path.canonicalize() {
        return canon.to_string_lossy().to_lowercase();
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let mut s = abs.to_string_lossy().replace('/', "\\");
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
        if !s.starts_with("\\\\") {
            s = format!(r"\\?\{s}");
        }
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        let mut s = abs.to_string_lossy().into_owned();
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        s.to_lowercase()
    }
}

fn short_endpoint_hash(path: &Path) -> String {
    let norm = normalized_path_for_hash(path);
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "user".to_string());
    let digest = sha256_bytes(format!("{user}::{norm}").as_bytes());
    let hex = hex_encode_32(&digest);
    hex[..16].to_string()
}

/// Canonical per-user default Tàng thư vault directory (`TANGTHU_VAULT` env override, else
/// `%LOCALAPPDATA%\tangthu\vault` on Windows, `~/Library/Application Support/tangthu/vault`
/// on macOS, `$XDG_DATA_HOME/tangthu/vault` or `~/.local/share/tangthu/vault` on Linux).
pub fn default_vault_dir() -> PathBuf {
    if let Ok(v) = std::env::var("TANGTHU_VAULT") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("tangthu").join("vault");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AppData")
                    .join("Local")
                    .join("tangthu")
                    .join("vault");
            }
        }
        PathBuf::from(r"C:\tangthu\vault")
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("tangthu")
                .join("vault");
        }
        PathBuf::from("/tmp/tangthu/vault")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("tangthu").join("vault");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("tangthu")
                .join("vault");
        }
        PathBuf::from("/tmp/tangthu/vault")
    }
}

/// Canonical per-user binary install directory for Tàng thư (`%LOCALAPPDATA%\TangThu` on Windows).
pub fn canonical_tangthu_bin_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("TangThu");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AppData")
                    .join("Local")
                    .join("TangThu");
            }
        }
        PathBuf::from(r"C:\TangThu")
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("TangThu")
                .join("bin");
        }
        PathBuf::from("/usr/local/bin")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".local").join("bin");
        }
        PathBuf::from("/usr/local/bin")
    }
}

/// Canonical per-user Cortex home directory matching `cortex_daemon::ipc::canonical_cortex_home`.
pub fn canonical_cortex_home() -> PathBuf {
    if let Ok(v) = std::env::var("CORTEX_HOME") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("Cortex");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AppData")
                    .join("Local")
                    .join("Cortex");
            }
        }
        PathBuf::from(r"C:\Cortex")
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Cortex");
        }
        PathBuf::from("/tmp/cortex")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("cortex");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("cortex");
        }
        PathBuf::from("/tmp/cortex")
    }
}

/// Computes the deterministic per-user, per-vault local IPC endpoint path.
pub fn default_endpoint(vault_root: &Path) -> String {
    let short = short_endpoint_hash(vault_root);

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

/// Deterministic `cortex-daemon` endpoint matching `cortex_daemon::ipc::default_cortex_endpoint`.
pub fn default_cortex_endpoint(root: &Path) -> String {
    let short = short_endpoint_hash(root);

    #[cfg(windows)]
    {
        format!(r"\\.\pipe\cortex-{short}")
    }
    #[cfg(unix)]
    {
        std::env::temp_dir()
            .join(format!("cortex-{short}.sock"))
            .to_string_lossy()
            .into_owned()
    }
}

/// Canonical per-user singleton Cortex endpoint matching `cortex_daemon::ipc::default_user_cortex_endpoint`.
pub fn default_user_cortex_endpoint() -> String {
    if let Ok(ep) = std::env::var("CORTEX_ENDPOINT") {
        let trimmed = ep.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    default_cortex_endpoint(&canonical_cortex_home())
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
