mod commands;

use anyhow::Result;
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use deckshare_core::{
    cancel,
    config::{AppConfig, AppPaths},
    logging::{self, LogConfig, LogFormat},
};
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
enum CliLogFormat {
    Compact,
    Pretty,
    Json,
}

impl From<CliLogFormat> for LogFormat {
    fn from(v: CliLogFormat) -> Self {
        match v {
            CliLogFormat::Compact => LogFormat::Compact,
            CliLogFormat::Pretty => LogFormat::Pretty,
            CliLogFormat::Json => LogFormat::Json,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "deckshare",
    version,
    about = "DeckShare — Nintendo Switch 2 local GameShare CLI for Steam Deck and Linux"
)]
struct Cli {
    /// Override the configuration directory (default: ~/.config/deckshare)
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,

    /// Increase log verbosity (-v for debug, -vv for trace)
    #[arg(short, long, action = ArgAction::Count, global = true)]
    verbose: u8,

    /// Suppress informational logs (warnings and errors only)
    #[arg(short, long, global = true)]
    quiet: bool,

    /// Log output format
    #[arg(long, value_enum, global = true)]
    log_format: Option<CliLogFormat>,

    /// Optional file path to mirror logs to
    #[arg(long, global = true)]
    log_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start a live GameShare session directly using a wireless adapter or ESP32 bridge
    Play(commands::session::PlayArgs),
    /// Passively scan nearby Switch 2 GameShare rooms
    Scan(commands::session::ScanArgs),
    /// Fetch game cover icon and host/member avatars from a GameShare room
    Preview(commands::session::PreviewArgs),
    /// Detect wireless network adapters and check GameShare LDN compatibility
    Iface(commands::iface::IfaceCmd),
    /// Manage yuzu/Ryujinx-style 8-slot virtual & physical controllers
    Controller(commands::controller::ControllerCmd),
    /// Configure participant display name and 180x180 JPEG avatar
    Profile(commands::profile_cfg::ProfileCmd),
    /// Inspect, initialize, edit, or open the configuration & keys directory
    Config(commands::profile_cfg::ConfigCmd),
    /// Inspect, import, or extract prod.keys and GameShare passphrases
    Keys(commands::profile_cfg::KeysCmd),
    /// One-time root installation and status check for passwordless Wi-Fi operations
    Setup(commands::profile_cfg::SetupCmd),
    /// Run a comprehensive read-only environment & hardware diagnostic
    Doctor(commands::profile_cfg::DoctorArgs),
    /// Replay a local H.264 Annex B video or Ethernet LSP capture offline
    Replay(commands::session::ReplayArgs),
    /// Analyze an Ethernet LSP pcap offline and optionally extract H.264 video
    Diagnose(commands::session::DiagnoseArgs),
    /// ESP32 / FX2LP hardware bridge utilities
    Bridge(commands::session::BridgeCmd),
    /// Inspect or control a live DeckShare session over the local Unix socket
    Ctl(commands::ctl::CtlCmd),
}

fn main() -> Result<()> {
    cancel::install()?;
    let cli = Cli::parse();
    let paths = AppPaths::resolve(cli.config_dir.as_deref())?;
    let cfg = AppConfig::load(&paths).unwrap_or_default();

    let log_cfg = LogConfig {
        verbosity: cli.verbose,
        quiet: cli.quiet,
        format: cli.log_format.map(Into::into).unwrap_or(cfg.logging.format),
        log_file: cli.log_file,
    };
    logging::init(&log_cfg)?;

    match cli.command {
        Command::Play(args) => commands::session::run_play(&paths, &args),
        Command::Scan(args) => commands::session::run_scan(&paths, &args),
        Command::Preview(args) => commands::session::run_preview(&paths, &args),
        Command::Iface(cmd) => commands::iface::run(&paths, cmd),
        Command::Controller(cmd) => commands::controller::run(&paths, cmd),
        Command::Profile(cmd) => commands::profile_cfg::run_profile(&paths, cmd),
        Command::Config(cmd) => commands::profile_cfg::run_config(&paths, cmd),
        Command::Keys(cmd) => commands::profile_cfg::run_keys(&paths, cmd),
        Command::Setup(cmd) => commands::profile_cfg::run_setup(cmd),
        Command::Doctor(args) => commands::profile_cfg::run_doctor(&paths, &args),
        Command::Replay(args) => commands::session::run_replay(&args),
        Command::Diagnose(args) => commands::session::run_diagnose(&args),
        Command::Bridge(cmd) => commands::session::run_bridge_cmd(&paths, cmd),
        Command::Ctl(cmd) => commands::ctl::run(&paths, cmd),
    }
}
