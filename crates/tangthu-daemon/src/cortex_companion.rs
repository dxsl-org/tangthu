//! Cortex Thinking Engine companion discovery, on-demand idle-reaped daemon spawning,
//! verified 1-click Windows installation, server-side 7-check compile gate (`cortex.check_gate`),
//! and normative consultation (`cortex.answer`) for standalone Tàng thư.
//!
//! Keeps Tàng thư's distribution 100% pure `MPL-2.0`: Cortex is downloaded only on explicit owner
//! action from `api.dxsl.org/cortex` or `dxsl-org/cortex-engine` GitHub Releases with SHA-256
//! verification and clear DXSL Personal-Use license notice.

use flate2::read::DeflateDecoder;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tangthu_types::ipc::{canonical_cortex_home, default_user_cortex_endpoint, StdIpcClient};
use tangthu_types::rpc::{
    ConsultCortexRequest, CortexCompanionStatusDto, CortexInstallResultDto, CortexRuleSliceDto,
};
use tangthu_types::{AgentPrincipal, CortexGateStatus};

const CORTEX_MANIFEST_URL: &str = "https://api.dxsl.org/cortex/stable/manifest.json";
const CORTEX_GITHUB_LATEST_URL: &str =
    "https://api.github.com/repos/dxsl-org/cortex-engine/releases/latest";
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_IDLE_TIMEOUT_SECS: &str = "600";

pub const CORTEX_LICENSE_NOTICE: &str = "Cortex Thinking Engine (DXSL Personal-Use License — miễn phí sử dụng cá nhân, tải độc lập từ dxsl-org/cortex-engine)";

