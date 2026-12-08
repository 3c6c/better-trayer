use std::io;
use std::path::PathBuf;

use anyhow::{Result, bail};
use better_trayer::daemon::{DaemonOptions, run_daemon};
use better_trayer::ipc::{
    IpcRequest, IpcResponse, SpacerFormat, default_socket_path, send_request, stream_spacer,
};
use better_trayer::model::Visibility;
use better_trayer::platform::ActiveBackend;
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

impl From<VisibilityArg> for Visibility {
    fn from(v: VisibilityArg) -> Self {
        match v {
            VisibilityArg::Visible => Self::Visible,
            VisibilityArg::Collapsed => Self::Collapsed,
            VisibilityArg::Hidden => Self::Hidden,
        }
    }
}

impl From<SpacerCliFormat> for SpacerFormat {
    fn from(f: SpacerCliFormat) -> Self {
        match f {
            SpacerCliFormat::Polybar => Self::Polybar,
            SpacerCliFormat::Xmobar => Self::Xmobar,
            SpacerCliFormat::Plain => Self::Plain,
            SpacerCliFormat::Json => Self::Json,
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();

    let Some(cmd) = cli.command else {
        let backend = match cli.backend {
            BackendChoice::Auto => None,
            BackendChoice::X11 => Some(ActiveBackend::X11),
            BackendChoice::Wayland => Some(ActiveBackend::Wayland),
        };
        return run_daemon(DaemonOptions {
            backend,
            replace_tray: cli.replace,
            config_path: cli.config,
        });
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let sock = default_socket_path();

    rt.block_on(async move {
        match cmd {
            Command::Toggle => expect_ok(send_request(&sock, &IpcRequest::Toggle).await?),
            Command::Open => expect_ok(send_request(&sock, &IpcRequest::Open).await?),
            Command::Close => expect_ok(send_request(&sock, &IpcRequest::Close).await?),
            Command::Reload => expect_ok(send_request(&sock, &IpcRequest::Reload).await?),
            Command::Set { id, visibility } => expect_ok(
                send_request(
                    &sock,
                    &IpcRequest::SetVisibility {
                        id,
                        visibility: visibility.into(),
                    },
                )
                .await?,
            ),
            Command::Status { format } => match send_request(&sock, &IpcRequest::Status).await? {
                IpcResponse::Status(st) => {
                    match format {
                        OutputFormat::Plain => {
                            println!(
                                "width={} visible={} collapsed={} hidden={} open={}",
                                st.width, st.visible, st.collapsed, st.hidden, st.open
                            );
                        }
                        OutputFormat::Json => println!("{}", serde_json::to_string(&st)?),
                    }
                    Ok(())
                }
                IpcResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected IPC response: {other:?}"),
            },
            Command::List => match send_request(&sock, &IpcRequest::List).await? {
                IpcResponse::List { items } => {
                    for it in items {
                        let vis = match it.visibility {
                            Visibility::Visible => "visible",
                            Visibility::Collapsed => "collapsed",
                            Visibility::Hidden => "hidden",
                        };
                        let state = if it.running { "running" } else { "stopped" };
                        println!("{}\t{vis}\t{state}\t{}", it.id, it.name);
                    }
                    Ok(())
                }
                IpcResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected IPC response: {other:?}"),
            },
            Command::Spacer { format } => {
                let mut stdout = io::stdout().lock();
                stream_spacer(&sock, format.into(), &mut stdout).await
            }
        }
    })
}

fn expect_ok(resp: IpcResponse) -> Result<()> {
    match resp {
        IpcResponse::Ok => Ok(()),
        IpcResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected IPC response: {other:?}"),
    }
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
