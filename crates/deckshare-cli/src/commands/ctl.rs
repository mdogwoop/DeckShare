//! CLI client (`deckshare ctl`) for inspecting or controlling a running DeckShare session
//! over the local Unix domain socket.
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use deckshare_core::config::AppPaths;
use deckshare_ipc::{ControlClient, ControlRequest, ControlResponse, default_socket_path};

#[derive(Args)]
pub struct CtlCmd {
    #[command(subcommand)]
    action: CtlAction,
}

#[derive(Subcommand)]
enum CtlAction {
    /// Check whether a DeckShare session control server is reachable
    Ping,
    /// Print the current live session state as JSON
    Status,
    /// Mute or unmute live audio output (`on` or `off`)
    Mute {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Toggle the minimal in-stream FPS indicator (`on` or `off`)
    Fps {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Switch virtual controller model (`pro`, `joycon-dual`, `joycon-left`, `joycon-right`, `handheld`)
    Model {
        model: String,
        #[arg(long, default_value = "p1")]
        slot: String,
    },
    /// Toggle Nintendo positional ABXY mapping (`on` or `off`)
    Abxy {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Gracefully disconnect from the active GameShare session and restore Wi-Fi
    Disconnect,
}

pub fn run(paths: &AppPaths, cmd: CtlCmd) -> Result<()> {
    let client = ControlClient::new(default_socket_path(paths));
    let req = match cmd.action {
        CtlAction::Ping => ControlRequest::Ping,
        CtlAction::Status => ControlRequest::GetState,
        CtlAction::Mute { state } => ControlRequest::SetAudioMuted {
            muted: state == "on",
        },
        CtlAction::Fps { state } => ControlRequest::SetFpsOverlay {
            enabled: state == "on",
        },
        CtlAction::Model { model, slot } => ControlRequest::SetControllerModel { slot, model },
        CtlAction::Abxy { state } => ControlRequest::SetNintendoAbxy {
            enabled: state == "on",
        },
        CtlAction::Disconnect => ControlRequest::Disconnect,
    };

    match client.send(&req)? {
        ControlResponse::Pong { version } => {
            println!("pong (ipc protocol v{version})");
            Ok(())
        }
        ControlResponse::Ok { state } => {
            println!("{}", serde_json::to_string_pretty(&state)?);
            Ok(())
        }
        ControlResponse::Error { message } => bail!("{message}"),
    }
}