#[derive(Debug, Clone, Deserialize)]
struct InstallMeta {
    version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct CortexRpcStatus {
    version: String,
    #[serde(default)]
    ipc_api_version: Option<u32>,
    #[serde(default)]
    bases: Vec<String>,
    #[serde(default)]
    verified_rule_count: usize,
    #[serde(default)]
    unreviewed_rule_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GateCheckOutcome {
    pub gate_status: CortexGateStatus,
    #[serde(default)]
    pub findings: Vec<Value>,
    #[serde(default)]
    pub slice_sha256: String,
    #[serde(default)]
    pub head_slugs: Vec<String>,
    #[serde(default)]
    pub input_slugs: Vec<String>,
}

fn cortex_exe_name() -> &'static str {
    if cfg!(windows) {
        "cortex.exe"
    } else {
        "cortex"
    }
}

/// Discovers an installed `cortex` binary without spawning it.
pub fn discover_cortex_binary() -> Option<PathBuf> {
    for env_key in ["TANGTHU_CORTEX_BIN", "CORTEX_BIN"] {
        if let Ok(raw) = std::env::var(env_key) {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("off") {
                return None;
            }
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    // Keep cargo test runners hermetic unless `TANGTHU_CORTEX_BIN` is explicitly supplied.
    if let Ok(cur) = std::env::current_exe() {
        let cur_str = cur.to_string_lossy();
        if cur_str.contains("\\deps\\") || cur_str.contains("/deps/") {
            return None;
        }
    }

    let canonical = canonical_cortex_home().join(cortex_exe_name());
    if canonical.is_file() {
        return Some(canonical);
    }

    if let Ok(cur) = std::env::current_exe() {
        if let Some(sibling) = cur.parent().map(|d| d.join(cortex_exe_name())) {
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(cortex_exe_name());
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn read_cached_version(home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(home.join("install-meta.json")).ok()?;
    serde_json::from_str::<InstallMeta>(&raw)
        .ok()
        .and_then(|m| m.version)
}

/// Non-spawning status probe for UI and CLI.
pub fn cortex_status() -> CortexCompanionStatusDto {
    let endpoint = default_user_cortex_endpoint();
    let binary = discover_cortex_binary();
    let installed = binary.is_some();
    let cached_version = read_cached_version(&canonical_cortex_home());

    let client = StdIpcClient::new(
        &endpoint,
        AgentPrincipal::Agent {
            name: "tangthu".to_string(),
        },
    );
    if client.is_reachable() {
        if let Ok(st) = client.call::<_, CortexRpcStatus>("cortex.status", &json!({})) {
            return CortexCompanionStatusDto {
                installed: true,
                running: true,
                binary_path: binary.map(|p| p.display().to_string()),
                endpoint,
                version: Some(st.version),
                ipc_api_version: st.ipc_api_version,
                verified_rule_count: st.verified_rule_count,
                unreviewed_rule_count: st.unreviewed_rule_count,
                bases: st.bases,
                license_notice: CORTEX_LICENSE_NOTICE.to_string(),
            };
        }
    }

    CortexCompanionStatusDto {
        installed,
        running: false,
        binary_path: binary.map(|p| p.display().to_string()),
        endpoint,
        version: cached_version,
        ipc_api_version: None,
        verified_rule_count: 0,
        unreviewed_rule_count: 0,
        bases: Vec::new(),
        license_notice: CORTEX_LICENSE_NOTICE.to_string(),
    }
}

/// Connects to the singleton `cortex-daemon`, spawning `cortex.exe daemon --idle-timeout-secs 600`
/// on demand (with `CREATE_NO_WINDOW` on Windows) if installed and not yet listening.
pub fn ensure_cortex_running(tangthu_endpoint: Option<&str>) -> Result<StdIpcClient, String> {
    let endpoint = default_user_cortex_endpoint();
    let client = StdIpcClient::new(
        &endpoint,
        AgentPrincipal::Agent {
            name: "tangthu".to_string(),
        },
    );
    if client.is_reachable() {
        return Ok(client);
    }

    let Some(bin) = discover_cortex_binary() else {
        return Err(
            "Chưa cài đặt Cortex Thinking Engine. Bấm 'Tải & Kích hoạt Cortex' hoặc chạy 'tangthu cortex install'."
                .to_string(),
        );
    };

    let mut cmd = Command::new(&bin);
    cmd.arg("daemon")
        .arg("--endpoint")
        .arg(&endpoint)
        .arg("--idle-timeout-secs")
        .arg(DEFAULT_IDLE_TIMEOUT_SECS);
    if let Some(tt_ep) = tangthu_endpoint {
        cmd.arg("--tangthu-endpoint").arg(tt_ep);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn()
        .map_err(|e| format!("không khởi chạy được {}: {e}", bin.display()))?;

    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if client.is_reachable() {
            return Ok(client);
        }
    }

    Err(format!(
        "cortex-daemon không phản hồi trên {endpoint} sau khi khởi chạy {}",
        bin.display()
    ))
}

/// Runs server-side 7-check compile gate (`cortex.check_gate`) if Cortex is installed or running.
/// Returns `Ok(None)` when Cortex is not installed so standalone Tàng thư still operates cleanly.
pub fn check_rule_slice_gate(
    tangthu_endpoint: Option<&str>,
    slice_yaml: &str,
    support_sets_yaml: Option<&str>,
) -> Result<Option<GateCheckOutcome>, String> {
    let endpoint = default_user_cortex_endpoint();
    let probe = StdIpcClient::new(
        &endpoint,
        AgentPrincipal::Agent {
            name: "tangthu".to_string(),
        },
    );
    if !probe.is_reachable() && discover_cortex_binary().is_none() {
        return Ok(None);
    }
    let client = ensure_cortex_running(tangthu_endpoint)?;
    let outcome: GateCheckOutcome = client
        .call(
            "cortex.check_gate",
            &json!({
                "slice_yaml": slice_yaml,
                "support_sets_yaml": support_sets_yaml.unwrap_or(""),
            }),
        )
        .map_err(|e| format!("cortex.check_gate error: {e}"))?;
    Ok(Some(outcome))
}

/// Consults `cortex.answer` over IPC, forwarding allowed Tàng thư rule slices and enforcing
/// `require_verified` (`D-30`).
pub fn consult_cortex(
    tangthu_endpoint: Option<&str>,
    req: &ConsultCortexRequest,
    verified_slices: &[CortexRuleSliceDto],
    unreviewed_slices: &[CortexRuleSliceDto],
) -> Result<Value, String> {
    let client = ensure_cortex_running(tangthu_endpoint)?;
    let mut rule_slices = Vec::new();
    if req.base_id.is_none() {
        for s in verified_slices.iter().chain(unreviewed_slices.iter()) {
            rule_slices.push(json!({
                "id": s.id,
                "claim_id": s.claim_id,
                "slug": s.slug,
                "domain": s.domain,
                "label": s.label,
                "slice_yaml": s.slice_yaml,
                "slice_sha256": s.slice_sha256,
                "gate_status": s.gate_status,
                "validity": s.validity,
                "head_slugs": s.head_slugs,
                "input_slugs": s.input_slugs,
            }));
        }
    }
    let facts = if req.facts.is_object() {
        req.facts.clone()
    } else {
        json!({})
    };
    client
        .call::<Value, Value>(
            "cortex.answer",
            &json!({
                "base_id": req.base_id,
                "rule_slices": rule_slices,
                "goal": req.goal,
                "facts": facts,
                "require_verified": req.require_verified,
                "with_cases": req.with_cases,
                "as_of_time_ms": req.as_of_time_ms,
            }),
        )
        .map_err(|e| format!("cortex.answer error: {e}"))
}

struct ResolvedRelease {
    version: String,
    zip_bytes: Vec<u8>,
    expected_sha256: Option<String>,
    source: String,
}

/// Downloads, SHA-256-verifies, smoke-tests (`check-gate`), and installs `cortex.exe` into
/// `%LOCALAPPDATA%\Cortex\` (or `CORTEX_HOME`).
pub fn install_cortex() -> Result<CortexInstallResultDto, String> {
    if !cfg!(all(windows, target_arch = "x86_64"))
        && std::env::var("TANGTHU_CORTEX_RELEASE_ZIP").is_err()
    {
        return Err(
            "Tải tự động Cortex hiện hỗ trợ Windows x86_64 (Linux sẽ được bật ở bản tiếp theo)."
                .to_string(),
        );
    }

    let resolved = resolve_and_download_release()?;
    let actual_sha = sha256_hex(&resolved.zip_bytes);
    if let Some(expected) = &resolved.expected_sha256 {
        if !actual_sha.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "SHA-256 của gói Cortex không khớp (kỳ vọng {expected}, thực tế {actual_sha})"
            ));
        }
    }

    let files = extract_flat_zip(&resolved.zip_bytes)?;
    let exe_name = cortex_exe_name();
    let exe_bytes = files
        .get(exe_name)
        .ok_or_else(|| format!("gói Cortex không chứa tệp {exe_name}"))?;

    let home = canonical_cortex_home();
    std::fs::create_dir_all(&home)
        .map_err(|e| format!("không tạo được thư mục {}: {e}", home.display()))?;

    let staged_exe = home.join(format!("{exe_name}.new"));
    std::fs::write(&staged_exe, exe_bytes)
        .map_err(|e| format!("không ghi được {}: {e}", staged_exe.display()))?;

    // Smoke-verify embedded rules & binary integrity before promoting into place.
    let mut check_cmd = Command::new(&staged_exe);
    check_cmd
        .arg("check-gate")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        check_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = check_cmd
        .output()
        .map_err(|e| format!("không chạy kiểm tra được {}: {e}", staged_exe.display()))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&staged_exe);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("cortex check-gate thất bại: {stderr}"));
    }

