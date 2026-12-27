//! Local Unix domain socket JSON-RPC (NDJSON) control plane for DeckShare.
//!
//! Shared by:
//! - `deckshare` CLI (`deckshare play` server + `deckshare ctl` client)
//! - `deckshare-gui` (Slint full-screen Gamescope app + non-Decky quick menu)
//! - `decky-plugin` (Steam Quick Access Menu sidebar via thin Python stdlib bridge)
use anyhow::{Context, Result, bail};
use deckshare_core::config::{AppPaths, ensure_private_dir};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub const IPC_PROTOCOL_VERSION: &str = "1.0";
pub const DECKY_PLUGIN_DIR_NAME: &str = "deckshare-qam";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPhase {
    #[default]
    Idle,
    Scanning,
    Preview,
    WaitingHost,
    Streaming,
    Disconnecting,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerSummary {
    pub name: String,
    pub slot: u8,
    pub is_host: bool,
    pub is_self: bool,
    #[serde(default)]
    pub avatar_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    pub active: bool,
    pub owner_pid: u32,
    pub phase: SessionPhase,
    pub game_title: Option<String>,
    pub host_name: Option<String>,
    pub host_avatar_path: Option<String>,
    pub cover_path: Option<String>,
    pub players: Vec<PlayerSummary>,
    pub capacity: u8,
    pub audio_muted: bool,
    pub fps_overlay: bool,
    pub fps: f32,
    pub video_width: u32,
    pub video_height: u32,
    pub controller_profile: String,
    pub p1_model: String,
    pub nintendo_abxy: bool,
    pub quick_menu_open: bool,
    pub decky_installed: bool,
    pub decky_plugin_installed: bool,
    pub error_message: Option<String>,
}

impl Default for SessionState {
    fn default() -> Self {
        let decky = detect_decky_environment();
        Self {
            active: false,
            owner_pid: 0,
            phase: SessionPhase::Idle,
            game_title: None,
            host_name: None,
            host_avatar_path: None,
            cover_path: None,
            players: Vec::new(),
            capacity: 2,
            audio_muted: false,
            fps_overlay: true,
            fps: 0.0,
            video_width: 1280,
            video_height: 720,
            controller_profile: "default".to_owned(),
            p1_model: "joycon-dual".to_owned(),
            nintendo_abxy: true,
            quick_menu_open: false,
            decky_installed: decky.decky_installed,
            decky_plugin_installed: decky.plugin_installed,
            error_message: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckyEnvironment {
    pub decky_installed: bool,
    pub plugin_installed: bool,
}

/// Read-only check for Decky Loader under `~/homebrew/plugins`.
pub fn detect_decky_environment() -> DeckyEnvironment {
    let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) else {
        return DeckyEnvironment::default();
    };
    detect_decky_in_home(Path::new(&home))
}

pub fn detect_decky_in_home(home: &Path) -> DeckyEnvironment {
    let plugins_dir = home.join("homebrew").join("plugins");
    let decky_installed = plugins_dir.is_dir();
    let plugin_installed = plugins_dir
        .join(DECKY_PLUGIN_DIR_NAME)
        .join("plugin.json")
        .is_file();
    DeckyEnvironment {
        decky_installed,
        plugin_installed,
    }
}

/// Resolve the owner-only control socket path:
/// `$XDG_RUNTIME_DIR/deckshare/control.sock` or `<config>/cache/control.sock`.
pub fn default_socket_path(paths: &AppPaths) -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(dir).join("deckshare").join("control.sock")
    } else {
        paths.cache_dir.join("control.sock")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum ControlRequest {
    Ping,
    GetState,
    SetAudioMuted { muted: bool },
    SetFpsOverlay { enabled: bool },
    SetControllerModel { slot: String, model: String },
    SetNintendoAbxy { enabled: bool },
    SwitchControllerProfile { name: String },
    SetQuickMenuOpen { open: bool },
    Disconnect,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ControlResponse {
    Pong { version: String },
    Ok { state: SessionState },
    Error { message: String },
}

/// Commands emitted from the IPC server thread to the active session/GUI owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlAction {
    SetAudioMuted(bool),
    SetFpsOverlay(bool),
    SetControllerModel { slot: String, model: String },
    SetNintendoAbxy(bool),
    SwitchControllerProfile(String),
    SetQuickMenuOpen(bool),
    Disconnect,
}

/// Thread-safe shared state + background Unix domain socket listener.
pub struct ControlServer {
    _lock: fs::File,
    identity: (u64, u64),
    socket_path: PathBuf,
    state: Arc<Mutex<SessionState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ControlServer {
    pub fn bind(
        socket_path: PathBuf,
        initial_state: SessionState,
    ) -> Result<(Self, mpsc::Receiver<ControlAction>)> {
        if let Some(parent) = socket_path.parent() {
            ensure_private_dir(parent)?;
        }
        // Keep the lock file in place across sessions to avoid racing another bind.
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(socket_path.with_extension("lock"))?;
        lock.try_lock()
            .context("another DeckShare session owns the control socket")?;
        if let Ok(meta) = fs::symlink_metadata(&socket_path) {
            if !meta.file_type().is_socket() {
                bail!("refusing to replace a non-socket control path");
            }
            match UnixStream::connect(&socket_path) {
                Ok(_) => bail!("control socket is already active"),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(&socket_path)?
                }
                Err(e) => return Err(e.into()),
            }
        }

        let listener = UnixListener::bind(&socket_path).with_context(|| {
            format!(
                "failed to bind DeckShare control socket at {}",
                socket_path.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
        }
        let meta = fs::symlink_metadata(&socket_path)?;
        listener.set_nonblocking(true)?;

        let state = Arc::new(Mutex::new(initial_state));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();

        let state_bg = state.clone();
        let stop_bg = stop.clone();
        let path_bg = socket_path.clone();
        let handle = thread::Builder::new()
            .name("deckshare-ipc".to_owned())
            .spawn(move || {
                tracing::debug!(socket = %path_bg.display(), "control IPC listener started");
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if let Err(err) = handle_client(stream, &state_bg, &tx) {
                                tracing::debug!(error = %err, "control IPC client closed with error");
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "control IPC accept failed");
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                tracing::debug!("control IPC listener stopped");
            })?;

        Ok((
            Self {
                _lock: lock,
                identity: (meta.dev(), meta.ino()),
                socket_path,
                state,
                stop,
                handle: Some(handle),
            },
            rx,
        ))
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn state_handle(&self) -> Arc<Mutex<SessionState>> {
        self.state.clone()
    }

    pub fn update_state(&self, f: impl FnOnce(&mut SessionState)) {
        if let Ok(mut guard) = self.state.lock() {
            f(&mut guard);
        }
    }

    pub fn snapshot(&self) -> SessionState {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Ok(meta) = fs::symlink_metadata(&self.socket_path)
            && (meta.dev(), meta.ino()) == self.identity
        {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

fn enqueue(
    state: &Mutex<SessionState>,
    tx: &mpsc::Sender<ControlAction>,
    action: ControlAction,
    update: impl FnOnce(&mut SessionState),
) -> ControlResponse {
    let mut snapshot = state.lock().unwrap();
    if tx.send(action).is_err() {
        return ControlResponse::Error {
            message: "session controller unavailable".into(),
        };
    }
    update(&mut snapshot);
    ControlResponse::Ok {
        state: snapshot.clone(),
    }
}

fn handle_client(
    stream: UnixStream,
    state: &Arc<Mutex<SessionState>>,
    tx: &mpsc::Sender<ControlAction>,
) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(());
    }
    if line.len() > 16 * 1024 {
        let resp = ControlResponse::Error {
            message: "request exceeds maximum size".to_owned(),
        };
        writeln!(writer, "{}", serde_json::to_string(&resp)?)?;
        return Ok(());
    }

    #[derive(Deserialize)]
    struct RequestEnvelope {
        expected_pid: Option<u32>,
        #[serde(flatten)]
        request: ControlRequest,
    }
    let envelope: RequestEnvelope = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(err) => {
            let resp = ControlResponse::Error {
                message: format!("invalid control request: {err}"),
            };
            writeln!(writer, "{}", serde_json::to_string(&resp)?)?;
            return Ok(());
        }
    };

    if let Some(pid) = envelope.expected_pid
        && state.lock().unwrap().owner_pid != pid
    {
        let err = ControlResponse::Error {
            message: "session owner changed".into(),
        };
        writeln!(writer, "{}", serde_json::to_string(&err)?)?;
        return Ok(());
    }
    let resp = match envelope.request {
        ControlRequest::Ping => ControlResponse::Pong {
            version: IPC_PROTOCOL_VERSION.to_owned(),
        },
        ControlRequest::GetState => {
            let snap = state.lock().map(|g| g.clone()).unwrap_or_default();
            ControlResponse::Ok { state: snap }
        }
        ControlRequest::SetAudioMuted { muted } => {
            enqueue(state, tx, ControlAction::SetAudioMuted(muted), |g| {
                g.audio_muted = muted;
            })
        }
        ControlRequest::SetFpsOverlay { enabled } => {
            enqueue(state, tx, ControlAction::SetFpsOverlay(enabled), |g| {
                g.fps_overlay = enabled;
            })
        }
        ControlRequest::SetControllerModel { slot, model } => {
            if !matches!(
                model.as_str(),
                "pro" | "joycon-dual" | "joycon-left" | "joycon-right" | "handheld"
            ) {
                ControlResponse::Error {
                    message: format!("unsupported controller model: {model}"),
                }
            } else {
                enqueue(
                    state,
                    tx,
                    ControlAction::SetControllerModel {
                        slot: slot.clone(),
                        model: model.clone(),
                    },
                    |g| {
                        if slot.eq_ignore_ascii_case("p1") {
                            g.p1_model = model.clone();
                        }
                    },
                )
            }
        }
        ControlRequest::SetNintendoAbxy { enabled } => {
            enqueue(state, tx, ControlAction::SetNintendoAbxy(enabled), |g| {
                g.nintendo_abxy = enabled;
            })
        }
        ControlRequest::SwitchControllerProfile { name } => {
            if name.is_empty() || name.len() > 48 {
                ControlResponse::Error {
                    message: "invalid controller profile name".to_owned(),
                }
            } else {
                enqueue(
                    state,
                    tx,
                    ControlAction::SwitchControllerProfile(name.clone()),
                    |g| {
                        g.controller_profile = name.clone();
                    },
                )
            }
        }
        ControlRequest::SetQuickMenuOpen { open } => {
            enqueue(state, tx, ControlAction::SetQuickMenuOpen(open), |g| {
                g.quick_menu_open = open;
            })
        }
        ControlRequest::Disconnect => enqueue(state, tx, ControlAction::Disconnect, |g| {
            g.phase = SessionPhase::Disconnecting;
            g.quick_menu_open = false;
        }),
    };

    writeln!(writer, "{}", serde_json::to_string(&resp)?)?;
    writer.flush()?;
    Ok(())
}

/// Client helper for sending control requests to a running DeckShare instance.
pub struct ControlClient {
    socket_path: PathBuf,
}

impl ControlClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    pub fn send(&self, req: &ControlRequest) -> Result<ControlResponse> {
        self.send_for(req, None)
    }

    pub fn send_for(
        &self,
        req: &ControlRequest,
        expected_pid: Option<u32>,
    ) -> Result<ControlResponse> {
        let mut stream = UnixStream::connect(&self.socket_path).with_context(|| {
            format!(
                "no active DeckShare session listening at {}",
                self.socket_path.display()
            )
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut payload = serde_json::to_value(req)?;
        if let Some(pid) = expected_pid {
            payload["expected_pid"] = pid.into();
        }
        writeln!(stream, "{payload}")?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            bail!("DeckShare control server closed connection without responding");
        }
        let resp: ControlResponse = serde_json::from_str(line.trim())
            .context("failed to parse DeckShare control response")?;
        Ok(resp)
    }
}

/// Best-effort PipeWire/PulseAudio mute for a specific child PID (e.g. `ffplay`).
/// Fails silently if `pactl` is unavailable or no matching sink-input exists yet.
pub fn set_pid_audio_muted(pid: u32, muted: bool) -> bool {
    let Ok(output) = Command::new("pactl").args(["list", "sink-inputs"]).output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let pid_needle = format!("application.process.id = \"{pid}\"");
    let mut current_id: Option<String> = None;
    let mut matched_ids = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            current_id = Some(rest.trim().to_owned());
        } else if trimmed == pid_needle
            && let Some(id) = current_id.clone()
        {
            matched_ids.push(id);
        }
    }
    let flag = if muted { "1" } else { "0" };
    let mut changed = false;
    for id in matched_ids {
        if Command::new("pactl")
            .args(["set-sink-input-mute", &id, flag])
            .status()
            .is_ok_and(|s| s.success())
        {
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_sock(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "deckshare-ipc-test-{name}-{}-{stamp}",
                std::process::id()
            ))
            .join("control.sock")
    }

    #[test]
    fn single_owner_and_closed_receiver() {
        let sock = temp_sock("owner");
        let bind = || ControlServer::bind(sock.clone(), SessionState::default());
        let (first, rx) = bind().unwrap();
        assert!(bind().is_err());
        let client = ControlClient::new(sock.clone());
        assert!(matches!(
            client.send(&ControlRequest::Ping),
            Ok(ControlResponse::Pong { .. })
        ));
        assert!(matches!(
            client.send_for(&ControlRequest::Disconnect, Some(123)),
            Ok(ControlResponse::Error { .. })
        ));
        assert!(rx.try_recv().is_err());
        drop(rx);
        assert!(matches!(
            client.send(&ControlRequest::SetAudioMuted { muted: true }),
            Ok(ControlResponse::Error { .. })
        ));
        assert!(!first.snapshot().audio_muted);
        fs::remove_file(&sock).unwrap();
        let replacement = UnixListener::bind(&sock).unwrap();
        drop(first);
        assert!(sock.exists());
        drop(replacement);
        drop(bind().unwrap());
        assert!(!sock.exists());
        fs::remove_dir_all(sock.parent().unwrap()).unwrap();
    }

    #[test]
    fn round_trip_ping_state_mute_model_and_disconnect() {
        let sock = temp_sock("rt");
        let mut init = SessionState::default();
        init.active = true;
        init.phase = SessionPhase::Streaming;
        init.game_title = Some("Split Fiction".into());
        init.host_name = Some("SwitchHost".into());

        let (server, rx) = ControlServer::bind(sock.clone(), init).unwrap();
        let client = ControlClient::new(sock.clone());

        assert_eq!(
            client.send(&ControlRequest::Ping).unwrap(),
            ControlResponse::Pong {
                version: IPC_PROTOCOL_VERSION.into()
            }
        );

        let resp = client
            .send(&ControlRequest::SetAudioMuted { muted: true })
            .unwrap();
        match resp {
            ControlResponse::Ok { state } => assert!(state.audio_muted),
            other => panic!("unexpected response: {other:?}"),
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ControlAction::SetAudioMuted(true)
        );

        let resp = client
            .send(&ControlRequest::SetControllerModel {
                slot: "p1".into(),
                model: "pro".into(),
            })
            .unwrap();
        match resp {
            ControlResponse::Ok { state } => assert_eq!(state.p1_model, "pro"),
            other => panic!("unexpected response: {other:?}"),
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ControlAction::SetControllerModel {
                slot: "p1".into(),
                model: "pro".into()
            }
        );

        let err = client
            .send(&ControlRequest::SetControllerModel {
                slot: "p1".into(),
                model: "invalid-model".into(),
            })
            .unwrap();
        assert!(matches!(err, ControlResponse::Error { .. }));

        let resp = client.send(&ControlRequest::Disconnect).unwrap();
        match resp {
            ControlResponse::Ok { state } => assert_eq!(state.phase, SessionPhase::Disconnecting),
            other => panic!("unexpected response: {other:?}"),
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ControlAction::Disconnect
        );

        drop(server);
        assert!(!sock.exists());
        if let Some(parent) = sock.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn detects_decky_environment_in_temp_home() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!(
            "deckshare-decky-test-{}-{stamp}",
            std::process::id()
        ));
        assert_eq!(
            detect_decky_in_home(&home),
            DeckyEnvironment {
                decky_installed: false,
                plugin_installed: false,
            }
        );
        let pdir = home
            .join("homebrew")
            .join("plugins")
            .join(DECKY_PLUGIN_DIR_NAME);
        fs::create_dir_all(&pdir).unwrap();
        assert_eq!(
            detect_decky_in_home(&home),
            DeckyEnvironment {
                decky_installed: true,
                plugin_installed: false,
            }
        );
        fs::write(pdir.join("plugin.json"), r#"{"name":"DeckShare"}"#).unwrap();
        assert_eq!(
            detect_decky_in_home(&home),
            DeckyEnvironment {
                decky_installed: true,
                plugin_installed: true,
            }
        );
        let _ = fs::remove_dir_all(&home);
    }
}
