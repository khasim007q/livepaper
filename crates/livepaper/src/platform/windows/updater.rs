//! Native Windows WinHTTP stage-and-apply auto-updater.
//!
//! Checks GitHub Releases over HTTPS using WinHTTP (respecting the system proxy
//! and VPNs automatically), verifies the downloaded Inno Setup installer against
//! `SHA256SUMS.txt` using Windows BCrypt SHA-256, stages it under
//! `%LOCALAPPDATA%\Livepaper\updates\`, and applies it silently on the next launch
//! (or immediately when requested by the user).

use super::events::WM_UPDATE_EVENT;
use super::playback::SendHwnd;
use livepaper_core::media::sha256_file;
use livepaper_core::paths;
use livepaper_core::update::{
    REPO_NAME, REPO_OWNER, StagedDecision, StagedUpdate, Version, installer_silent_args,
    is_valid_sha256_hex, parse_github_release, parse_sha256_sums, safe_installer_path,
    validate_staged_for_apply,
};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, LPARAM, WIN32_ERROR, WPARAM};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_HEADER_NOT_FOUND, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{HSTRING, PCWSTR, w};

const MAX_API_BYTES: usize = 1024 * 1024;
const MAX_SUMS_BYTES: usize = 64 * 1024;
const MAX_INSTALLER_BYTES: usize = 64 * 1024 * 1024;
const READ_CHUNK_BYTES: usize = 64 * 1024;

const RETRY_MAX_ATTEMPTS: usize = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

const TIMEOUT_RESOLVE_MS: i32 = 10_000;
const TIMEOUT_CONNECT_MS: i32 = 15_000;
const TIMEOUT_SEND_MS: i32 = 15_000;
const TIMEOUT_RECEIVE_MS: i32 = 30_000;

const INSTALLER_PREFIX: &str = "Livepaper-Setup-";

/// Returns the running application's version parsed from `CARGO_PKG_VERSION`.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION must be valid MAJOR.MINOR.PATCH")
}

/// Progress and terminal states reported by an update check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateEvent {
    Checking,
    UpToDate,
    Downloading(String),
    Ready { version: String },
    Failed(String),
}

/// Message sent from the background updater thread to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateOutcome {
    pub manual: bool,
    pub event: UpdateEvent,
    pub checked_at: i64,
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Strictly parses `https://host[:port]/path[?query]`.
///
/// Rejects non-HTTPS schemes, empty hosts, embedded credentials (`@`), control
/// characters, whitespace, backslashes, fragments, and invalid ports.
fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace() || b == b'\\' || b == b'#') {
        return Err("URL contains invalid characters".to_owned());
    }
    let rest = url.strip_prefix("https://").ok_or_else(|| "URL must use https://".to_owned())?;
    if rest.is_empty() {
        return Err("URL is missing a host".to_owned());
    }

    let split_idx = rest.find(['/', '?']);
    let (authority, path) = match split_idx {
        Some(idx) if rest.as_bytes()[idx] == b'/' => (&rest[..idx], rest[idx..].to_owned()),
        Some(idx) => (&rest[..idx], format!("/{}", &rest[idx..])),
        None => (rest, "/".to_owned()),
    };

    if authority.is_empty() {
        return Err("URL is missing a host".to_owned());
    }
    if authority.contains('@') {
        return Err("URL must not contain credentials".to_owned());
    }

    let (host, port) = if let Some((h, p)) = authority.split_once(':') {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err("URL contains an invalid port".to_owned());
        }
        let port = p.parse::<u16>().map_err(|_| "URL port out of range".to_owned())?;
        if port == 0 {
            return Err("URL port must be non-zero".to_owned());
        }
        (h, port)
    } else {
        (authority, 443)
    };

    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.starts_with('-')
        || host.ends_with('-')
        || host.contains("..")
        || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err("URL contains an invalid host".to_owned());
    }

    Ok((host.to_owned(), port, path))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErrorKind {
    Transient,
    Permanent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DownloadError {
    kind: ErrorKind,
    message: String,
}

impl DownloadError {
    fn transient(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Transient, message: message.into() }
    }

    fn permanent(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Permanent, message: message.into() }
    }
}

/// Computes exponential-style backoff delays for retry attempts (`+1s`, `+3s`, ... for `base_delay = 1s`).
fn retry_backoff(base_delay: Duration, retry_index: usize) -> Duration {
    let shift = (retry_index as u32).saturating_add(1).min(30);
    let factor = (1u32 << shift).saturating_sub(1);
    base_delay.saturating_mul(factor)
}

fn retry_transient_with_sleep<T>(
    max_attempts: usize,
    base_delay: Duration,
    mut sleep_fn: impl FnMut(Duration),
    mut op: impl FnMut() -> Result<T, DownloadError>,
) -> Result<T, DownloadError> {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) => {
                if err.kind == ErrorKind::Permanent || attempt + 1 >= attempts {
                    return Err(err);
                }
                let delay = retry_backoff(base_delay, attempt);
                if !delay.is_zero() {
                    sleep_fn(delay);
                }
            }
        }
    }
    unreachable!()
}

fn retry_transient<T>(
    max_attempts: usize,
    base_delay: Duration,
    op: impl FnMut() -> Result<T, DownloadError>,
) -> Result<T, DownloadError> {
    retry_transient_with_sleep(max_attempts, base_delay, std::thread::sleep, op)
}

