//! Well-known locations for Livepaper's files.

use std::path::PathBuf;

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Livepaper")
}

/// `%APPDATA%\Livepaper\config.toml`
pub fn config_path() -> PathBuf {
    env_dir("APPDATA").join("config.toml")
}

/// `%LOCALAPPDATA%\Livepaper\cache`
pub fn cache_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("cache")
}

/// `%LOCALAPPDATA%\Livepaper\telemetry`
pub fn telemetry_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("telemetry")
}

/// `%LOCALAPPDATA%\Livepaper\crash.log`
pub fn crash_log_path() -> PathBuf {
    env_dir("LOCALAPPDATA").join("crash.log")
}

/// `%LOCALAPPDATA%\Livepaper\updates`
pub fn updates_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("updates")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_dir_lives_under_livepaper() {
        let p = updates_dir();
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("updates"));
        assert_eq!(p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()), Some("Livepaper"));
    }
}
