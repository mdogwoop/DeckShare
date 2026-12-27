use crate::commands::profile_cfg::parse_video_size;
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use deckshare_bridge::{
    radio::Radio,
    session::{BridgeOptions, Hooks, NativeSockets, RoomProfileEvent, Session, run_bridge},
};
use deckshare_core::{
    config::{AppConfig, AppPaths, atomic_write_private, ensure_private_dir},
    ldn::{self, Host, Keys},
    lrp::{self, MatchingInfo},
    lsp::MediaUnit,
};
use deckshare_input::{
    linux_backend::MultiControllerRuntime,
    model::{AbxyLayout, SlotId, VirtualControllerModel},
    profile_store::{load_profile, save_profile},
};
use deckshare_ipc::{
    ControlAction, ControlServer, PlayerSummary, SessionPhase, SessionState, default_socket_path,
    set_pid_audio_muted,
};
use deckshare_media::{
    diagnose,
    ffplay::{VideoPlayer, run_audio_worker_controlled},
    pcap, preview,
};
use deckshare_wifi::{
    client::{FdHandoffListener, HelperProcess},
    compat::{CompatGrade, assess_all, recommend_adapter},
    inventory::discover_wireless,
    protocol::{HelperEvent, HelperRequest},
};
use std::{
    io::{self, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum TransportMode {
    Wifi,
    Bridge,
}

#[derive(Args)]
pub struct PlayArgs {
    /// Wireless network interface to use (e.g. wlp4s0 or wlan0); auto-selects if omitted
    #[arg(short = 'i', long = "iface")]
    pub iface: Option<String>,
    /// Transport backend (Linux native Wi-Fi or ESP32/FX2LP serial bridge)
    #[arg(long, value_enum, default_value_t = TransportMode::Wifi)]
    pub transport: TransportMode,
    /// Optional LDN channel filter
    #[arg(long)]
    pub channel: Option<u8>,
    /// Optional room capacity filter (2..=8)
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=8))]
    pub capacity: Option<u8>,
    /// Optional 16-digit hexadecimal game ID filter
    #[arg(long)]
    pub game: Option<String>,
    /// Override participant display name for this session
    #[arg(long)]
    pub name: Option<String>,
    /// Requested video size WIDTHxHEIGHT (e.g. 960x540 or 1280x720)
    #[arg(long)]
    pub video_size: Option<String>,
    /// Target receive bitrate ceiling in kbps (600..2000)
    #[arg(long)]
    pub receive_kbps: Option<u32>,
    /// Session duration in seconds (0 = unlimited)
    #[arg(long, default_value_t = 0)]
    pub seconds: u64,
    /// Mute live audio output
    #[arg(long)]
    pub mute: bool,
    /// Decode via FFmpeg without opening an ffplay window
    #[arg(long)]
    pub headless: bool,
    /// Stop after verifying LDN membership and host LRP TCP connectivity
    #[arg(long)]
    pub connect_only: bool,
    /// Skip shared/title passphrase and use stock LDN defaults
    #[arg(long)]
    pub standard: bool,
    /// Allow Wi-Fi session without an active wired Ethernet connection
    #[arg(long)]
    pub allow_no_ethernet: bool,
    /// Controller profile name to use
    #[arg(long)]
    pub controller_profile: Option<String>,
    /// ESP32 bridge serial port (when --transport bridge)
    #[arg(long)]
    pub bridge_port: Option<String>,
    /// ESP32 bridge baud rate (when --transport bridge)
    #[arg(long)]
    pub bridge_baud: Option<u32>,
    /// Stream raw Annex B H.264 video to a local Unix socket (used by embedded GUI player)
    #[arg(long, hide = true)]
    pub video_socket: Option<PathBuf>,
    /// Stream length-prefixed raw Opus audio packets to a local Unix socket (used by embedded GUI player)
    #[arg(long, hide = true)]
    pub audio_socket: Option<PathBuf>,
    /// Optional local helper binary path for development testing
    #[arg(long, hide = true)]
    pub dev_helper: Option<PathBuf>,
}

#[derive(Args)]
pub struct ScanArgs {
    #[arg(short = 'i', long = "iface")]
    pub iface: Option<String>,
    #[arg(long)]
    pub channel: Option<u8>,
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=8))]
    pub capacity: Option<u8>,
    #[arg(long)]
    pub game: Option<String>,
    #[arg(long)]
    pub watch: bool,
    #[arg(long, default_value_t = 1)]
    pub windows: u16,
    #[arg(long)]
    pub allow_no_ethernet: bool,
    #[arg(long)]
    pub json: bool,
    #[arg(long, hide = true)]
    pub dev_helper: Option<PathBuf>,
}

