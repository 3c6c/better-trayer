use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "better-trayer",
    version,
    about = "Universal Linux system tray manager"
)]
struct Cli {
    /// Display backend override.
    #[arg(long, value_enum, default_value_t = BackendChoice::Auto)]
    backend: BackendChoice,

    /// Replace an existing X11 system tray owner on startup.
    #[arg(long)]
    replace: bool,

    /// Path to config.toml (defaults to ~/.config/better-trayer/config.toml).
    #[arg(long)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BackendChoice {
    Auto,
    X11,
    Wayland,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
enum Command {
    Toggle,
    Open,
    Close,
    Status {
        #[arg(long, value_enum, default_value_t = OutputFormat::Plain)]
        format: OutputFormat,
    },
    Spacer {
        #[arg(long, value_enum, default_value_t = SpacerCliFormat::Polybar)]
        format: SpacerCliFormat,
    },
    List,
    Set {
        id: String,
        #[arg(value_enum)]
        visibility: VisibilityArg,
    },
    Reload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Plain,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SpacerCliFormat {
    Polybar,
    Xmobar,
    Plain,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum VisibilityArg {
    Visible,
    Collapsed,
    Hidden,
}

// stub: never returns Err yet, stays fallible for the daemon wiring in later tasks
#[allow(clippy::unnecessary_wraps)]
fn main() -> Result<()> {
    let cli = Cli::parse();
    let _ = cli;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_daemon_and_subcommands() {
        let daemon = Cli::try_parse_from(["better-trayer", "--replace"]).expect("daemon args");
        assert!(daemon.replace);
        assert_eq!(daemon.command, None);

        let spacer = Cli::try_parse_from(["better-trayer", "spacer", "--format", "xmobar"])
            .expect("spacer args");
        assert_eq!(
            spacer.command,
            Some(Command::Spacer {
                format: SpacerCliFormat::Xmobar
            })
        );

        let set =
            Cli::try_parse_from(["better-trayer", "set", "copyq", "collapsed"]).expect("set args");
        assert_eq!(
            set.command,
            Some(Command::Set {
                id: "copyq".to_owned(),
                visibility: VisibilityArg::Collapsed,
            })
        );
    }
}