/// RAII guard that removes a `.part` temporary file on drop unless `.commit()` was called.
struct PartFileGuard {
    path: PathBuf,
    keep: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn commit(&mut self) {
        self.keep = true;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// RAII wrapper ensuring every WinHTTP `HINTERNET` handle is closed.
struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(handle: *mut c_void, op: &str) -> Result<Self, DownloadError> {
        if handle.is_null() {
            Err(DownloadError::transient(format!(
                "{op} failed: {}",
                windows::core::Error::from_thread().message()
            )))
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn classify_http_status(status: u32) -> Result<(), DownloadError> {
    match status {
        200 => Ok(()),
        408 | 500 | 502 | 503 | 504 => Err(DownloadError::transient(format!("Server returned HTTP {status}"))),
        404 => Err(DownloadError::permanent("No releases published yet")),
        403 | 429 => Err(DownloadError::permanent("GitHub rate limit reached")),
        other => Err(DownloadError::permanent(format!("Server returned HTTP {other}"))),
    }
}

#[cfg(test)]
fn check_http_status(status: u32) -> Result<(), String> {
    classify_http_status(status).map_err(|e| e.message)
}

fn parse_content_length_header(raw: &str) -> Result<u64, DownloadError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DownloadError::permanent(format!("Invalid Content-Length header: {trimmed:?}")));
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| DownloadError::permanent(format!("Content-Length header out of range: {trimmed:?}")))
}

fn validate_content_length(content_length: Option<u64>, max_bytes: usize) -> Result<(), DownloadError> {
    if let Some(len) = content_length {
        if len == 0 {
            return Err(DownloadError::permanent("Server returned an empty response (Content-Length: 0)"));
        }
        if len > max_bytes as u64 {
            return Err(DownloadError::permanent(format!(
                "Response exceeded {max_bytes} byte limit (Content-Length: {len})"
            )));
        }
    }
    Ok(())
}

fn verify_transfer_complete(content_length: Option<u64>, bytes_written: u64) -> Result<(), DownloadError> {
    match content_length {
        Some(expected) if bytes_written != expected => Err(DownloadError::transient(format!(
            "Incomplete download: received {bytes_written} of {expected} bytes"
        ))),
        None if bytes_written == 0 => Err(DownloadError::transient("Server returned an empty response body")),
        _ => Ok(()),
    }
}

fn query_content_length(request: *mut c_void) -> Result<Option<u64>, DownloadError> {
    let mut buf = [0u16; 64];
    let mut byte_len = (buf.len() * size_of::<u16>()) as u32;
    let res = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut byte_len,
            std::ptr::null_mut(),
        )
    };
    match res {
        Ok(()) => {
            let u16_len = (byte_len as usize / size_of::<u16>()).min(buf.len());
            let raw = String::from_utf16_lossy(&buf[..u16_len]);
            let raw = raw.trim_end_matches('\0');
            parse_content_length_header(raw).map(Some)
        }
        Err(e) if e.code() == WIN32_ERROR(ERROR_WINHTTP_HEADER_NOT_FOUND).to_hresult() => Ok(None),
        Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
            Err(DownloadError::permanent("Invalid Content-Length header"))
        }
        Err(e) => Err(DownloadError::transient(format!(
            "Failed to read Content-Length header: {}",
            e.message()
        ))),
    }
}

/// Enforces TLS 1.2 / 1.3 on the WinHTTP session so SSL 3.0 / TLS 1.0 / TLS 1.1 are never negotiated.
fn configure_tls_protocols(session: *mut c_void) -> Result<u32, DownloadError> {
    let preferred: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
    let res = unsafe {
        WinHttpSetOption(
            Some(session as *const c_void),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&preferred.to_ne_bytes()),
        )
    };
    if res.is_ok() {
        return Ok(preferred);
    }

    // Older Windows builds may reject WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3; fall back strictly to TLS 1.2.
    let fallback: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
    unsafe {
        WinHttpSetOption(
            Some(session as *const c_void),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&fallback.to_ne_bytes()),
        )
    }
    .map_err(|e| DownloadError::permanent(format!("Failed to configure TLS 1.2+ protocols: {}", e.message())))?;
    Ok(fallback)
}

fn open_configured_session() -> Result<WinHttpHandle, DownloadError> {
    let agent = HSTRING::from(format!("Livepaper/{}", env!("CARGO_PKG_VERSION")));
    let session = WinHttpHandle::new(
        unsafe { WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0) },
        "WinHttpOpen",
    )?;
    unsafe {
        WinHttpSetTimeouts(
            session.0,
            TIMEOUT_RESOLVE_MS,
            TIMEOUT_CONNECT_MS,
            TIMEOUT_SEND_MS,
            TIMEOUT_RECEIVE_MS,
        )
    }
    .map_err(|e| DownloadError::permanent(format!("Failed to configure HTTP timeouts: {}", e.message())))?;

    configure_tls_protocols(session.0)?;

    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    unsafe {
        WinHttpSetOption(
            Some(session.0 as *const c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_ne_bytes()),
        )
    }
    .map_err(|e| DownloadError::permanent(format!("Failed to configure HTTP redirect policy: {}", e.message())))?;

    Ok(session)
}

