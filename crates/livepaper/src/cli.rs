//! Command-line switches for `livepaper.exe`.
//!
//! - No arguments: launch Livepaper and open the Manager window.
//! - `--background`: launch quietly in the system tray (used by Windows startup).
//! - `--autostart on|off`: configure "Start with Windows" and exit (used by the installer).

#[derive(Debug, PartialEq, Eq)]
pub enum Cli {
    /// Run Livepaper (`background = false` opens the Manager window; `true` starts in the tray).
    Run { background: bool },
    /// `--autostart on|off`: set "Start with Windows", then exit (used by the installer).
    Autostart(bool),
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Cli, String> {
    match args {
        [] => Ok(Cli::Run { background: false }),
        [flag] if flag == "--background" => Ok(Cli::Run { background: true }),
        [flag, value] if flag == "--autostart" => match value.to_ascii_lowercase().as_str() {
            "on" => Ok(Cli::Autostart(true)),
            "off" => Ok(Cli::Autostart(false)),
            _ => Err(format!("--autostart needs on or off, not {value}")),
        },
        _ => Err(format!("unknown arguments: {}", args.join(" "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_args_runs_in_foreground() {
        assert_eq!(parse(&args(&[])), Ok(Cli::Run { background: false }));
    }

    #[test]
    fn background_flag_runs_in_background() {
        assert_eq!(parse(&args(&["--background"])), Ok(Cli::Run { background: true }));
    }

    #[test]
    fn autostart_on_and_off() {
        assert_eq!(parse(&args(&["--autostart", "on"])), Ok(Cli::Autostart(true)));
        assert_eq!(parse(&args(&["--autostart", "OFF"])), Ok(Cli::Autostart(false)));
    }

    #[test]
    fn bad_args_are_errors() {
        assert!(parse(&args(&["--autostart"])).is_err());
        assert!(parse(&args(&["--autostart", "maybe"])).is_err());
        assert!(parse(&args(&["--frobnicate"])).is_err());
        assert!(parse(&args(&["--autostart", "on", "extra"])).is_err());
        assert!(parse(&args(&["--background", "extra"])).is_err());
    }
}