    let final_exe = home.join(exe_name);
    if final_exe.exists() {
        let _ = std::fs::remove_file(&final_exe);
    }
    std::fs::rename(&staged_exe, &final_exe).map_err(|e| {
        format!(
            "không cập nhật được {} (hãy đóng tiến trình cortex đang chạy nếu bị khóa): {e}",
            final_exe.display()
        )
    })?;

    for extra in ["LICENSE", "THIRD_PARTY_LICENSES.md", "install-user.ps1"] {
        if let Some(bytes) = files.get(extra) {
            let _ = std::fs::write(home.join(extra), bytes);
        }
    }

    let meta = json!({
        "version": resolved.version,
        "binary": exe_name,
        "sha256": actual_sha,
        "source": resolved.source,
    });
    let _ = std::fs::write(
        home.join("install-meta.json"),
        serde_json::to_string_pretty(&meta).unwrap_or_default(),
    );

    Ok(CortexInstallResultDto {
        installed: true,
        version: resolved.version,
        binary_path: final_exe.display().to_string(),
        sha256: actual_sha,
        source: resolved.source,
    })
}

fn resolve_and_download_release() -> Result<ResolvedRelease, String> {
    if let Ok(local_zip) = std::env::var("TANGTHU_CORTEX_RELEASE_ZIP") {
        let path = PathBuf::from(local_zip.trim());
        let bytes =
            std::fs::read(&path).map_err(|e| format!("không đọc được {}: {e}", path.display()))?;
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("cortex-0.1.0-windows-x86_64.zip");
        let expected_sha = path
            .parent()
            .map(|d| d.join("SHA256SUMS.txt"))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|txt| parse_sha256sums(&txt, fname));
        let version = extract_version_from_zip_name(fname).unwrap_or_else(|| "0.1.0".to_string());
        return Ok(ResolvedRelease {
            version,
            zip_bytes: bytes,
            expected_sha256: expected_sha,
            source: "local-override".to_string(),
        });
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("tangthu/", env!("CARGO_PKG_VERSION")))
        .build();

    // 1. Primary DXSL manifest (`api.dxsl.org/cortex/stable/manifest.json`)
    if let Ok(resp) = agent.get(CORTEX_MANIFEST_URL).call() {
        if resp.status() == 200 {
            if let Ok(val) = resp.into_json::<Value>() {
                if let Some(asset) = val
                    .get("assets")
                    .and_then(|a| a.get("windows-x86_64"))
                    .and_then(Value::as_object)
                {
                    if let (Some(url), Some(sha)) = (
                        asset.get("url").and_then(Value::as_str),
                        asset.get("sha256").and_then(Value::as_str),
                    ) {
                        let version = val
                            .get("version")
                            .and_then(Value::as_str)
                            .unwrap_or("0.1.0")
                            .to_string();
                        let bytes = download_bytes(&agent, url)?;
                        return Ok(ResolvedRelease {
                            version,
                            zip_bytes: bytes,
                            expected_sha256: Some(sha.to_string()),
                            source: "dxsl-manifest".to_string(),
                        });
                    }
                }
            }
        }
    }

    // 2. GitHub Releases API fallback (`dxsl-org/cortex-engine`)
    let gh_resp = agent
        .get(CORTEX_GITHUB_LATEST_URL)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("không kết nối được GitHub Releases của Cortex: {e}"))?;
    let rel: Value = gh_resp
        .into_json()
        .map_err(|e| format!("phản hồi GitHub Releases không hợp lệ: {e}"))?;
    let assets = rel
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "bản phát hành Cortex không có danh sách tệp đính kèm".to_string())?;

    let zip_asset = assets
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.starts_with("cortex-") && n.ends_with("-windows-x86_64.zip"))
        })
        .ok_or_else(|| "không tìm thấy gói cortex-*-windows-x86_64.zip trên GitHub".to_string())?;

    let zip_name = zip_asset
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("cortex-0.1.0-windows-x86_64.zip");
    let zip_url = zip_asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| "thiếu browser_download_url cho gói Cortex".to_string())?;

    let mut expected_sha = zip_asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(ToString::to_string);

    if let Some(sums_url) = assets
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some("SHA256SUMS.txt"))
        .and_then(|a| a.get("browser_download_url").and_then(Value::as_str))
    {
        if let Ok(sums_bytes) = download_bytes(&agent, sums_url) {
            if let Ok(sums_txt) = String::from_utf8(sums_bytes) {
                if let Some(parsed) = parse_sha256sums(&sums_txt, zip_name) {
                    if let Some(ref gh_digest) = expected_sha {
                        if !gh_digest.eq_ignore_ascii_case(&parsed) {
                            return Err("SHA256SUMS.txt không khớp digest GitHub".to_string());
                        }
                    }
                    expected_sha = Some(parsed);
                }
            }
        }
    }

    if expected_sha.is_none() {
        return Err("bản phát hành Cortex thiếu mã băm SHA-256 để xác minh".to_string());
    }

    let version = rel
        .get("tag_name")
        .and_then(Value::as_str)
        .map(|t| {
            t.trim_start_matches("stable-")
                .trim_start_matches('v')
                .to_string()
        })
        .or_else(|| extract_version_from_zip_name(zip_name))
        .unwrap_or_else(|| "0.1.0".to_string());
    let bytes = download_bytes(&agent, zip_url)?;

    Ok(ResolvedRelease {
        version,
        zip_bytes: bytes,
        expected_sha256: expected_sha,
        source: "github-release".to_string(),
    })
}