#[derive(Args)]
pub struct PreviewArgs {
    #[arg(short = 'i', long = "iface")]
    pub iface: Option<String>,
    #[arg(long)]
    pub channel: Option<u8>,
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=8))]
    pub capacity: Option<u8>,
    #[arg(long)]
    pub game: Option<String>,
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["host_only", "members"])]
    pub cover_only: bool,
    #[arg(long, conflicts_with_all = ["cover_only", "members"])]
    pub host_only: bool,
    #[arg(long, conflicts_with_all = ["cover_only", "host_only"])]
    pub members: bool,
    #[arg(long)]
    pub allow_no_ethernet: bool,
    #[arg(long, hide = true)]
    pub dev_helper: Option<PathBuf>,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("replay_source").required(true).args(["h264", "pcap"])))]
pub struct ReplayArgs {
    /// Annex B H.264 file to replay offline
    #[arg(long)]
    pub h264: Option<PathBuf>,
    /// Ethernet LSP pcap file to replay offline
    #[arg(long)]
    pub pcap: Option<PathBuf>,
    /// Decode via FFmpeg without opening a display window
    #[arg(long)]
    pub headless: bool,
}

#[derive(Args)]
pub struct DiagnoseArgs {
    pub pcap: PathBuf,
    #[arg(long)]
    pub video_write: Option<PathBuf>,
}

#[derive(Args)]
pub struct BridgeCmd {
    #[command(subcommand)]
    action: BridgeAction,
}

#[derive(Subcommand)]
enum BridgeAction {
    /// Greet an attached ESP32 bridge without scanning Wi-Fi
    DeviceInfo {
        #[arg(long, default_value = "auto")]
        port: String,
        #[arg(long, default_value_t = 115200)]
        baud: u32,
    },
    /// Inspect GameShare matching information from a radiotap pcap
    Inspect {
        pcap: PathBuf,
        #[arg(long)]
        keys: Option<PathBuf>,
    },
}

fn select_wireless_interface(cfg: &AppConfig, explicit: Option<&str>) -> Result<String> {
    let overview = discover_wireless()?;
    let assessments = assess_all(&overview);

    let chosen = if let Some(iface) = explicit {
        iface.to_owned()
    } else if let Some(def) = &cfg.default_interface {
        def.clone()
    } else {
        let best = recommend_adapter(&assessments).context(
            "no compatible wireless adapter found; run `deckshare iface list` to inspect hardware",
        )?;
        tracing::info!(
            iface = %best.adapter.interface,
            compat = best.grade.as_str(),
            "auto-selected wireless adapter"
        );
        best.adapter.interface.clone()
    };

    if let Some(a) = assessments.iter().find(|a| a.adapter.interface == chosen) {
        ensure!(
            a.grade != CompatGrade::Incompatible,
            "wireless adapter `{chosen}` is incompatible with GameShare LDN; run `deckshare iface check {chosen}` for details"
        );
        tracing::info!(
            iface = %chosen,
            chipset = %a.chipset_label,
            driver = a.adapter.driver.as_deref().unwrap_or("unknown"),
            compat = a.grade.as_str(),
            "using wireless adapter"
        );
    }
    Ok(chosen)
}

