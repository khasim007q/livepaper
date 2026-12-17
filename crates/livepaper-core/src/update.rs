//! Platform-neutral auto-update metadata, validation, and stage-and-apply decisions.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

pub const REPO_OWNER: &str = "khasim007q";
pub const REPO_NAME: &str = "livepaper";
pub const CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;

const INSTALLER_PREFIX: &str = "Livepaper-Setup-";
const INSTALLER_SUFFIX: &str = ".exe";
const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";
const STAGED_MANIFEST_FILE: &str = "staged.json";

/// Strict `MAJOR.MINOR.PATCH` release version (no pre-release suffixes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// Parses `"0.2.0"` or `"v0.2.0"` / `"V0.2.0"`. Rejects pre-release tags
    /// (such as `-beta`, `-rc.1`), build metadata, or malformed input.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
        let mut parts = s.split('.');
        let parse_part = |p: Option<&str>| -> Option<u32> {
            let p = p?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u32>().ok()
        };
        let major = parse_part(parts.next())?;
        let minor = parse_part(parts.next())?;
        let patch = parse_part(parts.next())?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Validated release download metadata parsed from GitHub Releases API JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub version: Version,
    pub installer_name: String,
    pub installer_url: String,
    pub checksums_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Returns true iff `name` is a single safe basename of the form `Livepaper-Setup-<ver>.exe`