fn http_get_stream(
    url: &str,
    accept_github_json: bool,
    max_bytes: usize,
    mut on_chunk: impl FnMut(&[u8]) -> Result<(), DownloadError>,
) -> Result<(), DownloadError> {
    let (host, port, path) = parse_https_url(url).map_err(DownloadError::permanent)?;
    let session = open_configured_session()?;

    let host_w = HSTRING::from(host);
    let connect = WinHttpHandle::new(unsafe { WinHttpConnect(session.0, &host_w, port, 0) }, "WinHttpConnect")?;

    let path_w = HSTRING::from(path);
    let request = WinHttpHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                &path_w,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        },
        "WinHttpOpenRequest",
    )?;

    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    unsafe {
        WinHttpSetOption(
            Some(request.0 as *const c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_ne_bytes()),
        )
    }
    .map_err(|e| DownloadError::permanent(format!("Failed to configure request redirect policy: {}", e.message())))?;

    if accept_github_json {
        let header: Vec<u16> = "Accept: application/vnd.github+json\r\n".encode_utf16().collect();
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                &header,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
        }
        .map_err(|e| DownloadError::permanent(format!("Failed to set Accept header: {}", e.message())))?;
    }

    unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
        .map_err(|e| DownloadError::transient(format!("Network request failed: {}", e.message())))?;
    unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
        .map_err(|e| DownloadError::transient(format!("Failed to receive HTTP response: {}", e.message())))?;

    let mut status: u32 = 0;
    let mut status_len = size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| DownloadError::transient(format!("Failed to read HTTP status: {}", e.message())))?;
    classify_http_status(status)?;

    let content_length = query_content_length(request.0)?;
    validate_content_length(content_length, max_bytes)?;

    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    let mut total: usize = 0;
    loop {
        let mut read: u32 = 0;
        unsafe { WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) }
            .map_err(|e| DownloadError::transient(format!("Failed reading response body: {}", e.message())))?;
        if read == 0 {
            break;
        }
        let n = read as usize;
        total = total.saturating_add(n);
        if total > max_bytes {
            return Err(DownloadError::permanent(format!("Response exceeded {max_bytes} byte limit")));
        }
        on_chunk(&buf[..n])?;
    }

    verify_transfer_complete(content_length, total as u64)?;
    Ok(())
}

