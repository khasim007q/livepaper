//! Command-line switches for `livepaper.exe`. With none it runs the tray app.

#[derive(Debug, PartialEq, Eq)]
pub enum Cli {
    /// Run the tray app.
    Run,
    /// `--autostart on|off`: set "Start with Windows", then exit (used by the installer).
    Autostart(bool),
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Cli, String> {
    match args {
        [] => Ok(Cli::Run),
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
    fn no_args_runs_the_app() {
        assert_eq!(parse(&args(&[])), Ok(Cli::Run));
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
    }
}