/// with no path separators, traversal segments, drive specifiers, or unexpected characters.
pub fn is_safe_installer_name(name: &str) -> bool {
    if !name.starts_with(INSTALLER_PREFIX) || !name.ends_with(INSTALLER_SUFFIX) {
        return false;
    }
    if name.len() <= INSTALLER_PREFIX.len() + INSTALLER_SUFFIX.len() {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") || name.contains(':') || name.contains('\0') {
        return false;
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

fn is_trusted_github_https_url(url: &str) -> bool {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace() || b == b'\\' || b == b'#') {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let authority = match rest.find(['/', '?']) {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some((h, port)) = authority.split_once(':') {
        if port != "443" {
            return false;
        }
        h
    } else {
        authority
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.starts_with('-')
        || host.ends_with('-')
        || host.contains("..")
        || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    lower == "github.com" || (lower.ends_with(".githubusercontent.com") && lower.len() > ".githubusercontent.com".len())
}

/// Parses a GitHub `/releases/latest` JSON payload into a validated `ReleaseAsset`.
pub fn parse_github_release(json: &str) -> Result<ReleaseAsset, String> {
    let rel: GhRelease = serde_json::from_str(json).map_err(|e| format!("invalid release JSON: {e}"))?;
    if rel.draft {
        return Err("release is a draft".into());
    }
    if rel.prerelease {
        return Err("release is a prerelease".into());
    }
    let version = Version::parse(&rel.tag_name)
        .ok_or_else(|| format!("invalid or prerelease version tag: {}", rel.tag_name))?;

    let expected_name = format!("{INSTALLER_PREFIX}{version}{INSTALLER_SUFFIX}");
    let installer = rel
        .assets
        .iter()
        .find(|a| a.name == expected_name && is_safe_installer_name(&a.name))
        .ok_or_else(|| format!("release {version} has no {expected_name} installer asset"))?;

    let checksums = rel
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET_NAME)
        .ok_or_else(|| format!("release {version} has no {CHECKSUMS_ASSET_NAME} asset"))?;

    if !is_trusted_github_https_url(&installer.browser_download_url) {
        return Err("installer download URL must be a trusted GitHub https:// URL".into());
    }
    if !is_trusted_github_https_url(&checksums.browser_download_url) {
        return Err("checksums download URL must be a trusted GitHub https:// URL".into());
    }

    Ok(ReleaseAsset {
        version,
        installer_name: installer.name.clone(),
        installer_url: installer.browser_download_url.clone(),
        checksums_url: checksums.browser_download_url.clone(),
    })
}

/// Returns true iff `s` is a 64-character ASCII hexadecimal SHA-256 digest.
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses a standard `SHA256SUMS.txt` file (`<64-hex>  <filename>` or `<64-hex> *<filename>`)
/// and returns the lowercase 64-char hex digest for an exact `filename` match.
pub fn parse_sha256_sums(text: &str, filename: &str) -> Option<String> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((hash, rest)) = line.split_once([' ', '\t']) else {
            continue;
        };
        if !is_valid_sha256_hex(hash) {
            continue;
        }
        let name = rest.trim_start_matches([' ', '\t']);
        let name = name.strip_prefix('*').unwrap_or(name);
        if name == filename {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Metadata persisted in `%LOCALAPPDATA%\Livepaper\updates\staged.json` once an
/// update installer has been downloaded and verified.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedUpdate {
    pub version: String,
    pub installer_name: String,
    pub sha256: String,
    #[serde(default)]
    pub attempts: u32,
}

/// Path to `staged.json` inside `updates_dir`.
pub fn staged_manifest_path(updates_dir: &Path) -> PathBuf {
    updates_dir.join(STAGED_MANIFEST_FILE)
}

/// Confines `installer_name` strictly to a direct child of `updates_dir`.
pub fn safe_installer_path(updates_dir: &Path, installer_name: &str) -> Option<PathBuf> {
    if !is_safe_installer_name(installer_name) {
        return None;
    }
    Some(updates_dir.join(installer_name))
}

impl StagedUpdate {
    pub fn load(updates_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(staged_manifest_path(updates_dir)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Writes `staged.json` atomically via `staged.json.tmp` with `sync_all` durability.
    pub fn save(&self, updates_dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(updates_dir)?;
        let path = staged_manifest_path(updates_dir);
        let tmp = updates_dir.join("staged.json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let write_res = (|| -> io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            io::Write::write_all(&mut file, text.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// Removes `staged.json`, temp files, and staged installer binaries inside `updates_dir`.
    pub fn clear(updates_dir: &Path) {
        let _ = std::fs::remove_file(staged_manifest_path(updates_dir));
        let _ = std::fs::remove_file(updates_dir.join("staged.json.tmp"));
        if let Ok(entries) = std::fs::read_dir(updates_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with(INSTALLER_PREFIX) || name.ends_with(".part") {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}

/// Decides whether an automatic background update check is due.
pub fn should_auto_check(auto_update: bool, battery_saver: bool, last_check: i64, now: i64) -> bool {
    if !auto_update || battery_saver {
        return false;
    }
    if last_check <= 0 {
        return true;
    }
    now.saturating_sub(last_check) >= CHECK_INTERVAL_SECS
}

/// Silent Inno Setup arguments matching `installer/livepaper.iss`.
pub fn installer_silent_args(relaunch_background: bool) -> Vec<String> {
    let mut args = vec![
        "/VERYSILENT".to_owned(),
        "/SUPPRESSMSGBOXES".to_owned(),
        "/NORESTART".to_owned(),
        "/CLOSEAPPLICATIONS".to_owned(),
        "/SP-".to_owned(),
    ];
    args.push(if relaunch_background { "/BACKGROUND" } else { "/LAUNCH" }.to_owned());
    args
}

/// Startup decision for any staged update in `updates_dir`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagedDecision {
    /// Valid, verified newer installer ready to run.
    Apply(PathBuf, Version),
    /// Stale, already-installed, tampered, or loop-broken staged state to clean up.
    CleanupStale,
    /// No staged update present.
    None,
}

/// Validates any staged update before applying it on startup.
pub fn validate_staged_for_apply(
    updates_dir: &Path,
    current_version: &Version,
    hash_fn: impl Fn(&Path) -> io::Result<String>,
) -> StagedDecision {
    let manifest_path = staged_manifest_path(updates_dir);
    if !manifest_path.exists() {
        return StagedDecision::None;
    }
    let Some(staged) = StagedUpdate::load(updates_dir) else {
        return StagedDecision::CleanupStale;
    };
    let Some(staged_ver) = Version::parse(&staged.version) else {
        return StagedDecision::CleanupStale;
    };
    if staged_ver <= *current_version {
        return StagedDecision::CleanupStale;
    }
    if staged.attempts >= 1 {
        return StagedDecision::CleanupStale;
    }
    if !is_valid_sha256_hex(&staged.sha256) {
        return StagedDecision::CleanupStale;
    }
    let Some(installer_path) = safe_installer_path(updates_dir, &staged.installer_name) else {
        return StagedDecision::CleanupStale;
    };
    if !installer_path.is_file() {
        return StagedDecision::CleanupStale;
    }
    match hash_fn(&installer_path) {
        Ok(actual) if actual.eq_ignore_ascii_case(&staged.sha256) => {
            StagedDecision::Apply(installer_path, staged_ver)
        }
        _ => StagedDecision::CleanupStale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::tempdir_in_target;

    const VALID_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn sample_release_json(tag: &str, draft: bool, prerelease: bool, installer_name: &str, installer_url: &str, sums_url: &str) -> String {
        serde_json::json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "assets": [
                {
                    "name": "livepaper-portable.zip",
                    "browser_download_url": "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/livepaper-portable.zip"
                },
                {
                    "name": installer_name,
                    "browser_download_url": installer_url
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": sums_url
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn version_parse_and_ordering() {
        let v010 = Version::parse("0.1.0").unwrap();
        let v020 = Version::parse("v0.2.0").unwrap();
        let v0100 = Version::parse("V0.10.0").unwrap();
        let v100 = Version::parse(" 1.0.0 ").unwrap();

        assert_eq!(v020.to_string(), "0.2.0");
        assert!(v010 < v020);
        assert!(v020 < v0100);
        assert!(v0100 < v100);

        for bad in [
            "",
            "v",
            "0.2",
            "0.2.0.0",
            "v0.2.0-beta.1",
            "0.2.0-rc1",
            "0.2.0+build",
            "vv0.2.0",
            "-0.2.0",
            "+0.2.0",
            "a.b.c",
        ] {
            assert_eq!(Version::parse(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn parse_github_release_valid_hosts() {
        for (installer_url, sums_url) in [
            (
                "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
                "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/SHA256SUMS.txt",
            ),
            (
                "https://objects.githubusercontent.com/github-production-release-asset-1/Livepaper-Setup-0.3.0.exe?sig=abc",
                "https://release-assets.githubusercontent.com:443/SHA256SUMS.txt",
            ),
            (
                "https://GITHUB.COM/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
                "https://OBJECTS.GITHUBUSERCONTENT.COM/SHA256SUMS.txt",
            ),
        ] {
            let json = sample_release_json("v0.3.0", false, false, "Livepaper-Setup-0.3.0.exe", installer_url, sums_url);
            let asset = parse_github_release(&json).unwrap_or_else(|e| panic!("expected valid release for {installer_url}: {e}"));
            assert_eq!(asset.version, Version { major: 0, minor: 3, patch: 0 });
            assert_eq!(asset.installer_name, "Livepaper-Setup-0.3.0.exe");
            assert_eq!(asset.installer_url, installer_url);
            assert_eq!(asset.checksums_url, sums_url);
        }
    }

    #[test]
    fn parse_github_release_rejects_draft_and_prerelease() {
        let draft = sample_release_json(
            "v0.3.0",
            true,
            false,
            "Livepaper-Setup-0.3.0.exe",
            "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
            "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/SHA256SUMS.txt",
        );
        assert!(parse_github_release(&draft).is_err());

        let pre = sample_release_json(
            "v0.3.0",
            false,
            true,
            "Livepaper-Setup-0.3.0.exe",
            "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
            "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/SHA256SUMS.txt",
        );
        assert!(parse_github_release(&pre).is_err());

        let pre_tag = sample_release_json(
            "v0.3.0-rc.1",
            false,
            false,
            "Livepaper-Setup-0.3.0.exe",
            "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
            "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/SHA256SUMS.txt",
        );
        assert!(parse_github_release(&pre_tag).is_err());
    }

    #[test]
    fn parse_github_release_rejects_path_traversal_variant_names_and_untrusted_urls() {
        let good_installer = "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe";
        let good_sums = "https://github.com/khasim007q/livepaper/releases/download/v0.3.0/SHA256SUMS.txt";

        for bad_name in [
            "Livepaper-Setup-../../evil.exe",
            "Livepaper-Setup-..\\evil.exe",
            "Livepaper-Setup-0.3.0/foo.exe",
            "Livepaper-Setup-.exe",
            "evil.exe",
            // Exact match required: non-matching variant must be rejected when Livepaper-Setup-0.3.0.exe is absent.
            "Livepaper-Setup-0.3.0-arm64.exe",
            "Livepaper-Setup-0.2.0.exe",
        ] {
            let json = sample_release_json("v0.3.0", false, false, bad_name, good_installer, good_sums);
            assert!(parse_github_release(&json).is_err(), "must reject {bad_name:?}");
        }

        for bad_url in [
            "http://github.com/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
            "https://evil.example.com/Livepaper-Setup-0.3.0.exe",
            "https://127.0.0.1:8443/Livepaper-Setup-0.3.0.exe",
            "https://github.com:8443/khasim007q/livepaper/releases/download/v0.3.0/Livepaper-Setup-0.3.0.exe",
            "https://user@github.com/Livepaper-Setup-0.3.0.exe",
            "https://github.com@evil.example.com/Livepaper-Setup-0.3.0.exe",
            "https://evilgithubusercontent.com/Livepaper-Setup-0.3.0.exe",
            "https://.githubusercontent.com/Livepaper-Setup-0.3.0.exe",
            "https://fake.github.com/Livepaper-Setup-0.3.0.exe",
        ] {
            let bad_inst = sample_release_json("v0.3.0", false, false, "Livepaper-Setup-0.3.0.exe", bad_url, good_sums);
            assert!(parse_github_release(&bad_inst).is_err(), "must reject installer url {bad_url:?}");

            let bad_cs = sample_release_json("v0.3.0", false, false, "Livepaper-Setup-0.3.0.exe", good_installer, bad_url);
            assert!(parse_github_release(&bad_cs).is_err(), "must reject checksums url {bad_url:?}");
        }
    }

    #[test]
    fn parse_sha256_sums_supports_text_binary_and_utf8_bom() {
        let upper = VALID_HASH.to_ascii_uppercase();
        let text = format!(
            "# comment line\n\
             malformed-line-without-spaces\n\
             deadbeef  wrong-len.exe\n\
             {upper}  Livepaper-Setup-0.3.0.exe\r\n\
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa *Livepaper-Setup-0.3.1.exe\n"
        );
        assert_eq!(parse_sha256_sums(&text, "Livepaper-Setup-0.3.0.exe").as_deref(), Some(VALID_HASH));
        assert_eq!(
            parse_sha256_sums(&text, "Livepaper-Setup-0.3.1.exe").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(parse_sha256_sums(&text, "Livepaper-Setup-0.3.0.exe.sig"), None);
        assert_eq!(parse_sha256_sums(&text, "wrong-len.exe"), None);

        // Leading UTF-8 BOM on the first line (e.g. PowerShell Set-Content -Encoding UTF8) must parse cleanly.
        let bom_text = format!("\u{FEFF}{VALID_HASH}  Livepaper-Setup-0.3.0.exe\r\n");
        assert_eq!(parse_sha256_sums(&bom_text, "Livepaper-Setup-0.3.0.exe").as_deref(), Some(VALID_HASH));
    }

    #[test]
    fn safe_installer_path_rejects_traversal() {
        let dir = Path::new(r"C:\Users\test\AppData\Local\Livepaper\updates");
        assert_eq!(
            safe_installer_path(dir, "Livepaper-Setup-0.3.0.exe"),
            Some(dir.join("Livepaper-Setup-0.3.0.exe"))
        );
        for bad in [
            "../Livepaper-Setup-0.3.0.exe",
            "..\\Livepaper-Setup-0.3.0.exe",
            "Livepaper-Setup-..0.3.0.exe",
            "Livepaper-Setup-0.3.0.exe\\..\\x.exe",
            "C:\\Livepaper-Setup-0.3.0.exe",
            "Livepaper-Setup-0.3.0.bat",
            "other.exe",
        ] {
            assert_eq!(safe_installer_path(dir, bad), None, "must reject {bad:?}");
        }
    }

    #[test]
    fn staged_update_save_load_and_clear() {
        let dir = tempdir_in_target();
        let staged = StagedUpdate {
            version: "0.3.0".into(),
            installer_name: "Livepaper-Setup-0.3.0.exe".into(),
            sha256: VALID_HASH.into(),
            attempts: 0,
        };
        staged.save(&dir).unwrap();
        std::fs::write(dir.join("Livepaper-Setup-0.3.0.exe"), b"installer").unwrap();
        std::fs::write(dir.join("Livepaper-Setup-0.3.0.exe.part"), b"partial").unwrap();

        assert_eq!(StagedUpdate::load(&dir), Some(staged));

        StagedUpdate::clear(&dir);
        assert_eq!(StagedUpdate::load(&dir), None);
        assert!(!staged_manifest_path(&dir).exists());
        assert!(!dir.join("Livepaper-Setup-0.3.0.exe").exists());
        assert!(!dir.join("Livepaper-Setup-0.3.0.exe.part").exists());
    }

    #[test]
    fn validate_staged_apply_happy_path_and_failures() {
        let current = Version { major: 0, minor: 2, patch: 0 };

        // No staged manifest -> None.
        let empty = tempdir_in_target();
        assert_eq!(
            validate_staged_for_apply(&empty, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::None
        );

        // Happy path (case-insensitive hash match).
        let dir = tempdir_in_target();
        let installer = dir.join("Livepaper-Setup-0.3.0.exe");
        std::fs::write(&installer, b"fake-setup").unwrap();
        let staged = StagedUpdate {
            version: "0.3.0".into(),
            installer_name: "Livepaper-Setup-0.3.0.exe".into(),
            sha256: VALID_HASH.into(),
            attempts: 0,
        };
        staged.save(&dir).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.to_ascii_uppercase())),
            StagedDecision::Apply(installer.clone(), Version { major: 0, minor: 3, patch: 0 })
        );

        // Tampered hash -> CleanupStale.
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok("f".repeat(64))),
            StagedDecision::CleanupStale
        );

        // Loop-breaker: attempts >= 1 -> CleanupStale.
        let mut tried = staged.clone();
        tried.attempts = 1;
        tried.save(&dir).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::CleanupStale
        );

        // Same version -> CleanupStale.
        let mut same = staged.clone();
        same.version = "0.2.0".into();
        same.save(&dir).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::CleanupStale
        );

        // Downgrade -> CleanupStale.
        let mut older = staged.clone();
        older.version = "0.1.9".into();
        older.save(&dir).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::CleanupStale
        );

        // Path traversal inside tampered staged.json -> CleanupStale.
        let mut evil = staged.clone();
        evil.installer_name = "../evil.exe".into();
        evil.save(&dir).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::CleanupStale
        );

        // Missing installer binary -> CleanupStale.
        staged.save(&dir).unwrap();
        std::fs::remove_file(&installer).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::CleanupStale
        );

        // Corrupt staged.json -> CleanupStale.
        std::fs::write(staged_manifest_path(&dir), "{broken").unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok(VALID_HASH.into())),
            StagedDecision::CleanupStale
        );
    }

    #[test]
    fn auto_check_cadence_and_battery_saver() {
        assert!(!should_auto_check(false, false, 0, 1_000_000));
        assert!(!should_auto_check(true, true, 0, 1_000_000));
        assert!(should_auto_check(true, false, 0, 100));
        assert!(!should_auto_check(true, false, 1_000, 1_000 + CHECK_INTERVAL_SECS - 1));
        assert!(should_auto_check(true, false, 1_000, 1_000 + CHECK_INTERVAL_SECS));
        assert!(!should_auto_check(true, true, 1_000, 1_000 + CHECK_INTERVAL_SECS + 500));
    }

    #[test]
    fn silent_installer_args_match_relaunch_mode() {
        let bg = installer_silent_args(true);
        assert_eq!(
            bg,
            vec!["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS", "/SP-", "/BACKGROUND"]
        );
        let fg = installer_silent_args(false);
        assert_eq!(
            fg,
            vec!["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS", "/SP-", "/LAUNCH"]
        );
    }

    #[test]
    fn is_valid_sha256_hex_enforces_64_ascii_hex_chars() {
        assert!(is_valid_sha256_hex(VALID_HASH));
        assert!(is_valid_sha256_hex(&VALID_HASH.to_ascii_uppercase()));
        assert!(!is_valid_sha256_hex(""));
        assert!(!is_valid_sha256_hex(&VALID_HASH[..63]));
        assert!(!is_valid_sha256_hex(&format!("{VALID_HASH}0")));
        assert!(!is_valid_sha256_hex(&format!("{}g", &VALID_HASH[..63])));
        assert!(!is_valid_sha256_hex(&format!("{} ", &VALID_HASH[..63])));
        assert!(!is_valid_sha256_hex(&format!("{}é", &VALID_HASH[..62])));
    }

    #[test]
    fn staged_update_save_atomic_overwrite_leaves_no_tmp() {
        let dir = tempdir_in_target();
        let first = StagedUpdate {
            version: "0.3.0".into(),
            installer_name: "Livepaper-Setup-0.3.0.exe".into(),
            sha256: VALID_HASH.into(),
            attempts: 0,
        };
        first.save(&dir).unwrap();
        assert!(!dir.join("staged.json.tmp").exists());

        let mut second = first.clone();
        second.attempts = 1;
        second.save(&dir).unwrap();
        assert!(!dir.join("staged.json.tmp").exists());
        assert_eq!(StagedUpdate::load(&dir), Some(second));
    }

    #[test]
    fn validate_staged_rejects_malformed_sha256() {
        let current = Version { major: 0, minor: 2, patch: 0 };
        let dir = tempdir_in_target();
        let installer = dir.join("Livepaper-Setup-0.3.0.exe");
        std::fs::write(&installer, b"fake-setup").unwrap();

        let bad_sha = StagedUpdate {
            version: "0.3.0".into(),
            installer_name: "Livepaper-Setup-0.3.0.exe".into(),
            sha256: "not-a-valid-sha256".into(),
            attempts: 0,
        };
        bad_sha.save(&dir).unwrap();
        assert_eq!(
            validate_staged_for_apply(&dir, &current, |_| Ok("not-a-valid-sha256".into())),
            StagedDecision::CleanupStale
        );
    }
}