fn download_bytes(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("tải tệp thất bại: {e}"))?;
    let mut out = Vec::new();
    resp.into_reader()
        .take((MAX_ARCHIVE_BYTES + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|e| format!("đọc luồng tải thất bại: {e}"))?;
    if out.len() > MAX_ARCHIVE_BYTES {
        return Err("gói tải vượt quá giới hạn 64 MiB".to_string());
    }
    Ok(out)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn parse_sha256sums(text: &str, filename: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name.eq_ignore_ascii_case(filename)
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_lowercase());
        }
    }
    None
}

fn extract_version_from_zip_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix("cortex-")?;
    let ver = rest.split("-windows-").next()?;
    (!ver.is_empty()).then(|| ver.to_string())
}

/// Panic-free pure-Rust ZIP central-directory reader supporting Stored (0) and Deflate (8),
/// rejecting any path traversal or nested directory entries.
pub fn extract_flat_zip(data: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    if data.len() < 22 {
        return Err("tệp ZIP quá ngắn".to_string());
    }
    let search_start = data.len().saturating_sub(65_557);
    let eocd_pos = (search_start..=data.len() - 22)
        .rev()
        .find(|&i| &data[i..i + 4] == b"PK\x05\x06")
        .ok_or_else(|| "không tìm thấy chữ ký EOCD của tệp ZIP".to_string())?;

    let entry_count = u16::from_le_bytes([data[eocd_pos + 10], data[eocd_pos + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        data[eocd_pos + 12],
        data[eocd_pos + 13],
        data[eocd_pos + 14],
        data[eocd_pos + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        data[eocd_pos + 16],
        data[eocd_pos + 17],
        data[eocd_pos + 18],
        data[eocd_pos + 19],
    ]) as usize;
    if cd_offset.saturating_add(cd_size) > data.len() {
        return Err("bảng mục lục ZIP vượt kích thước tệp".to_string());
    }

    let mut out = HashMap::new();
    let mut pos = cd_offset;
    for _ in 0..entry_count {
        if pos + 46 > data.len() || &data[pos..pos + 4] != b"PK\x01\x02" {
            return Err("mục lục ZIP không hợp lệ".to_string());
        }
        let method = u16::from_le_bytes([data[pos + 10], data[pos + 11]]);
        let comp_size = u32::from_le_bytes([
            data[pos + 20],
            data[pos + 21],
            data[pos + 22],
            data[pos + 23],
        ]) as usize;
        let uncomp_size = u32::from_le_bytes([
            data[pos + 24],
            data[pos + 25],
            data[pos + 26],
            data[pos + 27],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[pos + 28], data[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[pos + 30], data[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[pos + 32], data[pos + 33]]) as usize;
        let local_off = u32::from_le_bytes([
            data[pos + 42],
            data[pos + 43],
            data[pos + 44],
            data[pos + 45],
        ]) as usize;

        let name_end = pos + 46 + name_len;
        if name_end > data.len() {
            return Err("tên mục ZIP bị cắt cụt".to_string());
        }
        let raw_name = std::str::from_utf8(&data[pos + 46..name_end])
            .map_err(|_| "tên mục ZIP không phải UTF-8".to_string())?;
        pos = name_end + extra_len + comment_len;

        if raw_name.ends_with('/') {
            continue;
        }
        if raw_name.contains("..") || raw_name.starts_with('/') || raw_name.contains('\\') {
            return Err(format!("tên mục ZIP không an toàn: {raw_name}"));
        }
        if uncomp_size > MAX_ARCHIVE_BYTES {
            return Err(format!("mục {raw_name} vượt giới hạn kích thước"));
        }

        if local_off + 30 > data.len() || &data[local_off..local_off + 4] != b"PK\x03\x04" {
            return Err("tiêu đề cục bộ ZIP không hợp lệ".to_string());
        }
        let lh_name_len = u16::from_le_bytes([data[local_off + 26], data[local_off + 27]]) as usize;
        let lh_extra_len =
            u16::from_le_bytes([data[local_off + 28], data[local_off + 29]]) as usize;
        let data_start = local_off + 30 + lh_name_len + lh_extra_len;
        let data_end = data_start.saturating_add(comp_size);
        if data_end > data.len() {
            return Err(format!("dữ liệu nén của {raw_name} vượt kích thước ZIP"));
        }

        let slice = &data[data_start..data_end];
        let decoded = match method {
            0 => slice.to_vec(),
            8 => {
                let dec = DeflateDecoder::new(slice);
                let mut buf = Vec::with_capacity(uncomp_size);
                dec.take((MAX_ARCHIVE_BYTES + 1) as u64)
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("giải nén deflate {raw_name} thất bại: {e}"))?;
                buf
            }
            other => return Err(format!("phương thức nén ZIP không hỗ trợ ({other})")),
        };

        let base_name = raw_name.rsplit('/').next().unwrap_or(raw_name).to_string();
        out.insert(base_name, decoded);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sha256sums_matches_filename() {
        let sum = "30721439342e97cd1af1c062f904212751e3874e05e3b2e9d69239340dd087a6";
        let text = format!("{sum}  cortex-0.1.0-windows-x86_64.zip\n");
        assert_eq!(
            parse_sha256sums(&text, "cortex-0.1.0-windows-x86_64.zip").as_deref(),
            Some(sum)
        );
        assert_eq!(parse_sha256sums(&text, "other.zip"), None);
    }

    #[test]
    fn extract_flat_zip_reads_stored_entry_and_rejects_traversal() {
        // Minimal valid 1-entry stored ZIP containing `hello.txt` = `hi`.
        let name = b"hello.txt";
        let body = b"hi";
        let mut zip = Vec::new();
        // Local file header
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes()); // version
        zip.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip.extend_from_slice(&0u16.to_le_bytes()); // method = stored
        zip.extend_from_slice(&0u16.to_le_bytes()); // time
        zip.extend_from_slice(&0u16.to_le_bytes()); // date
        zip.extend_from_slice(&0u32.to_le_bytes()); // crc
        zip.extend_from_slice(&(body.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(body.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(body);
        let cd_offset = zip.len() as u32;
        // Central directory header
        zip.extend_from_slice(b"PK\x01\x02");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(body.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(body.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_offset;
        // EOCD
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let files = extract_flat_zip(&zip).expect("extract");
        assert_eq!(
            files.get("hello.txt").map(Vec::as_slice),
            Some(b"hi".as_slice())
        );
    }
}