fn http_get_bytes_once(url: &str, max_bytes: usize) -> Result<Vec<u8>, DownloadError> {
    let accept_github = parse_https_url(url)
        .map(|(host, _, _)| host.eq_ignore_ascii_case("api.github.com"))
        .unwrap_or(false);
    let mut out = Vec::new();
    http_get_stream(url, accept_github, max_bytes, |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

fn http_get_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    retry_transient(RETRY_MAX_ATTEMPTS, RETRY_BASE_DELAY, || http_get_bytes_once(url, max_bytes))
        .map_err(|e| e.message)
}

fn http_download_to_file_once(url: &str, dest: &Path, max_bytes: usize) -> Result<(), DownloadError> {
    // Declare guard before writer so Rust drops `writer` (closing the Windows file handle)
    // before `PartFileGuard::drop` removes `dest` on any error or panic.
    let mut guard = PartFileGuard::new(dest.to_path_buf());
    let mut writer: Option<BufWriter<File>> = None;

    http_get_stream(url, false, max_bytes, |chunk| {
        let w = match writer.as_mut() {
            Some(w) => w,
            None => {
                let file = File::create(dest)
                    .map_err(|e| DownloadError::permanent(format!("Failed to create download file: {e}")))?;
                writer.insert(BufWriter::new(file))
            }
        };
        w.write_all(chunk)
            .map_err(|e| DownloadError::permanent(format!("Failed writing download file: {e}")))
    })?;

    let mut w = writer.ok_or_else(|| DownloadError::transient("Server returned an empty response body"))?;
    w.flush()
        .map_err(|e| DownloadError::permanent(format!("Failed flushing download file: {e}")))?;
    w.into_inner()
        .map_err(|e| DownloadError::permanent(format!("Failed finalizing download file: {}", e.error())))?
        .sync_all()
        .map_err(|e| DownloadError::permanent(format!("Failed syncing download file: {e}")))?;

    guard.commit();
    Ok(())
}

fn http_download_to_file(url: &str, dest: &Path, max_bytes: usize) -> Result<(), String> {
    retry_transient(RETRY_MAX_ATTEMPTS, RETRY_BASE_DELAY, || http_download_to_file_once(url, dest, max_bytes))
        .map_err(|e| e.message)
}

/// Removes any `Livepaper-Setup-*` or `*.part` files in `updates_dir` other than `keep_name`.
fn remove_other_installers(updates_dir: &Path, keep_name: &str) {
    let Ok(entries) = std::fs::read_dir(updates_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name != keep_name && (name.starts_with(INSTALLER_PREFIX) || name.ends_with(".part")) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn check_and_stage_with_transport(
    updates_dir: &Path,
    current: &Version,
    mut fetch_bytes: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
    mut download_file: impl FnMut(&str, &Path, usize) -> Result<(), String>,
    mut on_progress: impl FnMut(UpdateEvent),
) -> UpdateEvent {
    let api_url = format!("https://api.github.com/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest");
    let api_bytes = match fetch_bytes(&api_url, MAX_API_BYTES) {
        Ok(b) => b,
        Err(e) => return UpdateEvent::Failed(e),
    };
    let json = match String::from_utf8(api_bytes) {
        Ok(s) => s,
        Err(_) => return UpdateEvent::Failed("Invalid UTF-8 in release metadata".to_owned()),
    };
    let asset = match parse_github_release(&json) {
        Ok(a) => a,
        Err(e) => return UpdateEvent::Failed(e),
    };

    if asset.version <= *current {
        StagedUpdate::clear(updates_dir);
        return UpdateEvent::UpToDate;
    }

    if let StagedDecision::Apply(_, staged_ver) = validate_staged_for_apply(updates_dir, current, sha256_file)
        && staged_ver == asset.version
    {
        return UpdateEvent::Ready { version: asset.version.to_string() };
    }

    on_progress(UpdateEvent::Downloading(asset.version.to_string()));

    let sums_bytes = match fetch_bytes(&asset.checksums_url, MAX_SUMS_BYTES) {
        Ok(b) => b,
        Err(e) => return UpdateEvent::Failed(e),
    };
    let sums_text = match String::from_utf8(sums_bytes) {
        Ok(s) => s,
        Err(_) => return UpdateEvent::Failed("Invalid UTF-8 in SHA256SUMS.txt".to_owned()),
    };
    let Some(expected_sha) = parse_sha256_sums(&sums_text, &asset.installer_name) else {
        return UpdateEvent::Failed("Installer checksum missing from SHA256SUMS.txt".to_owned());
    };
    if !is_valid_sha256_hex(&expected_sha) {
        return UpdateEvent::Failed("Invalid SHA-256 checksum format in SHA256SUMS.txt".to_owned());
    }

    let Some(dest) = safe_installer_path(updates_dir, &asset.installer_name) else {
        return UpdateEvent::Failed("Unsafe installer filename".to_owned());
    };
    if let Err(e) = std::fs::create_dir_all(updates_dir) {
        return UpdateEvent::Failed(format!("Failed to create updates directory: {e}"));
    }

    let part_path = updates_dir.join(format!("{}.part", asset.installer_name));
    let _ = std::fs::remove_file(&part_path);
    let mut part_guard = PartFileGuard::new(part_path);

    if let Err(e) = download_file(&asset.installer_url, part_guard.path(), MAX_INSTALLER_BYTES) {
        return UpdateEvent::Failed(e);
    }

    // Ensure the downloaded .part file is flushed to disk before hashing and renaming.
    let part_file = match OpenOptions::new().write(true).open(part_guard.path()) {
        Ok(f) => f,
        Err(e) => return UpdateEvent::Failed(format!("Failed to open downloaded installer: {e}")),
    };
    if let Err(e) = part_file.sync_all() {
        return UpdateEvent::Failed(format!("Failed to sync downloaded installer: {e}"));
    }
    drop(part_file);

    match sha256_file(part_guard.path()) {
        Ok(actual) if actual.eq_ignore_ascii_case(&expected_sha) => {}
        Ok(_) => return UpdateEvent::Failed("Checksum mismatch".to_owned()),
        Err(e) => return UpdateEvent::Failed(format!("Failed to verify checksum: {e}")),
    }

    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    if let Err(e) = std::fs::rename(part_guard.path(), &dest) {
        return UpdateEvent::Failed(format!("Failed to stage installer: {e}"));
    }
    part_guard.commit();

    let staged = StagedUpdate {
        version: asset.version.to_string(),
        installer_name: asset.installer_name.clone(),
        sha256: expected_sha,
        attempts: 0,
    };
    if let Err(e) = staged.save(updates_dir) {
        return UpdateEvent::Failed(format!("Failed to save staged update manifest: {e}"));
    }

    remove_other_installers(updates_dir, &asset.installer_name);
    UpdateEvent::Ready { version: asset.version.to_string() }
}

/// Checks GitHub Releases for a newer version, downloads and SHA-256-verifies
/// the installer, and stages it in `updates_dir`.
pub fn check_and_stage(updates_dir: &Path, current: &Version) -> UpdateEvent {
    check_and_stage_with_transport(updates_dir, current, http_get_bytes, http_download_to_file, |_| {})
}

fn post_update_event(hwnd: SendHwnd) {
    if !hwnd.0.is_invalid() {
        unsafe {
            let _ = PostMessageW(Some(hwnd.0), WM_UPDATE_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

fn spawn_with<F>(manual: bool, tx: Sender<UpdateOutcome>, notify_hwnd: SendHwnd, spawn_fn: F) -> bool
where
    F: FnOnce(Sender<UpdateOutcome>) -> std::io::Result<()>,
{
    match spawn_fn(tx.clone()) {
        Ok(()) => true,
        Err(e) => {
            let _ = tx.send(UpdateOutcome {
                manual,
                event: UpdateEvent::Failed(format!("Failed to start updater thread: {e}")),
                checked_at: unix_now(),
            });
            post_update_event(notify_hwnd);
            false
        }
    }
}

/// Spawns one short-lived background thread to check for and stage an update,
/// sending outcomes on `tx` and waking `notify_hwnd` with `WM_UPDATE_EVENT`.
///
/// Returns `true` if the thread was spawned. If spawning fails, sends a
/// [`UpdateEvent::Failed`] outcome and posts `WM_UPDATE_EVENT` before returning `false`.
pub fn spawn_check(updates_dir: PathBuf, manual: bool, tx: Sender<UpdateOutcome>, notify_hwnd: SendHwnd) -> bool {
    spawn_with(manual, tx, notify_hwnd, move |tx_thread| {
        std::thread::Builder::new()
            .name("livepaper-updater".into())
            .spawn(move || {
                let current = current_version();
                let event = check_and_stage_with_transport(
                    &updates_dir,
                    &current,
                    http_get_bytes,
                    http_download_to_file,
                    |progress| {
                        let _ = tx_thread.send(UpdateOutcome { manual, event: progress, checked_at: unix_now() });
                        post_update_event(notify_hwnd);
                    },
                );
                let _ = tx_thread.send(UpdateOutcome { manual, event, checked_at: unix_now() });
                post_update_event(notify_hwnd);
            })
            .map(|_| ())
    })
}

/// Full verification query: returns the staged version string only if the
/// manifest and installer pass full SHA-256 verification.
pub fn ready_version(updates_dir: &Path) -> Option<String> {
    match validate_staged_for_apply(updates_dir, &current_version(), sha256_file) {
        StagedDecision::Apply(_, ver) => Some(ver.to_string()),
        StagedDecision::CleanupStale | StagedDecision::None => None,
    }
}

/// Fast UI query without re-hashing the installer on disk.
///
/// Checks that `staged.json` points to a strictly newer version, has not tripped
/// the loop-breaker (`attempts < 1`), has a syntactically valid SHA-256 digest,
/// and references an existing safe installer file in `updates_dir`. Actual apply
/// always performs full SHA-256 verification via [`launch_staged_installer`].
pub fn staged_version_fast(updates_dir: &Path) -> Option<String> {
    let staged = StagedUpdate::load(updates_dir)?;
    let ver = Version::parse(&staged.version)?;
    if ver <= current_version() || staged.attempts >= 1 {
        return None;
    }
    if !is_valid_sha256_hex(&staged.sha256) {
        return None;
    }
    let path = safe_installer_path(updates_dir, &staged.installer_name)?;
    if !path.is_file() {
        return None;
    }
    Some(ver.to_string())
}

/// Removes obsolete, invalid, tampered, or loop-broken staged files so disk
/// space is never leaked.
pub fn cleanup_obsolete(updates_dir: &Path) {
    if !updates_dir.exists() {
        return;
    }
    match validate_staged_for_apply(updates_dir, &current_version(), sha256_file) {
        StagedDecision::Apply(path, _) => {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                remove_other_installers(updates_dir, name);
            }
        }
        StagedDecision::CleanupStale | StagedDecision::None => {
            StagedUpdate::clear(updates_dir);
        }
    }
}

/// Re-verifies any staged installer with full BCrypt SHA-256, records the apply
/// attempt before spawning (loop-breaker), and launches the silent installer.
///
/// Returns `Ok(true)` if the installer was launched (the caller should exit
/// immediately so the installer can replace `livepaper.exe` and relaunch).
pub fn launch_staged_installer(updates_dir: &Path, relaunch_background: bool) -> Result<bool, String> {
    match validate_staged_for_apply(updates_dir, &current_version(), sha256_file) {
        StagedDecision::None => Ok(false),
        StagedDecision::CleanupStale => {
            StagedUpdate::clear(updates_dir);
            Ok(false)
        }
        StagedDecision::Apply(exe_path, _ver) => {
            let mut staged = StagedUpdate::load(updates_dir)
                .ok_or_else(|| "Staged update manifest disappeared".to_owned())?;
            staged.attempts = staged.attempts.saturating_add(1);
            staged
                .save(updates_dir)
                .map_err(|e| format!("Failed to record install attempt: {e}"))?;

            Command::new(&exe_path)
                .args(installer_silent_args(relaunch_background))
                .spawn()
                .map_err(|e| format!("Failed to launch staged installer: {e}"))?;
            Ok(true)
        }
    }
}

/// Checks the default updates directory on startup and applies any verified
/// staged update; cleans up obsolete files if nothing is applied.
pub fn maybe_apply_staged_on_startup(relaunch_background: bool) -> bool {
    let dir = paths::updates_dir();
    match launch_staged_installer(&dir, relaunch_background) {
        Ok(true) => true,
        Ok(false) | Err(_) => {
            cleanup_obsolete(&dir);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use livepaper_core::media::sha256_hex;
    use livepaper_core::update::staged_manifest_path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tempdir(label: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "livepaper-updater-test-{}-{}-{}",
            std::process::id(),
            label,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_staged(dir: &Path, version: &str, installer_name: &str, bytes: &[u8], attempts: u32) -> PathBuf {
        let exe = dir.join(installer_name);
        std::fs::write(&exe, bytes).unwrap();
        let staged = StagedUpdate {
            version: version.to_owned(),
            installer_name: installer_name.to_owned(),
            sha256: sha256_hex(bytes),
            attempts,
        };
        staged.save(dir).unwrap();
        exe
    }

    #[test]
    fn parse_https_url_accepts_valid_urls() {
        assert_eq!(
            parse_https_url("https://api.github.com/repos/khasim007q/livepaper/releases/latest"),
            Ok((
                "api.github.com".to_owned(),
                443,
                "/repos/khasim007q/livepaper/releases/latest".to_owned(),
            ))
        );
        assert_eq!(
            parse_https_url("https://objects.githubusercontent.com:8443/asset/file.exe?sig=abc&exp=123"),
            Ok((
                "objects.githubusercontent.com".to_owned(),
                8443,
                "/asset/file.exe?sig=abc&exp=123".to_owned(),
            ))
        );
        assert_eq!(
            parse_https_url("https://example.com"),
            Ok(("example.com".to_owned(), 443, "/".to_owned()))
        );
        assert_eq!(
            parse_https_url("https://example.com?q=1"),
            Ok(("example.com".to_owned(), 443, "/?q=1".to_owned()))
        );
    }

    #[test]
    fn parse_https_url_rejects_invalid_and_unsafe_urls() {
        for bad in [
            "",
            "http://github.com/releases",
            "file:///C:/Windows/System32/cmd.exe",
            "ftp://example.com/a",
            "https://",
            "https:///only/path",
            "https://user:pass@github.com/a",
            "https://user@github.com/a",
            "https://github.com:0/a",
            "https://github.com:99999/a",
            "https://github.com:/a",
            "https://github.com:abc/a",
            "https://github.com/path with spaces",
            "https://github.com/path\r\nInjected: yes",
            "https://github.com/path\nnewline",
            "https://github.com/path\0null",
            "https://evil.com\\@github.com/a",
            "https://.leading.dot/a",
            "https://trailing.dot./a",
            "https://double..dot/a",
            "https://github.com/a#frag",
        ] {
            assert!(parse_https_url(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn current_version_matches_pkg_version() {
        let current = current_version();
        assert_eq!(current.to_string(), env!("CARGO_PKG_VERSION"));
        assert_eq!(Version::parse(env!("CARGO_PKG_VERSION")), Some(current));
    }

    #[test]
    fn winhttp_session_configures_cleanly() {
        use windows::Win32::Networking::WinHttp::{
            WINHTTP_FLAG_SECURE_PROTOCOL_SSL2, WINHTTP_FLAG_SECURE_PROTOCOL_SSL3,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_1,
        };
        // Verifies WinHttpOpen, WinHttpSetTimeouts, WinHttpSetOption (TLS 1.2/1.3 & redirect policy),
        // and RAII WinHttpCloseHandle succeed at runtime without making any network call.
        let session = open_configured_session().expect("WinHTTP session setup failed");
        let protocols = configure_tls_protocols(session.0).expect("TLS 1.2+ configuration failed");
        assert_ne!(protocols & WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, 0, "TLS 1.2 must be enabled");
        let deprecated = WINHTTP_FLAG_SECURE_PROTOCOL_SSL2
            | WINHTTP_FLAG_SECURE_PROTOCOL_SSL3
            | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1
            | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_1;
        assert_eq!(protocols & deprecated, 0, "deprecated SSL/TLS protocols must never be enabled");
        drop(session);
    }

    #[test]
    fn http_status_messages_are_clear() {
        assert_eq!(check_http_status(200), Ok(()));
        assert_eq!(check_http_status(404), Err("No releases published yet".to_owned()));
        assert_eq!(check_http_status(403), Err("GitHub rate limit reached".to_owned()));
        assert_eq!(check_http_status(429), Err("GitHub rate limit reached".to_owned()));
        assert!(check_http_status(503).unwrap_err().contains("503"));
    }

    #[test]
    fn staged_version_fast_and_cleanup_obsolete_lifecycle() {
        // 1. Valid newer staged update is recognized and preserved by cleanup_obsolete,
        //    while older stray installer / .part files are cleaned up.
        let dir = tempdir("valid");
        let exe = write_staged(&dir, "9.9.9", "Livepaper-Setup-9.9.9.exe", b"valid-installer-bytes", 0);
        let stray_old = dir.join("Livepaper-Setup-0.1.0.exe");
        let stray_part = dir.join("Livepaper-Setup-9.9.9.exe.part");
        std::fs::write(&stray_old, b"old").unwrap();
        std::fs::write(&stray_part, b"part").unwrap();

        assert_eq!(staged_version_fast(&dir).as_deref(), Some("9.9.9"));
        assert_eq!(ready_version(&dir).as_deref(), Some("9.9.9"));

        cleanup_obsolete(&dir);
        assert!(exe.exists());
        assert!(staged_manifest_path(&dir).exists());
        assert!(!stray_old.exists());
        assert!(!stray_part.exists());

        // 2. Same version as current -> staged_version_fast returns None and cleanup_obsolete removes all.
        let dir_same = tempdir("same");
        let same_exe = write_staged(&dir_same, "0.2.0", "Livepaper-Setup-0.2.0.exe", b"same-ver", 0);
        assert_eq!(staged_version_fast(&dir_same), None);
        cleanup_obsolete(&dir_same);
        assert!(!same_exe.exists());
        assert!(!staged_manifest_path(&dir_same).exists());

        // 3. Missing installer file -> staged_version_fast returns None and cleanup_obsolete removes manifest.
        let dir_missing = tempdir("missing");
        let missing_exe = write_staged(&dir_missing, "9.9.9", "Livepaper-Setup-9.9.9.exe", b"data", 0);
        std::fs::remove_file(&missing_exe).unwrap();
        assert_eq!(staged_version_fast(&dir_missing), None);
        cleanup_obsolete(&dir_missing);
        assert!(!staged_manifest_path(&dir_missing).exists());

        // 4. Tampered installer file -> ready_version returns None and cleanup_obsolete removes it.
        let dir_tampered = tempdir("tampered");
        let tampered_exe = write_staged(&dir_tampered, "9.9.9", "Livepaper-Setup-9.9.9.exe", b"original", 0);
        std::fs::write(&tampered_exe, b"tampered-bytes").unwrap();
        assert_eq!(ready_version(&dir_tampered), None);
        cleanup_obsolete(&dir_tampered);
        assert!(!tampered_exe.exists());
        assert!(!staged_manifest_path(&dir_tampered).exists());

        // 5. Loop-breaker (attempts >= 1) -> staged_version_fast returns None and cleanup_obsolete removes all.
        let dir_loop = tempdir("loop");
        let loop_exe = write_staged(&dir_loop, "9.9.9", "Livepaper-Setup-9.9.9.exe", b"data", 1);
        assert_eq!(staged_version_fast(&dir_loop), None);
        cleanup_obsolete(&dir_loop);
        assert!(!loop_exe.exists());
        assert!(!staged_manifest_path(&dir_loop).exists());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir_same);
        let _ = std::fs::remove_dir_all(&dir_missing);
        let _ = std::fs::remove_dir_all(&dir_tampered);
        let _ = std::fs::remove_dir_all(&dir_loop);
    }

    #[test]
    fn launch_staged_installer_rejects_tampered_file_and_cleans_up() {
        let dir = tempdir("launch-tampered");
        let exe = write_staged(&dir, "9.9.9", "Livepaper-Setup-9.9.9.exe", b"expected-installer", 0);
        // Modify file bytes after staging so SHA-256 no longer matches manifest.
        std::fs::write(&exe, b"modified-malicious-payload").unwrap();

        let launched = launch_staged_installer(&dir, true).unwrap();
        assert!(!launched, "tampered installer must never be executed");
        assert!(!exe.exists(), "tampered installer must be deleted");
        assert!(!staged_manifest_path(&dir).exists(), "staged manifest must be deleted");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_staged_installer_rejects_attempts_loop_breaker() {
        let dir = tempdir("launch-loop");
        let exe = write_staged(&dir, "9.9.9", "Livepaper-Setup-9.9.9.exe", b"valid-bytes", 1);

        let launched = launch_staged_installer(&dir, false).unwrap();
        assert!(!launched, "loop-breaker must prevent re-launching installer");
        assert!(!exe.exists(), "stale installer must be deleted");
        assert!(!staged_manifest_path(&dir).exists(), "stale manifest must be deleted");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_and_stage_flow_happy_path_dedup_and_mismatch() {
        let current = Version { major: 0, minor: 2, patch: 0 };
        let release_json = r#"{
            "tag_name": "v0.3.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "Livepaper-Setup-0.3.0.exe",
                    "browser_download_url": "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/SHA256SUMS.txt"
                }
            ]
        }"#;

        let payload = b"fake-inno-setup-installer-v0.3.0";
        let good_sha = sha256_hex(payload);
        let sums = format!("{good_sha}  Livepaper-Setup-0.3.0.exe\n");

        // 1. Happy path stages installer, writes manifest, removes old installer, emits Downloading -> Ready.
        let dir = tempdir("flow-happy");
        let old_exe = dir.join("Livepaper-Setup-0.2.5.exe");
        std::fs::write(&old_exe, b"old").unwrap();
        let mut progress = Vec::new();
        let ev = check_and_stage_with_transport(
            &dir,
            &current,
            |url, _| {
                if url.ends_with("/releases/latest") {
                    Ok(release_json.as_bytes().to_vec())
                } else if url.ends_with("SHA256SUMS.txt") {
                    Ok(sums.as_bytes().to_vec())
                } else {
                    Err(format!("unexpected url: {url}"))
                }
            },
            |_url, dest, _| {
                std::fs::write(dest, payload).map_err(|e| e.to_string())
            },
            |p| progress.push(p),
        );
        assert_eq!(progress, vec![UpdateEvent::Downloading("0.3.0".to_owned())]);
        assert_eq!(ev, UpdateEvent::Ready { version: "0.3.0".to_owned() });
        assert!(dir.join("Livepaper-Setup-0.3.0.exe").is_file());
        assert!(!old_exe.exists());
        assert_eq!(StagedUpdate::load(&dir).unwrap().sha256, good_sha);

        // 2. Re-checking when 0.3.0 is already staged returns Ready without re-downloading.
        let mut downloads = 0usize;
        let ev2 = check_and_stage_with_transport(
            &dir,
            &current,
            |url, _| {
                assert!(url.ends_with("/releases/latest"), "must not fetch checksums again");
                Ok(release_json.as_bytes().to_vec())
            },
            |_, _, _| {
                downloads += 1;
                Err("should not download".to_owned())
            },
            |_| panic!("should not emit Downloading when already staged"),
        );
        assert_eq!(ev2, UpdateEvent::Ready { version: "0.3.0".to_owned() });
        assert_eq!(downloads, 0);

        // 3. Up-to-date cleans stale staged files.
        let ev3 = check_and_stage_with_transport(
            &dir,
            &Version { major: 0, minor: 3, patch: 0 },
            |_, _| Ok(release_json.as_bytes().to_vec()),
            |_, _, _| Err("should not download".to_owned()),
            |_| {},
        );
        assert_eq!(ev3, UpdateEvent::UpToDate);
        assert!(!staged_manifest_path(&dir).exists());
        assert!(!dir.join("Livepaper-Setup-0.3.0.exe").exists());

        // 4. Checksum mismatch deletes .part and returns Failed("Checksum mismatch").
        let ev4 = check_and_stage_with_transport(
            &dir,
            &current,
            |url, _| {
                if url.ends_with("/releases/latest") {
                    Ok(release_json.as_bytes().to_vec())
                } else {
                    Ok(sums.as_bytes().to_vec())
                }
            },
            |_url, dest, _| std::fs::write(dest, b"corrupted-download").map_err(|e| e.to_string()),
            |_| {},
        );
        assert_eq!(ev4, UpdateEvent::Failed("Checksum mismatch".to_owned()));
        assert!(!dir.join("Livepaper-Setup-0.3.0.exe.part").exists());
        assert!(!dir.join("Livepaper-Setup-0.3.0.exe").exists());
        assert!(!staged_manifest_path(&dir).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_failure_returns_false_and_sends_failed_outcome() {
        let (tx, rx) = std::sync::mpsc::channel();
        let ok = spawn_with(true, tx, SendHwnd(windows::Win32::Foundation::HWND::default()), |_| {
            Err(std::io::Error::other("thread limit reached"))
        });
        assert!(!ok);
        let outcome = rx.try_recv().expect("must send Failed outcome on spawn failure");
        assert!(outcome.manual);
        match outcome.event {
            UpdateEvent::Failed(msg) => assert!(msg.contains("thread limit reached"), "{msg}"),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn retry_transient_retries_up_to_max_and_stops_on_permanent() {
        // 1. Retries transient errors and succeeds on attempt 3 with exact +1s, +3s backoff.
        let mut attempts = 0usize;
        let mut delays = Vec::new();
        let res = retry_transient_with_sleep(
            RETRY_MAX_ATTEMPTS,
            RETRY_BASE_DELAY,
            |d| delays.push(d),
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(DownloadError::transient(format!("temporary failure #{attempts}")))
                } else {
                    Ok("ok-on-3")
                }
            },
        );
        assert_eq!(res, Ok("ok-on-3"));
        assert_eq!(attempts, 3);
        assert_eq!(delays, vec![Duration::from_secs(1), Duration::from_secs(3)]);

        // 2. Exhausts max attempts when every attempt returns a transient error (zero-delay fast path).
        let mut transient_attempts = 0usize;
        let err = retry_transient(RETRY_MAX_ATTEMPTS, Duration::ZERO, || -> Result<(), DownloadError> {
            transient_attempts += 1;
            Err(DownloadError::transient("timed out"))
        })
        .unwrap_err();
        assert_eq!(transient_attempts, 3);
        assert_eq!(err.kind, ErrorKind::Transient);

        // 3. Stops immediately on permanent error (attempt count == 1, no sleep).
        let mut perm_attempts = 0usize;
        let mut perm_delays = Vec::new();
        let err = retry_transient_with_sleep(
            RETRY_MAX_ATTEMPTS,
            RETRY_BASE_DELAY,
            |d| perm_delays.push(d),
            || -> Result<(), DownloadError> {
                perm_attempts += 1;
                Err(DownloadError::permanent("HTTP 404"))
            },
        )
        .unwrap_err();
        assert_eq!(perm_attempts, 1);
        assert!(perm_delays.is_empty());
        assert_eq!(err.kind, ErrorKind::Permanent);
    }

    #[test]
    fn classify_http_status_separates_transient_and_permanent() {
        assert_eq!(classify_http_status(200), Ok(()));
        for transient_code in [408, 500, 502, 503, 504] {
            let err = classify_http_status(transient_code).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Transient, "HTTP {transient_code} must be transient");
        }
        for permanent_code in [400, 401, 403, 404, 429] {
            let err = classify_http_status(permanent_code).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Permanent, "HTTP {permanent_code} must be permanent");
        }
    }

    #[test]
    fn validate_content_length_and_truncation_detection() {
        // Rejects Content-Length: 0 as Permanent.
        let err_zero = validate_content_length(Some(0), 1024).unwrap_err();
        assert_eq!(err_zero.kind, ErrorKind::Permanent);

        // Rejects Content-Length > max_bytes as Permanent.
        let err_over = validate_content_length(Some(1025), 1024).unwrap_err();
        assert_eq!(err_over.kind, ErrorKind::Permanent);

        // Accepts valid lengths (including boundary == max_bytes) and omitted header (chunked).
        assert_eq!(validate_content_length(Some(1), 1024), Ok(()));
        assert_eq!(validate_content_length(Some(1024), 1024), Ok(()));
        assert_eq!(validate_content_length(None, 1024), Ok(()));

        // Parses valid decimal header and rejects malformed values.
        assert_eq!(parse_content_length_header(" 4096 "), Ok(4096));
        assert_eq!(parse_content_length_header("0"), Ok(0));
        for bad in ["", "   ", "-1", "+10", "12abc", "999999999999999999999999"] {
            let err = parse_content_length_header(bad).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Permanent, "must reject {bad:?}");
        }

        // Detects truncated streams (written < content_length) as Transient.
        let trunc = verify_transfer_complete(Some(1024), 512).unwrap_err();
        assert_eq!(trunc.kind, ErrorKind::Transient);

        // Detects over-length mismatch as Transient.
        let extra = verify_transfer_complete(Some(1024), 2048).unwrap_err();
        assert_eq!(extra.kind, ErrorKind::Transient);

        // Detects empty chunked response (no Content-Length, 0 bytes written) as Transient.
        let empty_chunked = verify_transfer_complete(None, 0).unwrap_err();
        assert_eq!(empty_chunked.kind, ErrorKind::Transient);

        // Accepts exact match and non-empty chunked response.
        assert_eq!(verify_transfer_complete(Some(1024), 1024), Ok(()));
        assert_eq!(verify_transfer_complete(None, 1), Ok(()));
    }

    #[test]
    fn part_file_guard_cleans_uncommitted_and_preserves_committed() {
        let dir = tempdir("part-guard");

        // Uncommitted guard deletes .part on drop.
        let uncommitted = dir.join("Livepaper-Setup-0.3.0.exe.part");
        std::fs::write(&uncommitted, b"partial-data").unwrap();
        assert!(uncommitted.exists());
        {
            let _guard = PartFileGuard::new(uncommitted.clone());
        }
        assert!(!uncommitted.exists(), "uncommitted .part file must be deleted on drop");

        // Uncommitted guard also cleans up during panic unwinding.
        let panicked = dir.join("Livepaper-Setup-0.3.1.exe.part");
        std::fs::write(&panicked, b"partial-before-panic").unwrap();
        let panic_res = std::panic::catch_unwind(|| {
            let _guard = PartFileGuard::new(panicked.clone());
            panic!("simulated download panic");
        });
        assert!(panic_res.is_err());
        assert!(!panicked.exists(), "uncommitted .part file must be deleted even on panic");

        // Committed guard preserves the file on drop.
        let committed = dir.join("Livepaper-Setup-0.3.2.exe.part");
        std::fs::write(&committed, b"complete-data").unwrap();
        {
            let mut guard = PartFileGuard::new(committed.clone());
            guard.commit();
        }
        assert!(committed.exists(), "committed file must be preserved on drop");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