pub fn run_play(paths: &AppPaths, args: &PlayArgs) -> Result<()> {
    let cfg = AppConfig::load(paths)?;
    let display_name = args
        .name
        .clone()
        .unwrap_or_else(|| cfg.profile.display_name.clone());
    deckshare_core::profile::validate_name(&display_name)?;
    let avatar_jpeg = paths.load_avatar_jpeg()?;

    let (width, height) = match &args.video_size {
        Some(s) => parse_video_size(s)?,
        None => (cfg.video.width, cfg.video.height),
    };
    let receive_kbps = args.receive_kbps.unwrap_or(cfg.video.receive_kbps);
    let mute = args.mute || !cfg.audio.enabled;

    let ctrl_profile_name = args
        .controller_profile
        .clone()
        .unwrap_or_else(|| cfg.active_controller_profile.clone());
    let ctrl_profile = load_profile(paths, &ctrl_profile_name)?;
    let p1 = ctrl_profile.slot(SlotId::P1);
    let virtual_style = p1.virtual_model.to_style();
    let controller_colors = p1.colors.to_rgba_u32()?;

    if args.transport == TransportMode::Bridge {
        let keys = paths.load_prod_keys()?;
        let (passphrase, kind) = paths.read_passphrase(args.game.as_deref())?;
        tracing::info!(passphrase_kind = kind, "loaded credentials for ESP32 bridge");
        return run_bridge(
            &keys,
            &passphrase,
            BridgeOptions {
                name: display_name,
                avatar_jpeg,
                port: args
                    .bridge_port
                    .clone()
                    .unwrap_or_else(|| cfg.bridge.port.clone()),
                baud: args.bridge_baud.unwrap_or(cfg.bridge.baud),
                channels: args
                    .channel
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "1,6,11,36,40,44,48".into()),
                scan_seconds: 30,
                seconds: args.seconds,
                output: None,
                probe_control: false,
                request_session: true,
                link_baud: Some(cfg.bridge.link_baud),
                receive_kbps,
                video_size: (width, height),
                virtual_style,
                controller_colors,
            },
            None,
        );
    }

    // Native Linux Wi-Fi path through the passwordless privileged helper.
    let iface = select_wireless_interface(&cfg, args.iface.as_deref())?;
    let _ = paths.load_prod_keys()?; // Fail fast before touching Wi-Fi.
    let passphrase_path = if args.standard {
        None
    } else {
        let (p, kind) = paths.resolve_passphrase_path(args.game.as_deref())?;
        tracing::info!(passphrase_kind = kind, "verified GameShare passphrase");
        Some(p)
    };

    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.cache_dir.clone())
        .join("deckshare");
    let fd_listener = if args.connect_only {
        None
    } else {
        Some(FdHandoffListener::bind(&runtime_dir)?)
    };

    let req = HelperRequest::Connect {
        interface: iface,
        channel: args.channel,
        capacity: args.capacity,
        game_id: args.game.clone(),
        connect_only: args.connect_only,
        standard_ldn: args.standard,
        allow_no_ethernet: args.allow_no_ethernet || cfg.allow_no_ethernet,
        keys_path: paths.prod_keys.clone(),
        passphrase_path,
        fd_socket: fd_listener.as_ref().map(|l| l.path.clone()),
    };

    let room_cache_dir = paths.cache_dir.join("room");
    let _ = ensure_private_dir(&room_cache_dir);
    let self_avatar_path = if paths.avatar_file.is_file() {
        Some(paths.avatar_file.display().to_string())
    } else {
        let fallback_path = room_cache_dir.join("self.jpg");
        atomic_write_private(&fallback_path, &avatar_jpeg, 0o600)
            .ok()
            .map(|_| fallback_path.display().to_string())
    };

    let mut initial_ipc = SessionState::default();
    initial_ipc.active = true;
    initial_ipc.owner_pid = std::process::id();
    initial_ipc.phase = SessionPhase::Scanning;
    initial_ipc.audio_muted = mute;
    initial_ipc.video_width = width;
    initial_ipc.video_height = height;
    initial_ipc.controller_profile = ctrl_profile_name.clone();
    initial_ipc.p1_model = p1.virtual_model.as_str().to_owned();
    initial_ipc.nintendo_abxy = p1.abxy_layout == AbxyLayout::Nintendo;
    initial_ipc.players = vec![PlayerSummary {
        name: display_name.clone(),
        slot: 1,
        is_host: false,
        is_self: true,
        avatar_path: self_avatar_path.clone(),
    }];

    let (server, receiver) = ControlServer::bind(default_socket_path(paths), initial_ipc)
        .context("cannot start session control; close the existing session first")?;
    let (ipc_server, ipc_rx) = (Some(server), Some(receiver));

    tracing::warn!(
        "Host LRP signature verification is not implemented. Connect only to a Switch 2 you trust."
    );
    let mut helper = HelperProcess::spawn(&req, args.dev_helper.as_deref())?;
    let mut last_room_title: Option<String> = None;
    let mut last_room_capacity: u8 = 2;
    let mut last_room_host_ref: Option<[u8; 16]> = None;
    let mut last_room_variant: u8 = 0;

    fn parse_hex_ref(hex: &str) -> Option<[u8; 16]> {
        let bytes = ldn::unhex(hex).ok()?;
        bytes.try_into().ok()
    }

    while let Some(ev) = helper.next_event()? {
        match ev {
            HelperEvent::Room(r) => {
                last_room_title = Some(r.title.clone());
                last_room_capacity = r.capacity;
                last_room_variant = r.variant;
                if let Some(hr) = r.host_ref.as_deref().and_then(parse_hex_ref) {
                    last_room_host_ref = Some(hr);
                }
                if let Some(srv) = &ipc_server {
                    srv.update_state(|st| {
                        st.phase = SessionPhase::Preview;
                        st.game_title = Some(r.title.clone());
                        st.capacity = r.capacity;
                    });
                }
                println!(
                    "[{}] {}  {}  ch {}  players {}/{}  {}x{} {}fps",
                    r.index, r.title, r.app_id, r.channel, r.players, r.capacity, r.width, r.height, r.fps
                );
            }
            HelperEvent::SelectPrompt { rooms } => {
                use std::io::IsTerminal;
                let choice = if io::stdin().is_terminal() {
                    print!(
                        "Select room number (1..={}), or press Enter to cancel: ",
                        rooms.len()
                    );
                    io::stdout().flush()?;
                    let mut input = String::new();
                    io::stdin().read_line(&mut input)?;
                    input.trim().parse::<usize>().unwrap_or(0)
                } else {
                    tracing::info!(
                        rooms = rooms.len(),
                        "non-interactive session; auto-selecting first discovered GameShare room"
                    );
                    1
                };
                helper.send_choice(choice)?;
            }
            HelperEvent::SocketsReady {
                game_id,
                channel,
                host_ref,
                variant,
                ..
            } => {
                tracing::info!(
                    game_id = %game_id,
                    channel = channel,
                    has_host_ref = host_ref.is_some() || last_room_host_ref.is_some(),
                    "received bound room sockets from Wi-Fi helper"
                );
                let resolved_host_ref = host_ref
                    .as_deref()
                    .and_then(parse_hex_ref)
                    .or(last_room_host_ref);
                let resolved_app_id = u64::from_str_radix(&game_id, 16).ok();
                let resolved_variant = if variant != 0 { variant } else { last_room_variant };
                if let Some(srv) = &ipc_server {
                    srv.update_state(|st| {
                        st.phase = SessionPhase::WaitingHost;
                        if st.game_title.is_none() {
                            st.game_title = last_room_title.clone().or_else(|| Some(game_id.clone()));
                        }
                        st.capacity = last_room_capacity;
                    });
                }
                let listener = fd_listener.as_ref().context("FD listener missing")?;
                let (mut fds, extra_tcp) = listener.accept_session_fds_with_cover()?;
                // Switch 2 only keeps the newest TCP connection per peer; if an older installed
                // helper passed a 5th TCP socket, use that live newest socket as fds[0].
                if let Some(newest_tcp) = extra_tcp {
                    fds[0] = newest_tcp;
                }
                let native = NativeSockets::from_owned_fds(fds)?;
                let play_result = run_live_player(
                    paths,
                    native,
                    &display_name,
                    &avatar_jpeg,
                    self_avatar_path.as_deref(),
                    resolved_host_ref,
                    resolved_app_id,
                    resolved_variant,
                    (width, height),
                    receive_kbps,
                    args.seconds,
                    mute,
                    args.headless,
                    args.video_socket.as_deref(),
                    args.audio_socket.as_deref(),
                    virtual_style,
                    controller_colors,
                    ctrl_profile.clone(),
                    ipc_server.as_ref(),
                    ipc_rx.as_ref(),
                );
                drop(helper);
                return play_result;
            }
            HelperEvent::Error { stage, message } => {
                if let Some(srv) = &ipc_server {
                    srv.update_state(|st| {
                        st.phase = SessionPhase::Error;
                        st.error_message = Some(message.clone());
                    });
                }
                bail!("wireless helper failed at {stage}: {message}");
            }
            HelperEvent::Done { code } => {
                if code == 0 {
                    return Ok(());
                }
                bail!("wireless helper exited with code {code}");
            }
            _ => {}
        }
    }

    let code = helper.finish()?;
    ensure!(code == 0, "wireless helper exited with code {code}");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_live_player(
    paths: &AppPaths,
    net: NativeSockets,
    name: &str,
    avatar_jpeg: &[u8],
    self_avatar_path: Option<&str>,
    known_host_ref: Option<[u8; 16]>,
    game_app_id: Option<u64>,
    game_variant: u8,
    video_size: (u32, u32),
    receive_kbps: u32,
    seconds: u64,
    mute: bool,
    headless: bool,
    video_socket: Option<&Path>,
    audio_socket: Option<&Path>,
    virtual_style: deckshare_core::feedback::VirtualStyle,
    controller_colors: [u32; 4],
    mut ctrl_profile: deckshare_input::model::ControllerProfile,
    ipc_server: Option<&ControlServer>,
    ipc_rx: Option<&mpsc::Receiver<ControlAction>>,
) -> Result<()> {
    let peer = net.peer.octets();
    let (request, self_uid) = lrp::session_request_with_avatar(
        name,
        avatar_jpeg,
        51000,
        51001,
        video_size.0,
        video_size.1,
    )?;

    let room_cache_dir = paths.cache_dir.join("room");
    let _ = ensure_private_dir(&room_cache_dir);
    let (profile_tx, profile_rx) = mpsc::sync_channel::<RoomProfileEvent>(32);
    let mut host_ref: Option<[u8; 16]> = known_host_ref;
    let mut remote_profiles: Vec<([u8; 16], String, Option<String>)> = Vec::new();

    let (video_tx, video_rx) = mpsc::sync_channel::<MediaUnit>(2);
    let stop = Arc::new(AtomicBool::new(false));
    let audio_muted = Arc::new(AtomicBool::new(mute));
    let audio_pid = Arc::new(AtomicU32::new(0));
    let (audio_tx, audio_rx) = mpsc::sync_channel::<MediaUnit>(24);
    let audio_worker = if let Some(sock_path) = audio_socket {
        let mut stream = UnixStream::connect(sock_path).with_context(|| {
            format!(
                "failed to connect embedded GUI audio socket at {}",
                sock_path.display()
            )
        })?;
        Some(thread::spawn(move || -> Result<()> {
            for packet in audio_rx {
                let bytes = packet.payload;
                if !(9..=1283).contains(&bytes.len()) {
                    continue;
                }
                let declared = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
                if declared != bytes.len() - 8 {
                    continue;
                }
                let opus = &bytes[8..];
                let len_le = (opus.len() as u16).to_le_bytes();
                if let Err(err) = stream.write_all(&len_le).and_then(|_| stream.write_all(opus)) {
                    tracing::warn!(error = %err, "embedded audio socket closed");
                    break;
                }
            }
            Ok(())
        }))
    } else {
        let muted_bg = audio_muted.clone();
        let pid_bg = audio_pid.clone();
        Some(thread::spawn(move || {
            run_audio_worker_controlled(audio_rx, headless, muted_bg, pid_bg)
        }))
    };

    let mut input_runtime = MultiControllerRuntime::from_profile(&ctrl_profile);
    let desktop = video_socket.and_then(|path| {
        deckshare_input::desktop::Receiver::bind(path).map_err(|e| {
            tracing::warn!(error = %e, "desktop input unavailable");
        }).ok()
    });
    let shared_controls = Arc::new(Mutex::new(
        input_runtime
            .poll_all()
            .into_iter()
            .map(|(_, c)| c)
            .collect::<Vec<_>>(),
    ));

    let hooks = Hooks {
        video: video_tx,
        audio: Some(audio_tx),
        controls: shared_controls.clone(),
        stop: stop.clone(),
        profile_events: Some(profile_tx),
    };

    let mut player_opt: Option<VideoPlayer>;
    let video_worker = if let Some(sock_path) = video_socket {
        let mut stream = UnixStream::connect(sock_path).with_context(|| {
            format!(
                "failed to connect embedded GUI video socket at {}",
                sock_path.display()
            )
        })?;
        player_opt = None;
        let stop_clone = stop.clone();
        thread::spawn(move || -> io::Result<()> {
            for unit in video_rx {
                if let Err(e) = stream.write_all(&unit.payload) {
                    stop_clone.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            Ok(())
        })
    } else {
        let (player, mut video_stdin) = VideoPlayer::spawn(headless, true, Some("DeckShare"))?;
        player_opt = Some(player);
        let stop_clone = stop.clone();
        thread::spawn(move || -> io::Result<()> {
            for unit in video_rx {
                if let Err(e) = video_stdin.write_all(&unit.payload) {
                    stop_clone.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            Ok(())
        })
    };

    let start = Instant::now();
    let mut streaming_marked = false;
    let mut logged_first_input = false;
    let session = Session {
        start,
        seconds,
        request,
        self_uid: Some(self_uid),
        host_ref: known_host_ref,
        game_app_id,
        game_variant,
        request_session: true,
        probe_control: true,
        receive_kbps,
        virtual_style,
        controller_colors,
        hooks: Some(hooks),
    };

    let result = session.run(Some(net), Some(peer), |_, _, stats| {
        while let Ok(ev) = profile_rx.try_recv() {
            match ev {
                RoomProfileEvent::MembersDiscovered { member_refs } => {
                    if host_ref.is_none() {
                        host_ref = member_refs
                            .into_iter()
                            .find(|r| *r != self_uid && r.iter().any(|&b| b != 0));
                    }
                }
                RoomProfileEvent::GameInfo(info) => {
                    let cover_path = if !info.icon_jpeg.is_empty() {
                        match preview::save_preview_jpeg(
                            &room_cache_dir,
                            "cover.jpg",
                            "cover",
                            &info.icon_jpeg,
                        ) {
                            Ok(saved) => Some(saved.path.display().to_string()),
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "ignoring invalid game cover JPEG"
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(srv) = ipc_server {
                        srv.update_state(|st| {
                            if let Some(title) = &info.title {
                                st.game_title = Some(title.clone());
                            }
                            if let Some(cp) = &cover_path {
                                st.cover_path = Some(cp.clone());
                            }
                        });
                    }
                }
                RoomProfileEvent::UserProfile(prof) => {
                    let hex_ref: String =
                        prof.user_ref.iter().map(|b| format!("{b:02x}")).collect();
                    let avatar_path = if !prof.avatar_jpeg.is_empty() {
                        let fname = format!("member_{hex_ref}.jpg");
                        match preview::save_preview_jpeg(
                            &room_cache_dir,
                            &fname,
                            "avatar",
                            &prof.avatar_jpeg,
                        ) {
                            Ok(saved) => Some(saved.path.display().to_string()),
                            Err(err) => {
                                tracing::warn!(
                                    name = %prof.name,
                                    error = %err,
                                    "ignoring invalid remote avatar JPEG"
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(entry) = remote_profiles
                        .iter_mut()
                        .find(|(uid, _, _)| *uid == prof.user_ref)
                    {
                        entry.1 = prof.name.clone();
                        entry.2 = avatar_path;
                    } else {
                        remote_profiles.push((prof.user_ref, prof.name.clone(), avatar_path));
                    }

                    if let Some(srv) = ipc_server {
                        let resolved_host_ref = host_ref
                            .or_else(|| remote_profiles.first().map(|(uid, _, _)| *uid));
                        let mut players = Vec::new();
                        let mut host_name = None;
                        let mut host_avatar_path = None;

                        if let Some(h_uid) = resolved_host_ref
                            && let Some((_, h_name, h_av)) =
                                remote_profiles.iter().find(|(uid, _, _)| *uid == h_uid)
                        {
                            host_name = Some(h_name.clone());
                            host_avatar_path = h_av.clone();
                            players.push(PlayerSummary {
                                name: h_name.clone(),
                                slot: 0,
                                is_host: true,
                                is_self: false,
                                avatar_path: h_av.clone(),
                            });
                        }

                        players.push(PlayerSummary {
                            name: name.to_owned(),
                            slot: 1,
                            is_host: false,
                            is_self: true,
                            avatar_path: self_avatar_path.map(str::to_owned),
                        });

                        let mut next_slot = 2u8;
                        for (uid, p_name, p_av) in &remote_profiles {
                            if Some(*uid) == resolved_host_ref {
                                continue;
                            }
                            players.push(PlayerSummary {
                                name: p_name.clone(),
                                slot: next_slot,
                                is_host: false,
                                is_self: false,
                                avatar_path: p_av.clone(),
                            });
                            next_slot = next_slot.saturating_add(1);
                        }

                        srv.update_state(|st| {
                            if let Some(hn) = host_name {
                                st.host_name = Some(hn);
                            }
                            if let Some(ha) = host_avatar_path {
                                st.host_avatar_path = Some(ha);
                            }
                            st.players = players;
                        });
                    }
                }
            }
        }
        if let Some(rx) = ipc_rx {
            while let Ok(action) = rx.try_recv() {
                match action {
                    ControlAction::SetAudioMuted(m) => {
                        audio_muted.store(m, Ordering::Relaxed);
                        let pid = audio_pid.load(Ordering::Relaxed);
                        if pid != 0 {
                            let _ = set_pid_audio_muted(pid, m);
                        }
                        tracing::info!(muted = m, "updated live audio mute via IPC");
                    }
                    ControlAction::SetNintendoAbxy(enabled) => {
                        ctrl_profile.slot_mut(SlotId::P1).abxy_layout = if enabled {
                            AbxyLayout::Nintendo
                        } else {
                            AbxyLayout::Literal
                        };
                        let _ = save_profile(paths, &ctrl_profile);
                        input_runtime = MultiControllerRuntime::from_profile(&ctrl_profile);
                        tracing::info!(nintendo_abxy = enabled, "reloaded P1 ABXY layout via IPC");
                    }
                    ControlAction::SetControllerModel { slot, model } => {
                        if let (Ok(slot_id), Ok(vm)) = (
                            SlotId::from_str(&slot),
                            VirtualControllerModel::from_str(&model),
                        ) {
                            ctrl_profile.slot_mut(slot_id).virtual_model = vm;
                            let _ = save_profile(paths, &ctrl_profile);
                            tracing::info!(slot = %slot_id, model = vm.as_str(), "saved virtual controller model via IPC");
                        }
                    }
                    ControlAction::SwitchControllerProfile(profile_name) => {
                        if let Ok(loaded) = load_profile(paths, &profile_name) {
                            ctrl_profile = loaded;
                            input_runtime = MultiControllerRuntime::from_profile(&ctrl_profile);
                            tracing::info!(profile = %profile_name, "switched active controller profile via IPC");
                        }
                    }
                    ControlAction::Disconnect => {
                        tracing::info!("disconnect requested via IPC");
                        stop.store(true, Ordering::Relaxed);
                    }
                    ControlAction::SetFpsOverlay(_) | ControlAction::SetQuickMenuOpen(_) => {}
                }
            }
        }
        if let Some(stats) = stats {
            if stats.video > 0 && !streaming_marked {
                streaming_marked = true;
                if let Some(srv) = ipc_server {
                    srv.update_state(|st| {
                        st.phase = SessionPhase::Streaming;
                        st.fps = 60.0;
                    });
                }
            }
            ensure!(
                stats.video > 0 || start.elapsed() < Duration::from_secs(45),
                "no video received after 45s; check Switch 2 host approval and session status"
            );
            if let Some(player) = player_opt.as_mut() {
                ensure!(player.is_running()?, "video player window closed");
            }
            if let Some(desktop) = &desktop { desktop.poll(&mut input_runtime); }
            let polled: Vec<_> = input_runtime
                .poll_all()
                .into_iter()
                .map(|(_, c)| c)
                .collect();
            if !logged_first_input
                && let Some(active) = polled
                    .iter()
                    .find(|c| c.buttons != 0 || c.axes.iter().any(|&a| a != 0))
            {
                logged_first_input = true;
                tracing::info!(
                    slot = active.slot,
                    buttons = format_args!("0x{:x}", active.buttons),
                    axes = ?active.axes,
                    "observed live physical controller input"
                );
            }
            *shared_controls.lock().unwrap() = polled;
            thread::sleep(Duration::from_millis(1));
        }
        Ok(Duration::ZERO)
    });

    let (_, video_count) = result?;
    ensure!(video_count > 0, "session ended without receiving video");
    let _ = video_worker.join();
    if let Some(mut player) = player_opt {
        player.finish_live(headless)?;
    }
    if let Some(worker) = audio_worker {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("audio worker thread panicked"))??;
    }
    Ok(())
}

pub fn run_scan(paths: &AppPaths, args: &ScanArgs) -> Result<()> {
    let cfg = AppConfig::load(paths)?;
    let iface = select_wireless_interface(&cfg, args.iface.as_deref())?;
    let _ = paths.load_prod_keys()?;
    let req = HelperRequest::Scan {
        interface: iface,
        channel: args.channel,
        capacity: args.capacity,
        game_id: args.game.clone(),
        watch: args.watch,
        windows: args.windows,
        allow_no_ethernet: args.allow_no_ethernet || cfg.allow_no_ethernet,
        keys_path: paths.prod_keys.clone(),
    };

    let mut helper = HelperProcess::spawn(&req, args.dev_helper.as_deref())?;
    let mut rooms = Vec::new();
    while let Some(ev) = helper.next_event()? {
        match ev {
            HelperEvent::Room(r) => {
                if !args.json {
                    println!(
                        "[{}] {}  {}  ch {}  players {}/{}  {}x{} {}fps  port {}",
                        r.index,
                        r.title,
                        r.app_id,
                        r.channel,
                        r.players,
                        r.capacity,
                        r.width,
                        r.height,
                        r.fps,
                        r.control_port
                    );
                }
                rooms.push(r);
            }
            HelperEvent::Error { stage, message } => {
                bail!("scan failed at {stage}: {message}");
            }
            HelperEvent::Done { code } => {
                if args.json {
                    println!("{}", serde_json::to_string_pretty(&rooms)?);
                } else if rooms.is_empty() {
                    println!("No matching open GameShare rooms found.");
                }
                ensure!(code == 0 || code == 2, "scan exited with code {code}");
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn run_preview(paths: &AppPaths, args: &PreviewArgs) -> Result<()> {
    let cfg = AppConfig::load(paths)?;
    let iface = select_wireless_interface(&cfg, args.iface.as_deref())?;
    let _ = paths.load_prod_keys()?;
    let (passphrase_path, _) = paths.resolve_passphrase_path(args.game.as_deref())?;
    let out_dir = args
        .out
        .clone()
        .unwrap_or_else(|| paths.cache_dir.join("preview"));
    deckshare_core::config::ensure_private_dir(&out_dir)?;

    let req = HelperRequest::Preview {
        interface: iface,
        channel: args.channel,
        capacity: args.capacity,
        game_id: args.game.clone(),
        cover_only: args.cover_only,
        host_only: args.host_only,
        members_only: args.members,
        allow_no_ethernet: args.allow_no_ethernet || cfg.allow_no_ethernet,
        keys_path: paths.prod_keys.clone(),
        passphrase_path,
        out_dir,
    };

    let mut helper = HelperProcess::spawn(&req, args.dev_helper.as_deref())?;
    while let Some(ev) = helper.next_event()? {
        match ev {
            HelperEvent::Room(r) => {
                println!(
                    "Found room: {} ({}) ch={} players={}/{}",
                    r.title, r.app_id, r.channel, r.players, r.capacity
                );
            }
            HelperEvent::PreviewArtifact { kind, path, bytes } => {
                println!("Saved {kind}: {} ({bytes} bytes)", path.display());
            }
            HelperEvent::Error { stage, message } => {
                bail!("preview failed at {stage}: {message}");
            }
            HelperEvent::Done { code } => {
                ensure!(code == 0, "preview exited with code {code}");
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn run_replay(args: &ReplayArgs) -> Result<()> {
    let (mut player, mut pipe) = VideoPlayer::spawn(args.headless, false, Some("DeckShare Replay"))?;
    if let Some(h264) = &args.h264 {
        let mut f = std::fs::File::open(h264)
            .with_context(|| format!("failed to open H.264 file {}", h264.display()))?;
        io::copy(&mut f, &mut pipe)?;
    } else if let Some(pcap_path) = &args.pcap {
        let report = diagnose::replay(pcap_path, &mut pipe)?;
        ensure!(report.video_units > 0, "no LSP video found in capture");
        tracing::info!(
            video_units = report.video_units,
            audio_units = report.audio_units,
            gaps = report.packet_gaps,
            "PCAP replay decoded"
        );
    }
    drop(pipe);
    player.finish()
}

pub fn run_diagnose(args: &DiagnoseArgs) -> Result<()> {
    let report = diagnose::run(&args.pcap, args.video_write.as_deref())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

pub fn run_bridge_cmd(paths: &AppPaths, cmd: BridgeCmd) -> Result<()> {
    match cmd.action {
        BridgeAction::DeviceInfo { port, baud } => {
            let mut radio = Radio::open(&port, baud)?;
            println!("{}", radio.greet()?);
            Ok(())
        }
        BridgeAction::Inspect { pcap: path, keys } => {
            let keys = match keys {
                Some(p) => Keys::load(&p)?,
                None => paths.load_prod_keys()?,
            };
            let mut reader = pcap::Reader::open(&path)?;
            ensure!(reader.linktype == 127, "inspect requires a radiotap pcap");
            while let Some(b) = reader.next_packet()? {
                if b.len() < 8 {
                    continue;
                }
                let len = u16::from_le_bytes(b[2..4].try_into()?) as usize;
                if let Some(f) = b.get(len..) {
                    if !ldn::is_advertisement(f) {
                        continue;
                    }
                    let h = Host::decode(f, 0, &keys)?;
                    if let Ok(info) = MatchingInfo::decode(&h.app) {
                        println!("{}", serde_json::to_string_pretty(&info)?);
                        return Ok(());
                    }
                }
            }
            bail!("no GameShare advertisement found in capture")
        }
    }
}
