//! DeckShare Steam Deck Gamescope / Big Picture GUI entry point (Slint).
mod audio_stream;
mod avatar;
mod env_detect;
mod gamepad;
mod keys_ui;
mod input_settings;
mod mapper;
mod touch_fix;
mod video_stream;

use anyhow::Result;
use avatar::{
    SteamAccountProfile, circular_image_from_bytes, circular_image_from_path,
    circular_placeholder_image, convert_local_image_to_avatar_jpeg, discover_all_steam_profiles,
    load_self_circular_avatar, pick_image_via_system_dialog, rounded_cover_image_from_path,
    sanitize_persona_name, steam_account_circular_avatar, trigger_steamos_virtual_keyboard,
};
use deckshare_core::{
    config::{AppConfig, AppPaths, TransportMode, atomic_write_private, open_directory_in_file_manager},
    logging::{self, LogConfig, LogFormat},
    passphrase::prod_keys_has_header_key,
    profile::{self, DEFAULT_AVATAR_JPEG},
};
use env_detect::{
    RuntimeEnvironment, detect_runtime_environment, install_wifi_helper_via_pkexec,
    locate_deckshare_cli, register_in_steam_shortcut,
};
use keys_ui::{
    KeyPickerMode, extract_passphrase_from_source, import_passphrase_bin_file,
    import_prod_keys_file, pick_via_system_dialog,
};
use deckshare_input::{
    model::{AbxyLayout, ControllerColors, ControllerProfile, SlotId, VirtualControllerModel},
    profile_store::{load_profile, save_profile},
};
use deckshare_ipc::{
    ControlClient, ControlRequest, ControlResponse, SessionPhase,
    default_socket_path, detect_decky_environment,
};
use deckshare_wifi::{
    compat::{CompatGrade, assess_all, recommend_adapter},
    install::check_status,
    inventory::discover_wireless,
};
use gamepad::{PadNavEvent, spawn_gamepad_nav};
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, PhysicalSize, Rgb8Pixel, SharedPixelBuffer,
    SharedString, VecModel,
};
use audio_stream::EmbeddedAudioReceiver;
use video_stream::{EmbeddedVideoReceiver, STREAM_HEIGHT, STREAM_WIDTH};
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const SCAN_TIMEOUT: Duration = Duration::from_secs(38);

fn diagnose_session_log(log_path: &Path, allow_no_ethernet: bool) -> (&'static str, String) {
    let raw = fs::read_to_string(log_path).unwrap_or_default();
    let lower = raw.to_ascii_lowercase();
    if lower.contains("cannot start session control") {
        return ("无法启动会话控制", "请先关闭已运行的 DeckShare 会话，再重试。若问题持续，请检查运行目录。".into());
    }
    if lower.contains("modulenotfounderror") || lower.contains("no module named") {
        return (
            "缺少无线协议依赖",
            "无线后端缺少 Python LDN/trio 依赖，请在终端重新运行一次 `sudo deckshare setup install` 后再试。".to_owned(),
        );
    }
    if lower.contains("sudo") || lower.contains("密码") || lower.contains("password") || lower.contains("not installed") {
        return (
            "尚未完成免密无线授权",
            "请在桌面模式终端执行一次 `sudo deckshare setup install` 完成无线网卡免密授权后再试。".to_owned(),
        );
    }
    if lower.contains("wired ethernet is required") || lower.contains("must be disconnected first") {
        return (
            "已开启插网线保护",
            "当前未连接有线网线。请先在「设置 → 无线网络」关闭「仅在插网线时允许连接」，退出分享后会自动恢复 Wi-Fi。".to_owned(),
        );
    }
    if lower.contains("missing prod.keys") || lower.contains("missing shared passphrase") {
        return (
            "缺少连接密钥文件",
            "请先在「设置 → 个人资料」打开配置目录，放入 prod.keys 与 gameshare-passphrase.bin 后再试。".to_owned(),
        );
    }
    if lower.contains("incompatible") {
        return (
            "当前无线网卡不支持",
            "选中的无线网卡不支持本地游戏分享模式，请在「设置 → 无线网络」切换其他网卡。".to_owned(),
        );
    }
    if !allow_no_ethernet && lower.is_empty() {
        return (
            "未能连接到游戏分享",
            "若当前未插网线，请先在「设置 → 无线网络」关闭「仅在插网线时允许连接」后重试。".to_owned(),
        );
    }
    (
        "未能找到游戏分享",
        "在附近未搜索到正在进行的游戏分享。请确认 Nintendo Switch 2 已开启游戏分享并停留在等待画面。".to_owned(),
    )
}

slint::include_modules!();

const MODELS: [(VirtualControllerModel, &str); 5] = [
    (VirtualControllerModel::JoyconDual, "完整双摇杆与肩键（已实机验证）"),
    (VirtualControllerModel::Pro, "传统全尺寸手柄布局"),
    (VirtualControllerModel::JoyconLeft, "横握单边左 Joy-Con"),
    (VirtualControllerModel::JoyconRight, "横握单边右 Joy-Con"),
    (VirtualControllerModel::Handheld, "一体式掌机输入形态"),
];

const DEADZONE_PRESETS: [(&str, f32); 5] = [
    ("5%", 0.05),
    ("10%", 0.10),
    ("15%", 0.15),
    ("20%", 0.20),
    ("25%", 0.25),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveDropdown {
    None,
    Adapter,
    SlotModel,
    SlotColor,
    Deadzone,
    Decoder,
    InputDevice,
}

const COLOR_PRESETS: [(&str, &str, Color, Color); 5] = [
    ("neon-blue-red", "霓虹蓝 / 霓虹红", Color::from_rgb_u8(0x0A, 0xB9, 0xE6), Color::from_rgb_u8(0xFF, 0x3C, 0x28)),
    ("gray", "经典灰", Color::from_rgb_u8(0x52, 0x52, 0x5B), Color::from_rgb_u8(0x52, 0x52, 0x5B)),
    ("pro-black", "Pro 曜石黑", Color::from_rgb_u8(0x27, 0x27, 0x2A), Color::from_rgb_u8(0xD4, 0xD4, 0xD8)),
    ("splatoon", "斯普拉遁青粉", Color::from_rgb_u8(0x1E, 0xDC, 0x00), Color::from_rgb_u8(0xFF, 0x32, 0x78)),
    ("zelda", "塞尔达金绿", Color::from_rgb_u8(0xD4, 0xAF, 0x37), Color::from_rgb_u8(0x2E, 0x8B, 0x57)),
];

fn model_cn(m: VirtualControllerModel) -> &'static str {
    match m {
        VirtualControllerModel::Pro => "Pro 手柄",
        VirtualControllerModel::JoyconDual => "双 Joy-Con",
        VirtualControllerModel::JoyconLeft => "单边左 L",
        VirtualControllerModel::JoyconRight => "单边右 R",
        VirtualControllerModel::Handheld => "掌机模式",
    }
}

fn color_meta(preset: &str) -> (&'static str, Color, Color) {
    for (key, label, l, r) in COLOR_PRESETS {
        if key.eq_ignore_ascii_case(preset) {
            return (label, l, r);
        }
    }
    (COLOR_PRESETS[0].1, COLOR_PRESETS[0].2, COLOR_PRESETS[0].3)
}

fn read_battery_status() -> (i32, bool, String) {
    for dev in ["BAT1", "BAT0"] {
        let cap_path = format!("/sys/class/power_supply/{dev}/capacity");
        if let Ok(raw) = fs::read_to_string(&cap_path)
            && let Ok(pct) = raw.trim().parse::<i32>()
        {
            let clamped = pct.clamp(0, 100);
            let status_path = format!("/sys/class/power_supply/{dev}/status");
            let charging = fs::read_to_string(&status_path)
                .map(|s| s.trim().eq_ignore_ascii_case("charging"))
                .unwrap_or(false);
            return (clamped, charging, format!("{clamped}%"));
        }
    }
    (100, false, "100%".to_owned())
}

fn read_local_clock() -> String {
    let Ok(out) = Command::new("date").arg("+%H:%M").output() else {
        return "12:00".to_owned();
    };
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if s.is_empty() { "12:00".to_owned() } else { s }
}

struct AdapterChoice {
    iface: String,
    friendly_label: String,
    ready: bool,
    status_label: String,
}

struct AppState {
    runtime: RuntimeEnvironment,
    paths: AppPaths,
    cfg: AppConfig,
    ctrl_profile: ControllerProfile,
    adapters: Vec<AdapterChoice>,
    adapter_idx: usize,
    active_slot: SlotId,
    active_dropdown: ActiveDropdown,
    device_choices: Vec<String>,
    extract_cancel: Option<Arc<AtomicBool>>,
    active_child: Option<Child>,
    scan_started_at: Option<Instant>,
    steam_accounts: Vec<SteamAccountProfile>,
    last_host_avatar_path: Option<String>,
    last_cover_path: Option<String>,
    last_p3_avatar_path: Option<String>,
    last_p4_avatar_path: Option<String>,
}

impl AppState {
    fn load() -> Result<Self> {
        let runtime = detect_runtime_environment();
        let paths = AppPaths::resolve(None)?;
        let cfg = AppConfig::load(&paths).unwrap_or_default();
        let ctrl_profile = load_profile(&paths, &cfg.active_controller_profile).unwrap_or_default();
        let steam_accounts = discover_all_steam_profiles();
        let mut st = Self {
            runtime,
            paths,
            cfg,
            ctrl_profile,
            adapters: Vec::new(),
            adapter_idx: 0,
            active_slot: SlotId::P1,
            active_dropdown: ActiveDropdown::None,
            device_choices: Vec::new(),
            extract_cancel: None,
            active_child: None,
            scan_started_at: None,
            steam_accounts,
            last_host_avatar_path: None,
            last_cover_path: None,
            last_p3_avatar_path: None,
            last_p4_avatar_path: None,
        };
        st.refresh_adapters();
        Ok(st)
    }

    fn refresh_steam_accounts(&mut self, win: &DeckShareWindow) {
        self.steam_accounts = discover_all_steam_profiles();
        let items: Vec<SteamAccountItem> = self
            .steam_accounts
            .iter()
            .map(|acc| {
                let sub = if acc.most_recent {
                    "最近使用的 Steam 账号".to_owned()
                } else if let Some(acct) = &acc.account_name {
                    format!("账号：{acct}")
                } else {
                    "本机 Steam 账号".to_owned()
                };
                SteamAccountItem {
                    persona_name: SharedString::from(acc.display_label()),
                    sublabel: SharedString::from(sub),
                    avatar: steam_account_circular_avatar(acc, 148),
                    most_recent: acc.most_recent,
                }
            })
            .collect();
        win.set_steam_accounts(ModelRc::from(Rc::new(VecModel::from(items))));
    }

    fn refresh_self_avatar(&self, win: &DeckShareWindow) {
        let ring = Some([0xdc, 0xde, 0xdf, 0xff]);
        let img = load_self_circular_avatar(&self.paths.avatar_file, 144, ring);
        let img_small = load_self_circular_avatar(&self.paths.avatar_file, 64, ring);
        win.set_self_avatar(img);
        win.set_self_avatar_small(img_small);
        win.set_custom_avatar_enabled(self.cfg.profile.custom_avatar && self.paths.avatar_file.is_file());
        let primary_steam = self.steam_accounts.first();
        win.set_has_steam_avatar(
            primary_steam
                .and_then(|p| p.avatar_path.as_ref())
                .is_some(),
        );
        win.set_steam_persona_name(SharedString::from(
            primary_steam
                .and_then(|p| p.persona_name.as_deref())
                .unwrap_or(""),
        ));
    }

    fn reset_room_avatars(&mut self, win: &DeckShareWindow) {
        self.last_host_avatar_path = None;
        self.last_cover_path = None;
        self.last_p3_avatar_path = None;
        self.last_p4_avatar_path = None;
        let ring = Some([0xdc, 0xde, 0xdf, 0xff]);
        win.set_host_avatar(circular_placeholder_image(
            [0x0e, 0xa5, 0xe9],
            [0x03, 0x69, 0xa1],
            112,
            ring,
        ));
        win.set_has_room_cover(false);
        win.set_p3_present(false);
        win.set_p3_name(SharedString::from(""));
        win.set_p4_present(false);
        win.set_p4_name(SharedString::from(""));
    }

    fn refresh_adapters(&mut self) {
        self.adapters.clear();
        if let Ok(overview) = discover_wireless() {
            let assessments = assess_all(&overview);
            for a in &assessments {
                let is_builtin = a.adapter.interface == "wlan0";
                let friendly = if is_builtin {
                    if a.adapter.operstate == "up" {
                        "内置无线网卡（当前在联网）".to_owned()
                    } else {
                        "内置无线网卡（空闲）".to_owned()
                    }
                } else if a.grade == CompatGrade::Verified {
                    "外接无线网卡（已就绪）".to_owned()
                } else {
                    format!("无线网卡（{}）", a.adapter.interface)
                };
                let (ready, status) = match a.grade {
                    CompatGrade::Verified => (true, "可用".to_owned()),
                    CompatGrade::Experimental => (true, "可用（使用前将临时断开当前 Wi-Fi）".to_owned()),
                    CompatGrade::Warning => (true, "可能可用".to_owned()),
                    CompatGrade::Incompatible => (false, "暂不支持".to_owned()),
                };
                self.adapters.push(AdapterChoice {
                    iface: a.adapter.interface.clone(),
                    friendly_label: friendly,
                    ready,
                    status_label: status,
                });
            }
            if let Some(def) = &self.cfg.default_interface
                && let Some(pos) = self.adapters.iter().position(|a| &a.iface == def)
            {
                self.adapter_idx = pos;
                return;
            }
            if let Some(rec) = recommend_adapter(&assessments)
                && let Some(pos) = self.adapters.iter().position(|a| a.iface == rec.adapter.interface)
            {
                self.adapter_idx = pos;
                return;
            }
        }
        if self.adapters.is_empty() {
            self.adapters.push(AdapterChoice {
                iface: "wlan0".to_owned(),
                friendly_label: "未检测到可用无线网卡".to_owned(),
                ready: false,
                status_label: "未就绪".to_owned(),
            });
            self.adapter_idx = 0;
        }
    }

    fn current_adapter(&self) -> &AdapterChoice {
        &self.adapters[self.adapter_idx.min(self.adapters.len().saturating_sub(1))]
    }

    fn sync_to_window(&self, win: &DeckShareWindow) {
        win.set_is_gamescope(self.runtime.is_gamescope);
        win.set_transport_mode(match self.cfg.transport_mode {
            TransportMode::Wifi => 0,
            TransportMode::Esp32 => 1,
        });
        let exe_hint = self
            .runtime
            .appimage_path
            .as_ref()
            .map(|p| p.display().to_string())
            .or_else(|| std::env::current_exe().ok().map(|p| p.display().to_string()))
            .unwrap_or_else(|| "DeckShare.AppImage".to_owned());
        win.set_app_executable_hint(SharedString::from(exe_hint));

        win.set_player_name(SharedString::from(self.cfg.profile.display_name.as_str()));
        win.set_draft_player_name(SharedString::from(self.cfg.profile.display_name.as_str()));
        win.set_ethernet_guard(!self.cfg.allow_no_ethernet);
        win.set_audio_muted(!self.cfg.audio.enabled);
        self.refresh_self_avatar(win);

        let ad = self.current_adapter();
        win.set_selected_adapter_label(SharedString::from(ad.friendly_label.as_str()));
        win.set_adapter_status_label(SharedString::from(ad.status_label.as_str()));
        win.set_adapter_ready(ad.ready);

        let keys = self.paths.inspect_keys();
        let keys_ok = keys.prod_keys_valid && keys.shared_passphrase_valid;
        win.set_keys_ready(keys_ok);
        win.set_keys_status_label(SharedString::from(if keys_ok {
            "已就绪"
        } else {
            "未完成导入"
        }));
        win.set_prod_keys_ready(keys.prod_keys_valid);
        let prod_detail = if keys.prod_keys_valid {
            if prod_keys_has_header_key(&self.paths.prod_keys) {
                format!("已就绪 · {} 组主密钥 · 支持固件提取", keys.prod_keys_master_count)
            } else {
                format!("已就绪 · {} 组主密钥（缺少 header_key）", keys.prod_keys_master_count)
            }
        } else if keys.prod_keys_present {
            "文件格式无效，请重新导入 prod.keys".to_owned()
        } else {
            "未导入（请先导入 Switch prod.keys）".to_owned()
        };
        win.set_prod_keys_detail(SharedString::from(prod_detail));
        win.set_passphrase_ready(keys.shared_passphrase_valid);
        let pass_detail = if keys.shared_passphrase_valid {
            format!("已就绪 · {} 字节 · 0600", keys.shared_passphrase_bytes.unwrap_or(16))
        } else if keys.shared_passphrase_present {
            "文件无效（需 16–64 字节二进制）".to_owned()
        } else {
            "未导入（可直接导入或从固件包提取）".to_owned()
        };
        win.set_passphrase_detail(SharedString::from(pass_detail));

        let helper = check_status();
        win.set_helper_ready(helper.passwordless_ping_ok);
        win.set_helper_status_label(SharedString::from(if helper.passwordless_ping_ok {
            "已授权"
        } else {
            "未授权"
        }));

        let decky = detect_decky_environment();
        win.set_decky_installed(decky.decky_installed);
        win.set_decky_plugin_installed(decky.plugin_installed);

        let p1 = self.ctrl_profile.slot(SlotId::P1);
        win.set_p1_model_label(SharedString::from(model_cn(p1.virtual_model)));

        let slot = self.ctrl_profile.slot(self.active_slot);
        let slot_idx = SlotId::ALL
            .iter()
            .position(|&s| s == self.active_slot)
            .unwrap_or(0) as i32;
        win.set_active_slot_idx(slot_idx);
        win.set_slot_model_label(SharedString::from(model_cn(slot.virtual_model)));
        input_settings::sync(win, &self.ctrl_profile, self.active_slot);
        let label = if slot.device == "keyboard" && slot.enabled {
            if slot.keyboard_action { "键鼠 · 动作".into() } else { "键鼠 · 射击".into() }
        } else if !slot.enabled || slot.device == "none" {
            "停用".to_owned()
        } else if slot.device == "auto" {
            "自动分配".to_owned()
        } else {
            deckshare_input::linux_backend::enumerate_controllers().into_iter()
                .find(|pad| pad.binding_key() == slot.device || pad.stable_id == slot.device)
                .map(|pad| pad.name).unwrap_or_else(|| "指定手柄未连接".into())
        };
        win.set_slot_device_label(label.into());
        let label = match decoder_choice(&self.cfg) {
            None => "软件解码".to_owned(),
            Some(key) if key.is_empty() => "自动选择".to_owned(),
            Some(key) => video_stream::devices().into_iter().find(|gpu| gpu.key == key)
                .map(|gpu| gpu.label).unwrap_or_else(|| "显卡离线 · 软件解码".into()),
        };
        win.set_decoder_label(label.into());
        win.set_nintendo_abxy(slot.abxy_layout == AbxyLayout::Nintendo);
        let (c_lbl, cl, cr) = color_meta(&slot.colors.preset);
        win.set_slot_color_label(SharedString::from(c_lbl));
        win.set_joy_left_color(cl);
        win.set_joy_right_color(cr);
        win.set_deadzone_label(SharedString::from(format!(
            "{:.0}%",
            slot.left_stick.deadzone * 100.0
        )));
    }
}

fn decoder_choice(cfg: &AppConfig) -> Option<String> {
    cfg.video.hw_decode.then(|| cfg.video.decode_device.clone().unwrap_or_default())
}

fn settings_row_count(tab: i32) -> i32 {
    match tab {
        0 | 4 => 5,
        1 => 6,
        2 => 4,
        3 => 4,
        _ => 4,
    }
}

fn dispatch_key_source(
    path: PathBuf,
    mode: KeyPickerMode,
    app_state: Arc<Mutex<AppState>>,
    weak: slint::Weak<DeckShareWindow>,
) {
    let Some(w) = weak.upgrade() else { return };

    match mode {
        KeyPickerMode::ProdKeys => {
            let st = app_state.lock().unwrap();
            let _ = st.paths.ensure_initialized();
            match import_prod_keys_file(&path, &st.paths) {
                Ok(msg) => {
                    w.set_keys_feedback_is_error(false);
                    w.set_keys_feedback_text(SharedString::from(msg));
                }
                Err(err) => {
                    w.set_keys_feedback_is_error(true);
                    w.set_keys_feedback_text(SharedString::from(err.to_string()));
                }
            }
            st.sync_to_window(&w);
        }
        KeyPickerMode::PassphraseBin => {
            let st = app_state.lock().unwrap();
            let _ = st.paths.ensure_initialized();
            match import_passphrase_bin_file(&path, &st.paths) {
                Ok(msg) => {
                    w.set_keys_feedback_is_error(false);
                    w.set_keys_feedback_text(SharedString::from(msg));
                }
                Err(err) => {
                    w.set_keys_feedback_is_error(true);
                    w.set_keys_feedback_text(SharedString::from(err.to_string()));
                }
            }
            st.sync_to_window(&w);
        }
        KeyPickerMode::FirmwareOrNca => {
            let (paths, cancel) = {
                let mut st = app_state.lock().unwrap();
                let _ = st.paths.ensure_initialized();
                if let Some(old) = st.extract_cancel.take() {
                    old.store(true, Ordering::Relaxed);
                }
                let cancel = Arc::new(AtomicBool::new(false));
                st.extract_cancel = Some(cancel.clone());
                (st.paths.clone(), cancel)
            };
            w.set_keys_extracting(true);
            w.set_keys_feedback_is_error(false);
            w.set_keys_feedback_text(SharedString::from(""));

            let st_bg = app_state.clone();
            let weak_bg = weak.clone();
            std::thread::Builder::new()
                .name("deckshare-key-extract".to_owned())
                .spawn(move || {
                    let res = extract_passphrase_from_source(&path, &paths, &cancel);
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(w) = weak_bg.upgrade() else { return };
                        let st = st_bg.lock().unwrap();
                        w.set_keys_extracting(false);
                        match res {
                            Ok(msg) => {
                                w.set_keys_feedback_is_error(false);
                                w.set_keys_feedback_text(SharedString::from(msg));
                            }
                            Err(err) => {
                                w.set_keys_feedback_is_error(true);
                                w.set_keys_feedback_text(SharedString::from(err.to_string()));
                            }
                        }
                        st.sync_to_window(&w);
                    });
                })
                .ok();
        }
    }
}

struct HeadlessPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn dump_headless_screenshots(out_dir: &Path) -> Result<()> {
    fs::create_dir_all(out_dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(1280, 800));
    slint::platform::set_platform(Box::new(HeadlessPlatform {
        window: window.clone(),
    }))
    .map_err(|e| anyhow::anyhow!("failed to set headless Slint platform: {e}"))?;

    let win = DeckShareWindow::new()?;
    win.set_clock_text(SharedString::from("19:20"));
    win.set_battery_percent(52);
    win.set_battery_charging(false);
    win.set_battery_text(SharedString::from("52%"));
    win.set_selected_adapter_label(SharedString::from("外接无线网卡（已就绪）"));
    win.set_adapter_status_label(SharedString::from("可用"));
    win.set_adapter_ready(true);
    win.set_helper_status_label(SharedString::from("已授权"));
    win.set_keys_ready(true);
    win.set_keys_status_label(SharedString::from("已就绪"));
    win.set_has_steam_avatar(true);
    win.set_steam_persona_name(SharedString::from("SteamPlayer"));
    let ring = Some([0xdc, 0xde, 0xdf, 0xff]);
    let self_img = circular_image_from_bytes(DEFAULT_AVATAR_JPEG, 144, ring).unwrap_or_else(|| {
        circular_placeholder_image([0x1a, 0x9f, 0xff], [0x0f, 0x4c, 0x81], 144, ring)
    });
    let self_img_small = circular_image_from_bytes(DEFAULT_AVATAR_JPEG, 64, ring).unwrap_or_else(|| {
        circular_placeholder_image([0x1a, 0x9f, 0xff], [0x0f, 0x4c, 0x81], 64, ring)
    });
    win.set_self_avatar(self_img.clone());
    win.set_self_avatar_small(self_img_small);
    win.set_host_avatar(circular_placeholder_image(
        [0xe6, 0x00, 0x12],
        [0x99, 0x1b, 0x1b],
        112,
        ring,
    ));
    win.set_p3_avatar(circular_placeholder_image(
        [0x06, 0xb6, 0xd4],
        [0x0f, 0x76, 0x6e],
        108,
        ring,
    ));
    win.set_p3_name(SharedString::from("Player 3"));
    win.set_p3_present(true);
    win.set_p4_present(false);

    let demo_steam_accounts = vec![
        SteamAccountItem {
            persona_name: SharedString::from("DeckPlayer"),
            sublabel: SharedString::from("最近使用的 Steam 账号"),
            avatar: self_img.clone(),
            most_recent: true,
        },
        SteamAccountItem {
            persona_name: SharedString::from("GuestAccount"),
            sublabel: SharedString::from("账号：guest_steam"),
            avatar: circular_placeholder_image([0x3b, 0x82, 0xf6], [0x1e, 0x3a, 0x8a], 148, ring),
            most_recent: false,
        },
    ];
    win.set_steam_accounts(ModelRc::from(Rc::new(VecModel::from(demo_steam_accounts))));

    let mut buffer = vec![Rgb8Pixel::new(0, 0, 0); 1280 * 800];
    let mut capture = |filename: &str| -> Result<()> {
        window.request_redraw();
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, 1280);
        });
        let mut raw = Vec::with_capacity(1280 * 800 * 3);
        for px in &buffer {
            raw.push(px.r);
            raw.push(px.g);
            raw.push(px.b);
        }
        let img = image::RgbImage::from_raw(1280, 800, raw)
            .ok_or_else(|| anyhow::anyhow!("failed to build RgbImage"))?;
        img.save(out_dir.join(filename))?;
        Ok(())
    };

    win.set_page(0);
    win.set_show_howto_modal(false);
    win.set_home_focus(0);
    capture("01_home.png")?;

    win.set_show_howto_modal(true);
    capture("02_howto_modal.png")?;
    win.set_show_howto_modal(false);

    win.set_page(2);
    win.set_room_capacity(2);
    capture("03_lobby_preview.png")?;

    win.set_page(3);
    win.set_room_capacity(4);
    win.set_lobby_status_text(SharedString::from("正在等待房主开始……"));
    capture("03b_lobby_waiting_4p.png")?;

    win.set_page(4);
    win.set_settings_pane(0);
    win.set_settings_tab(0);
    win.set_settings_row(0);
    capture("04_settings_wifi_left.png")?;

    win.set_settings_pane(1);
    win.set_settings_tab(0);
    win.set_settings_row(0);
    capture("04b_settings_wifi_right.png")?;

    win.set_settings_pane(1);
    win.set_settings_tab(1);
    win.set_settings_row(0);
    capture("05_settings_controller.png")?;
    mapper::demo(&win);
    capture("05c_mapping.png")?;
    win.set_map_open(false);
    win.set_settings_tab(4);
    win.set_settings_row(4);
    capture("05b_settings_decoder.png")?;

    win.set_settings_pane(1);
    win.set_settings_tab(2);
    win.set_settings_row(0);
    capture("06_settings_profile.png")?;

    win.set_draft_player_name(SharedString::from("SteamDeck"));
    win.set_name_modal_focus(1);
    win.set_show_name_modal(true);
    capture("10_nickname_modal.png")?;
    win.set_show_name_modal(false);

    win.set_steam_account_focus(0);
    win.set_show_steam_profile_modal(true);
    capture("11_steam_profile_modal.png")?;
    win.set_show_steam_profile_modal(false);

    win.set_page(5);
    win.set_show_stream_qam(true);
    win.set_qam_focus(0);
    capture("07_instream_qam.png")?;

    win.set_page(1);
    capture("08_scanning.png")?;

    win.set_page(6);
    win.set_timeout_focus(0);
    capture("09_scan_timeout.png")?;

    // Capture authentic SteamOS Settings dropdown popup (with dual Joy-Con color swatches)
    win.set_page(4);
    win.set_settings_pane(1);
    win.set_settings_tab(1);
    win.set_settings_row(4);
    win.set_dropdown_title(SharedString::from("选择手柄配色"));
    let demo_dd: Vec<DropdownOptionItem> = COLOR_PRESETS
        .iter()
        .enumerate()
        .map(|(i, (_, label, cl, cr))| DropdownOptionItem {
            label: SharedString::from(*label),
            sublabel: SharedString::from(""),
            selected: i == 0,
            has_swatch: true,
            swatch_left: *cl,
            swatch_right: *cr,
        })
        .collect();
    win.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(demo_dd))));
    win.set_dropdown_focus(1);
    win.set_show_dropdown_modal(true);
    capture("12_settings_dropdown.png")?;
    win.set_show_dropdown_modal(false);

    // Capture Key Management tab (Tab 3)
    win.set_page(4);
    win.set_settings_pane(1);
    win.set_settings_tab(3);
    win.set_settings_row(2);
    win.set_prod_keys_ready(true);
    win.set_prod_keys_detail(SharedString::from("已就绪 · 19 组主密钥 · 支持固件提取"));
    win.set_passphrase_ready(true);
    win.set_passphrase_detail(SharedString::from("已就绪 · 16 字节 · 0600"));
    win.set_keys_feedback_is_error(false);
    win.set_keys_feedback_text(SharedString::from("已成功提取并保存 16 字节 gameshare-passphrase.bin（0600）"));
    capture("13_settings_keys.png")?;

    // Capture Gamescope First-Run Gate (Page 7)
    win.set_is_gamescope(true);
    win.set_page(7);
    capture("14_gamescope_gate.png")?;
    win.set_is_gamescope(false);

    // Capture Desktop Mode 4-Step First-Run Onboarding Wizard (Page 8)
    win.set_page(8);
    win.set_transport_mode(0);
    win.set_helper_ready(false);
    win.set_wizard_step(0);
    capture("15_wizard_step0_wifi.png")?;

    win.set_wizard_step(1);
    capture("16_wizard_step1_keys.png")?;

    win.set_wizard_step(2);
    capture("17_wizard_step2_profile.png")?;

    win.set_app_executable_hint(SharedString::from("/home/deck/Applications/DeckShare-v0.1.0-alpha.2-x86_64.AppImage"));
    win.set_wizard_step(3);
    capture("18_wizard_step3_steam.png")?;

    // Capture redesigned Eden-style Controller Mapping screens (all controller shapes + 3D gyro cube + switcher menu)
    win.set_slot_model_label(SharedString::from("Pro 控制器"));
    win.set_map_title(SharedString::from("P1 / Steam Deck · 点击键位录入 · 手柄实时测试"));
    win.set_map_info(SharedString::from("直接按手柄键或推摇杆即可实时预览测试；点击屏幕上的键位可录入新映射。"));
    win.set_map_index(-1);
    win.set_map_mode(0);
    win.set_map_motion_available(true);
    win.set_map_hw_gyro(true);
    win.set_map_hw_rumble(true);
    win.set_map_motion_enabled(true);
    win.set_map_motion_source(1);
    win.set_map_motion_sens(1);
    win.set_map_rumble_enabled(true);
    win.set_map_rumble_level(2);
    win.set_map_cube_path(SharedString::from(mapper::project_gyro_cube_svg(0.45, -0.55, 0.2, 13.5)));
    let demo_vals: Vec<SharedString> = [
        "按键 1", "按键 0", "按键 3", "按键 2", "按键 7", "按键 8", "按键 9", "按键 10", "轴 4", "轴 5",
        "按键 6", "按键 4", "按键 13", "按键 11", "按键 14", "按键 12",
        "按键 17", "按键 18", "轴 0-", "轴 0+", "轴 1+", "轴 1-",
        "轴 2-", "轴 2+", "轴 3+", "轴 3-",
    ]
    .iter()
    .map(|s| SharedString::from(*s))
    .collect();
    win.set_map_values(ModelRc::from(Rc::new(VecModel::from(demo_vals))));
    let mut demo_lit = vec![false; 26];
    demo_lit[0] = true;
    demo_lit[19] = true;
    demo_lit[20] = true;
    win.set_map_lit(ModelRc::from(Rc::new(VecModel::from(demo_lit))));
    win.set_map_axes(ModelRc::from(Rc::new(VecModel::from(vec![0.45f32, 0.35, 0.0, 0.0]))));
    win.set_map_open(true);
    capture("19_controller_mapper.png")?;

    win.set_slot_model_label(SharedString::from("双 Joy-Con"));
    capture("20_mapper_dual_joycon.png")?;

    win.set_slot_model_label(SharedString::from("单左 Joy-Con"));
    capture("21_mapper_left_joycon.png")?;

    win.set_slot_model_label(SharedString::from("掌机模式"));
    capture("22_mapper_handheld.png")?;

    // Capture controller-style switcher dropdown menu opened on top of mapper
    win.set_slot_model_label(SharedString::from("Pro 控制器"));
    win.set_dropdown_title(SharedString::from("选择虚拟手柄类型"));
    let transparent = Color::from_argb_u8(0, 0, 0, 0);
    let model_dd: Vec<DropdownOptionItem> = MODELS
        .iter()
        .enumerate()
        .map(|(i, (m, desc))| DropdownOptionItem {
            label: SharedString::from(model_cn(*m)),
            sublabel: SharedString::from(*desc),
            selected: i == 1,
            has_swatch: false,
            swatch_left: transparent,
            swatch_right: transparent,
        })
        .collect();
    win.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(model_dd))));
    win.set_dropdown_focus(1);
    win.set_show_dropdown_modal(true);
    capture("23_mapper_model_menu.png")?;
    win.set_show_dropdown_modal(false);

    win.set_show_motion_modal(true);
    capture("24_motion_settings_modal.png")?;
    win.set_show_motion_modal(false);

    win.set_show_rumble_modal(true);
    capture("25_rumble_settings_modal.png")?;
    win.set_show_rumble_modal(false);
    win.set_map_open(false);

    println!("rendered Slint screenshots to {}", out_dir.display());
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--dump-screenshots") {
        let dir = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp/deckshare-slint-shots"));
        return dump_headless_screenshots(&dir);
    }

    let _ = logging::init(&LogConfig {
        verbosity: 0,
        quiet: false,
        format: LogFormat::Compact,
        log_file: None,
    });

    let app_state = Arc::new(Mutex::new(AppState::load()?));
    // Under SteamOS Gamescope XWayland, winit computes a ~2.17x DPI scale factor from the 7"
    // Steam Deck panel, creating a 2773x1733 physical window that Gamescope downscales visually
    // while clamping X11 pointer/touch coordinates to [0..1279, 0..799]. Pin 1:1 scaling before
    // winit initializes so coordinates and rendering match the 1280x800 logical layout exactly.
    if app_state.lock().unwrap().runtime.is_gamescope {
        if std::env::var_os("WINIT_X11_SCALE_FACTOR").is_none() {
            // SAFETY: called at startup on the main thread before any worker threads are spawned.
            unsafe { std::env::set_var("WINIT_X11_SCALE_FACTOR", "1"); }
        }
        if std::env::var_os("SLINT_SCALE_FACTOR").is_none() {
            // SAFETY: called at startup on the main thread before any worker threads are spawned.
            unsafe { std::env::set_var("SLINT_SCALE_FACTOR", "1"); }
        }
    }
    let win = DeckShareWindow::new()?;
    {
        let st = app_state.lock().unwrap();
        touch_fix::install(&win, st.runtime.is_gamescope, &st.paths.cache_dir);
    }

    {
        let mut st = app_state.lock().unwrap();
        st.refresh_steam_accounts(&win);
        st.sync_to_window(&win);
        st.reset_room_avatars(&win);
        if !st.cfg.setup_completed {
            if st.runtime.is_gamescope {
                win.set_page(7);
            } else {
                win.set_wizard_step(0);
                win.set_page(8);
            }
        }
    }
    win.set_clock_text(SharedString::from(read_local_clock()));
    let (bat_pct, bat_chg, bat_txt) = read_battery_status();
    win.set_battery_percent(bat_pct);
    win.set_battery_charging(bat_chg);
    win.set_battery_text(SharedString::from(bat_txt));

    // Only the play process owns control.sock. Media sockets belong to this GUI instance.
    let (ipc_socket_path, video_socket_path, audio_socket_path, initial_audio_muted) = {
        let st = app_state.lock().unwrap();
        let ctl = default_socket_path(&st.paths);
        let vid = ctl
            .parent()
            .map(|p| p.join(format!("video-{}.sock", std::process::id())))
            .unwrap_or_else(|| st.paths.cache_dir.join(format!("video-{}.sock", std::process::id())));
        let aud = ctl
            .parent()
            .map(|p| p.join(format!("audio-{}.sock", std::process::id())))
            .unwrap_or_else(|| st.paths.cache_dir.join(format!("audio-{}.sock", std::process::id())));
        (ctl, vid, aud, !st.cfg.audio.enabled)
    };


    // Start embedded low-latency Opus + PulseAudio/PipeWire receiver when system libraries exist.
    let audio_rx = match EmbeddedAudioReceiver::start(audio_socket_path.clone(), initial_audio_muted)
    {
        Ok(rx) => Some(Arc::new(rx)),
        Err(err) => {
            tracing::warn!(error = %err, "embedded low-latency audio unavailable; falling back to ffplay");
            None
        }
    };

    // Start embedded FFmpeg H.264 -> RGB24 video receiver so live stream renders inside THIS window!
    let frame_pending = Arc::new(AtomicBool::new(false));
    let video_rx_holder: Arc<Mutex<Option<Arc<EmbeddedVideoReceiver>>>> =
        Arc::new(Mutex::new(None));
    let _mapper = mapper::install(&win, app_state.clone());
    let _desktop_input = input_settings::install(&win, app_state.clone(), video_socket_path.with_extension("pad"))?;
    let initial_decoder = decoder_choice(&app_state.lock().unwrap().cfg);
    let video_rx = {
        let weak_f = win.as_weak();
        let pending_f = frame_pending.clone();
        let holder_f = video_rx_holder.clone();
        let weak_e = win.as_weak();
        EmbeddedVideoReceiver::start(
            video_socket_path.clone(),
            initial_decoder,
            move || {
                if pending_f.swap(true, Ordering::AcqRel) {
                    return;
                }
                let weak = weak_f.clone();
                let pending = pending_f.clone();
                let holder = holder_f.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    pending.store(false, Ordering::Release);
                    let Some(w) = weak.upgrade() else { return };
                    let rx_opt = holder.lock().ok().and_then(|g| g.clone());
                    let Some(rx) = rx_opt else { return };
                    if let Some(frame) = rx.take_latest_frame() {
                        let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                            &frame,
                            STREAM_WIDTH,
                            STREAM_HEIGHT,
                        );
                        w.set_live_video_frame(Image::from_rgb8(buf));
                        let was_live = w.get_has_live_video();
                        w.set_has_live_video(true);
                        let fps = rx.fps();
                        if fps > 0.5 {
                            w.set_live_fps_text(SharedString::from(format!("{fps:.0} FPS")));
                        }
                        if !was_live && w.get_page() != 5 {
                            w.set_show_stream_qam(false);
                            w.set_page(5);
                        }
                    }
                });
            },
            move || {
                let weak = weak_e.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_has_live_video(false);
                        w.set_show_stream_qam(false);
                        if w.get_page() == 5 {
                            w.set_page(0);
                        }
                    }
                });
            },
        )
        .ok()
        .map(Arc::new)
    };
    if let Some(rx) = &video_rx {
        *video_rx_holder.lock().unwrap() = Some(rx.clone());
    }


    let stop_flag = Arc::new(AtomicBool::new(false));

    // Clock & battery refresh timer (every 15s)
    let clock_timer = slint::Timer::default();
    {
        let weak = win.as_weak();
        clock_timer.start(slint::TimerMode::Repeated, Duration::from_secs(15), move || {
            if let Some(w) = weak.upgrade() {
                w.set_clock_text(SharedString::from(read_local_clock()));
                let (pct, chg, txt) = read_battery_status();
                w.set_battery_percent(pct);
                w.set_battery_charging(chg);
                w.set_battery_text(SharedString::from(txt));
            }
        });
    }

    // Continuously sync live CLI room state (real host/member names + circular avatars + game cover)
    // across Scanning (1), Lobby Preview (2), Lobby Waiting (3), and Live Stream (5), plus 38s scan timeout.
    let session_timer = slint::Timer::default();
    {
        let weak = win.as_weak();
        let st_ref = app_state.clone();
        let sock_path = ipc_socket_path.clone();
        let output = audio_rx.clone();
        let mut last_menu = false;
        session_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
            let Some(w) = weak.upgrade() else { return };
            let cur_page = w.get_page();
            if cur_page != 1 && cur_page != 2 && cur_page != 3 && cur_page != 5 {
                return;
            }
            if st_ref.lock().unwrap().active_child.is_none() {
                return;
            }

            if let Ok(ControlResponse::Ok { state }) =
                ControlClient::new(sock_path.clone()).send(&ControlRequest::GetState)
                && state.active
                && st_ref.lock().unwrap().active_child.as_ref().is_some_and(|c| c.id() == state.owner_pid)
            {
                w.set_audio_muted(state.audio_muted);
                if let Some(rx) = &output { rx.set_muted(state.audio_muted); }
                w.set_fps_overlay(state.fps_overlay);
                if state.quick_menu_open != last_menu {
                    last_menu = state.quick_menu_open;
                    w.set_show_stream_qam(last_menu);
                    if last_menu { w.set_qam_focus(0); }
                }
                let mut st = st_ref.lock().unwrap();
                if let Some(title) = &state.game_title {
                    w.set_room_title(SharedString::from(title.as_str()));
                }
                if let Some(host) = &state.host_name {
                    w.set_room_host(SharedString::from(host.as_str()));
                    w.set_lobby_status_text(SharedString::from(format!(
                        "正在等待 {host} 开始……"
                    )));
                }
                w.set_room_capacity(state.capacity as i32);
                w.set_room_players(state.players.len().max(1) as i32);

                let ring = Some([0xdc, 0xde, 0xdf, 0xff]);
                if state.host_avatar_path != st.last_host_avatar_path
                    && let Some(path_str) = &state.host_avatar_path
                    && let Some(img) = circular_image_from_path(Path::new(path_str), 112, ring)
                {
                    w.set_host_avatar(img);
                    st.last_host_avatar_path = Some(path_str.clone());
                }

                if state.cover_path != st.last_cover_path
                    && let Some(path_str) = &state.cover_path
                    && let Some(img) = rounded_cover_image_from_path(Path::new(path_str), 196, 8.0)
                {
                    w.set_room_cover(img);
                    w.set_has_room_cover(true);
                    st.last_cover_path = Some(path_str.clone());
                }

                // Populate additional remote guests (P3 / P4) in 4P lobby
                let guests: Vec<_> = state
                    .players
                    .iter()
                    .filter(|p| !p.is_host && !p.is_self)
                    .collect();
                if let Some(g3) = guests.first() {
                    w.set_p3_present(true);
                    w.set_p3_name(SharedString::from(g3.name.as_str()));
                    if g3.avatar_path != st.last_p3_avatar_path {
                        if let Some(path_str) = &g3.avatar_path
                            && let Some(img) =
                                circular_image_from_path(Path::new(path_str), 108, ring)
                        {
                            w.set_p3_avatar(img);
                        } else {
                            w.set_p3_avatar(circular_placeholder_image(
                                [0x16, 0xa3, 0x4a],
                                [0x15, 0x80, 0x3d],
                                108,
                                ring,
                            ));
                        }
                        st.last_p3_avatar_path = g3.avatar_path.clone();
                    }
                } else {
                    w.set_p3_present(false);
                    w.set_p3_name(SharedString::from(""));
                    st.last_p3_avatar_path = None;
                }

                if let Some(g4) = guests.get(1) {
                    w.set_p4_present(true);
                    w.set_p4_name(SharedString::from(g4.name.as_str()));
                    if g4.avatar_path != st.last_p4_avatar_path {
                        if let Some(path_str) = &g4.avatar_path
                            && let Some(img) =
                                circular_image_from_path(Path::new(path_str), 108, ring)
                        {
                            w.set_p4_avatar(img);
                        } else {
                            w.set_p4_avatar(circular_placeholder_image(
                                [0x8b, 0x5c, 0xf6],
                                [0x4c, 0x1d, 0x95],
                                108,
                                ring,
                            ));
                        }
                        st.last_p4_avatar_path = g4.avatar_path.clone();
                    }
                } else {
                    w.set_p4_present(false);
                    w.set_p4_name(SharedString::from(""));
                    st.last_p4_avatar_path = None;
                }

                if cur_page == 1
                    && matches!(
                        state.phase,
                        SessionPhase::Preview | SessionPhase::WaitingHost | SessionPhase::Streaming
                    )
                {
                    st.scan_started_at = None;
                    if state.phase == SessionPhase::WaitingHost
                        || state.phase == SessionPhase::Streaming
                    {
                        w.set_page(3);
                    }
                }
            }

            let mut st = st_ref.lock().unwrap();
            let mut exited_early = false;
            if let Some(child) = st.active_child.as_mut()
                && let Ok(Some(_status)) = child.try_wait()
            {
                exited_early = true;
            }
            if exited_early {
                last_menu = false;
                st.active_child = None;
                st.scan_started_at = None;
                if cur_page == 1 {
                    let log_path = st.paths.cache_dir.join("last-session.log");
                    let (title, detail) =
                        diagnose_session_log(&log_path, st.cfg.allow_no_ethernet);
                    w.set_timeout_title(SharedString::from(title));
                    w.set_timeout_detail(SharedString::from(detail));
                    w.set_timeout_focus(0);
                    w.set_page(6);
                } else {
                    st.reset_room_avatars(&w);
                    w.set_has_live_video(false);
                    w.set_show_stream_qam(false);
                    w.set_page(0);
                }
                return;
            }

            if cur_page == 1
                && let Some(started) = st.scan_started_at
                && started.elapsed() >= SCAN_TIMEOUT
            {
                if let Some(mut child) = st.active_child.take() {
                    // Request graceful shutdown via SIGTERM first so Wi-Fi restores cleanly.
                    unsafe {
                        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
                    }
                    let _ = child.try_wait();
                }
                st.scan_started_at = None;
                w.set_timeout_title(SharedString::from("未能找到游戏分享"));
                w.set_timeout_detail(SharedString::from(
                    "在附近未搜索到正在进行的游戏分享。请确认 Nintendo Switch 2 已开启游戏分享并处于等待接收画面。",
                ));
                w.set_timeout_focus(0);
                w.set_page(6);
            }
        });
    }

    // Wire backend action callbacks
    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        let vid_sock = video_socket_path.clone();
        let aud_sock = audio_rx.as_ref().map(|rx| rx.socket_path().clone());
        win.on_start_receive(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            if let Some(mut old) = st.active_child.take() {
                unsafe {
                    libc::kill(old.id() as libc::pid_t, libc::SIGTERM);
                }
                let _ = old.wait();
            }
            let _ = st.paths.ensure_initialized();
            let log_path = st.paths.cache_dir.join("last-session.log");
            let log_file = fs::File::create(&log_path).ok();
            let stderr_cfg = log_file
                .as_ref()
                .and_then(|f| f.try_clone().ok())
                .map(Stdio::from)
                .unwrap_or_else(Stdio::null);
            let stdout_cfg = log_file
                .map(Stdio::from)
                .unwrap_or_else(Stdio::null);

            let iface = st.current_adapter().iface.clone();
            let allow_no_eth = st.cfg.allow_no_ethernet;
            let cli = locate_deckshare_cli(&st.runtime);
            let mut cmd = Command::new(&cli);
            cmd.args(["play", "-i", &iface])
                .arg("--video-socket")
                .arg(&vid_sock)
                .stdout(stdout_cfg)
                .stderr(stderr_cfg);
            if let Some(ref sock) = aud_sock {
                cmd.arg("--audio-socket").arg(sock);
            }
            if allow_no_eth {
                cmd.arg("--allow-no-ethernet");
            }
            st.reset_room_avatars(&w);
            st.refresh_self_avatar(&w);
            w.set_has_live_video(false);
            w.set_show_stream_qam(false);
            w.set_room_host(SharedString::from("Switch 2 房主"));
            w.set_lobby_status_text(SharedString::from("正在获取房间与房主信息……"));
            st.scan_started_at = Some(Instant::now());
            w.set_page(1);
            if let Ok(child) = cmd.spawn() {
                st.active_child = Some(child);
            }
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_cancel_scan(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            st.scan_started_at = None;
            if let Some(mut child) = st.active_child.take() {
                unsafe {
                    libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
                }
                let _ = child.wait();
            }
            w.set_page(0);
        });
    }

    {
        let weak = win.as_weak();
        win.on_accept_room(move || {
            if let Some(w) = weak.upgrade() {
                w.set_page(3);
                w.set_lobby_status_text(SharedString::from(format!(
                    "正在等待 {} 开始……",
                    w.get_room_host()
                )));
            }
        });
    }

    {
        let weak = win.as_weak();
        win.on_rescan_room(move || {
            if let Some(w) = weak.upgrade() {
                w.set_page(1);
            }
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_leave_room(move || {
            let Some(w) = weak.upgrade() else { return };

            let mut st = st_ref.lock().unwrap();
            st.scan_started_at = None;
            if let Some(mut child) = st.active_child.take() {
                unsafe {
                    libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
                }
                let _ = child.wait();
            }
            w.set_has_live_video(false);
            w.set_show_stream_qam(false);
            w.set_page(0);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_open_adapter_dropdown(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let transparent = Color::from_argb_u8(0, 0, 0, 0);
            let items: Vec<DropdownOptionItem> = st
                .adapters
                .iter()
                .enumerate()
                .map(|(i, a)| DropdownOptionItem {
                    label: SharedString::from(a.friendly_label.as_str()),
                    sublabel: SharedString::from(a.status_label.as_str()),
                    selected: i == st.adapter_idx,
                    has_swatch: false,
                    swatch_left: transparent,
                    swatch_right: transparent,
                })
                .collect();
            st.active_dropdown = ActiveDropdown::Adapter;
            w.set_dropdown_title(SharedString::from("选择无线网卡"));
            w.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(items))));
            w.set_dropdown_focus(st.adapter_idx as i32);
            w.set_show_dropdown_modal(true);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_rescan_adapters(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            st.refresh_adapters();
            st.sync_to_window(&w);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_toggle_ethernet_guard(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            st.cfg.allow_no_ethernet = !st.cfg.allow_no_ethernet;
            let _ = st.cfg.save(&st.paths);
            st.sync_to_window(&w);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_select_slot(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            if let Some(&slot_id) = SlotId::ALL.get(idx as usize) {
                st.active_slot = slot_id;
                st.sync_to_window(&w);
            }
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_open_slot_model_dropdown(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let cur = st.ctrl_profile.slot(st.active_slot).virtual_model;
            let cur_idx = MODELS.iter().position(|(m, _)| *m == cur).unwrap_or(0);
            let transparent = Color::from_argb_u8(0, 0, 0, 0);
            let items: Vec<DropdownOptionItem> = MODELS
                .iter()
                .enumerate()
                .map(|(i, (m, desc))| DropdownOptionItem {
                    label: SharedString::from(model_cn(*m)),
                    sublabel: SharedString::from(*desc),
                    selected: i == cur_idx,
                    has_swatch: false,
                    swatch_left: transparent,
                    swatch_right: transparent,
                })
                .collect();
            st.active_dropdown = ActiveDropdown::SlotModel;
            w.set_dropdown_title(SharedString::from("选择虚拟手柄类型"));
            w.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(items))));
            w.set_dropdown_focus(cur_idx as i32);
            w.set_show_dropdown_modal(true);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_cycle_slot_model(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let slot_id = st.active_slot;
            let cur = st.ctrl_profile.slot(slot_id).virtual_model;
            let next_idx = MODELS
                .iter()
                .position(|(m, _)| *m == cur)
                .map_or(0, |i| (i + 1) % MODELS.len());
            st.ctrl_profile.slot_mut(slot_id).virtual_model = MODELS[next_idx].0;
            let _ = save_profile(&st.paths, &st.ctrl_profile);
            st.sync_to_window(&w);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_toggle_nintendo_abxy(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let slot_id = st.active_slot;
            let cur = st.ctrl_profile.slot(slot_id).abxy_layout;
            st.ctrl_profile.slot_mut(slot_id).abxy_layout = if cur == AbxyLayout::Nintendo {
                AbxyLayout::Literal
            } else {
                AbxyLayout::Nintendo
            };
            let _ = save_profile(&st.paths, &st.ctrl_profile);
            st.sync_to_window(&w);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_open_slot_color_dropdown(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let cur = st.ctrl_profile.slot(st.active_slot).colors.preset.clone();
            let cur_idx = COLOR_PRESETS
                .iter()
                .position(|(k, _, _, _)| k.eq_ignore_ascii_case(&cur))
                .unwrap_or(0);
            let items: Vec<DropdownOptionItem> = COLOR_PRESETS
                .iter()
                .enumerate()
                .map(|(i, (_, label, cl, cr))| DropdownOptionItem {
                    label: SharedString::from(*label),
                    sublabel: SharedString::from(""),
                    selected: i == cur_idx,
                    has_swatch: true,
                    swatch_left: *cl,
                    swatch_right: *cr,
                })
                .collect();
            st.active_dropdown = ActiveDropdown::SlotColor;
            w.set_dropdown_title(SharedString::from("选择手柄配色"));
            w.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(items))));
            w.set_dropdown_focus(cur_idx as i32);
            w.set_show_dropdown_modal(true);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_open_deadzone_dropdown(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let cur_dz = st.ctrl_profile.slot(st.active_slot).left_stick.deadzone;
            let cur_idx = DEADZONE_PRESETS
                .iter()
                .enumerate()
                .min_by(|(_, (_, a)), (_, (_, b))| {
                    (a - cur_dz)
                        .abs()
                        .partial_cmp(&(b - cur_dz).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(i, _)| i)
                .unwrap_or(2);
            let transparent = Color::from_argb_u8(0, 0, 0, 0);
            let items: Vec<DropdownOptionItem> = DEADZONE_PRESETS
                .iter()
                .enumerate()
                .map(|(i, (label, _))| DropdownOptionItem {
                    label: SharedString::from(*label),
                    sublabel: SharedString::from(if i == 2 { "推荐默认值" } else { "" }),
                    selected: i == cur_idx,
                    has_swatch: false,
                    swatch_left: transparent,
                    swatch_right: transparent,
                })
                .collect();
            st.active_dropdown = ActiveDropdown::Deadzone;
            w.set_dropdown_title(SharedString::from("选择摇杆死区"));
            w.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(items))));
            w.set_dropdown_focus(cur_idx as i32);
            w.set_show_dropdown_modal(true);
        });
    }

    {
        let weak = win.as_weak();
        let st_ref = app_state.clone();
        win.on_open_device_picker(move |video| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let mut options: Vec<(String, String, String)> = Vec::new();
            let current = if video {
                st.active_dropdown = ActiveDropdown::Decoder;
                w.set_dropdown_title("选择视频解码设备".into());
                options.push((String::new(), "自动选择".into(), "优先使用系统首张显卡，失败时使用 CPU".into()));
                for gpu in video_stream::devices() {
                    options.push((gpu.key.clone(), gpu.label, format!("VA-API · {} · {}", gpu.path.display(), gpu.key)));
                }
                options.push(("software".into(), "软件解码".into(), "始终使用 CPU".into()));
                decoder_choice(&st.cfg).unwrap_or_else(|| "software".into())
            } else {
                st.active_dropdown = ActiveDropdown::InputDevice;
                w.set_dropdown_title(format!("{} · 选择输入设备", st.active_slot).into());
                options.push(("auto".into(), "自动分配".into(), "使用未分配给其他玩家的手柄".into()));
                if st.active_slot == SlotId::P1 {
                    options.push(("keyboard".into(), "键盘和鼠标".into(), "WASD 移动 · 可在配置输入中选择射击或动作预设".into()));
                }
                let slot = st.ctrl_profile.slot(st.active_slot);
                let mut current = if slot.enabled { slot.device } else { "none".into() };
                for pad in deckshare_input::linux_backend::enumerate_controllers() {
                    let key = pad.binding_key();
                    if current == pad.stable_id { current = key.clone(); }
                    let occupied = st.ctrl_profile.enabled_slots().into_iter().any(|(id, cfg)|
                        id != st.active_slot && (cfg.device == key || cfg.device == pad.stable_id));
                    if !occupied {
                        options.push((key, pad.name, format!("{} · {}", pad.stable_id, pad.path.display())));
                    }
                }
                options.push(("none".into(), "停用".into(), "该玩家不接收手柄输入".into()));
                current
            };
            let focus = options.iter().position(|o| o.0 == current).unwrap_or(0);
            st.device_choices = options.iter().map(|o| o.0.clone()).collect();
            let items: Vec<_> = options.into_iter().map(|(key, label, sub)| DropdownOptionItem {
                label: label.into(), sublabel: sub.into(), selected: key == current,
                ..Default::default()
            }).collect();
            w.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(items))));
            w.set_dropdown_focus(focus as i32);
            w.set_show_dropdown_modal(true);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        let receiver = video_rx.clone();
        win.on_select_dropdown_option(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let index = idx.max(0) as usize;
            match st.active_dropdown {
                ActiveDropdown::Decoder | ActiveDropdown::InputDevice => {
                    let Some(key) = st.device_choices.get(index).cloned() else { return };
                    let saved = if st.active_dropdown == ActiveDropdown::Decoder {
                        let mut next = st.cfg.clone();
                        next.video.hw_decode = key != "software";
                        next.video.decode_device = (next.video.hw_decode && !key.is_empty()).then_some(key);
                        next.save(&st.paths).map(|_| {
                            if let Some(rx) = &receiver { rx.set_decoder(decoder_choice(&next)); }
                            st.cfg = next;
                        })
                    } else {
                        let mut next = st.ctrl_profile.clone();
                        let slot = next.slot_mut(st.active_slot);
                        slot.enabled = key != "none";
                        slot.device = key;
                        save_profile(&st.paths, &next).map(|_| st.ctrl_profile = next)
                    };
                    if let Err(err) = saved {
                        w.set_dropdown_title(format!("保存失败：{err}").into());
                        return;
                    }
                }
                ActiveDropdown::Adapter => {
                    if index < st.adapters.len() {
                        st.adapter_idx = index;
                        let iface = st.current_adapter().iface.clone();
                        st.cfg.default_interface = Some(iface);
                        let _ = st.cfg.save(&st.paths);
                    }
                }
                ActiveDropdown::SlotModel => {
                    if let Some(&(model, _)) = MODELS.get(index) {
                        let slot_id = st.active_slot;
                        st.ctrl_profile.slot_mut(slot_id).virtual_model = model;
                        let _ = save_profile(&st.paths, &st.ctrl_profile);
                    }
                }
                ActiveDropdown::SlotColor => {
                    if let Some(&(key, _, _, _)) = COLOR_PRESETS.get(index)
                        && let Ok(c) = ControllerColors::from_preset(key)
                    {
                        let slot_id = st.active_slot;
                        st.ctrl_profile.slot_mut(slot_id).colors = c;
                        let _ = save_profile(&st.paths, &st.ctrl_profile);
                    }
                }
                ActiveDropdown::Deadzone => {
                    if let Some(&(_, dz)) = DEADZONE_PRESETS.get(index) {
                        let slot_id = st.active_slot;
                        let slot = st.ctrl_profile.slot_mut(slot_id);
                        slot.left_stick.deadzone = dz;
                        slot.right_stick.deadzone = dz;
                        let _ = save_profile(&st.paths, &st.ctrl_profile);
                    }
                }
                ActiveDropdown::None => {}
            }
            st.active_dropdown = ActiveDropdown::None;
            st.sync_to_window(&w);
            w.set_show_dropdown_modal(false);
        });
    }

    {
        let st_ref = app_state.clone();
        win.on_open_config_dir(move || {
            let st = st_ref.lock().unwrap();
            let _ = open_directory_in_file_manager(&st.paths.root);
        });
    }

    {
        let st_ref = app_state.clone();
        win.on_open_keys_dir(move || {
            let st = st_ref.lock().unwrap();
            let _ = st.paths.ensure_initialized();
            let _ = open_directory_in_file_manager(&st.paths.keys_dir);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_set_transport_mode(move |mode| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            st.cfg.transport_mode = if mode == 1 {
                TransportMode::Esp32
            } else {
                TransportMode::Wifi
            };
            let _ = st.cfg.save(&st.paths);
            st.sync_to_window(&w);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_install_wifi_helper(move || {
            let Some(w) = weak.upgrade() else { return };
            let rt = st_ref.lock().unwrap().runtime.clone();
            if rt.is_gamescope {
                w.set_helper_feedback_is_error(true);
                w.set_helper_feedback_text(SharedString::from(
                    "无线守护程序安装需要在桌面模式下打开 DeckShare 通过系统密码弹窗完成",
                ));
                return;
            }
            if w.get_helper_installing() {
                return;
            }
            w.set_helper_installing(true);
            w.set_helper_feedback_is_error(false);
            w.set_helper_feedback_text(SharedString::from("请在弹出的系统密码窗口中输入管理员密码……"));
            let st_bg = st_ref.clone();
            let weak_bg = weak.clone();
            std::thread::spawn(move || {
                let res = install_wifi_helper_via_pkexec(&rt);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak_bg.upgrade() else { return };
                    w.set_helper_installing(false);
                    match res {
                        Ok(msg) => {
                            w.set_helper_feedback_is_error(false);
                            w.set_helper_feedback_text(SharedString::from(msg));
                        }
                        Err(err) => {
                            w.set_helper_feedback_is_error(true);
                            w.set_helper_feedback_text(SharedString::from(err.to_string()));
                        }
                    }
                    let st = st_bg.lock().unwrap();
                    st.sync_to_window(&w);
                });
            });
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_import_prod_keys_dialog(move || {
            let Some(w) = weak.upgrade() else { return };
            if st_ref.lock().unwrap().runtime.is_gamescope {
                w.set_keys_feedback_is_error(true);
                w.set_keys_feedback_text(SharedString::from(
                    "导入密钥需在桌面模式下使用系统文件管理器进行，请切换至桌面模式打开 DeckShare",
                ));
                return;
            }
            let st_bg = st_ref.clone();
            let weak_bg = weak.clone();
            std::thread::spawn(move || {
                let picked = pick_via_system_dialog(KeyPickerMode::ProdKeys, false);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(path) = picked {
                        dispatch_key_source(path, KeyPickerMode::ProdKeys, st_bg, weak_bg);
                    }
                });
            });
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_import_passphrase_dialog(move || {
            let Some(w) = weak.upgrade() else { return };
            if st_ref.lock().unwrap().runtime.is_gamescope {
                w.set_keys_feedback_is_error(true);
                w.set_keys_feedback_text(SharedString::from(
                    "导入密钥需在桌面模式下使用系统文件管理器进行，请切换至桌面模式打开 DeckShare",
                ));
                return;
            }
            let st_bg = st_ref.clone();
            let weak_bg = weak.clone();
            std::thread::spawn(move || {
                let picked = pick_via_system_dialog(KeyPickerMode::PassphraseBin, false);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(path) = picked {
                        dispatch_key_source(path, KeyPickerMode::PassphraseBin, st_bg, weak_bg);
                    }
                });
            });
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_extract_firmware_file_dialog(move || {
            let Some(w) = weak.upgrade() else { return };
            {
                let st = st_ref.lock().unwrap();
                if st.runtime.is_gamescope {
                    w.set_keys_feedback_is_error(true);
                    w.set_keys_feedback_text(SharedString::from(
                        "提取固件密钥需在桌面模式下使用系统文件管理器进行，请切换至桌面模式打开 DeckShare",
                    ));
                    return;
                }
                if !st.paths.prod_keys.is_file() {
                    w.set_keys_feedback_is_error(true);
                    w.set_keys_feedback_text(SharedString::from(
                        "请先导入 prod.keys（需包含 header_key 与 key_area_key），再从 NCA / 固件包提取",
                    ));
                    return;
                }
            }
            let st_bg = st_ref.clone();
            let weak_bg = weak.clone();
            std::thread::spawn(move || {
                let picked = pick_via_system_dialog(KeyPickerMode::FirmwareOrNca, false);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(path) = picked {
                        dispatch_key_source(path, KeyPickerMode::FirmwareOrNca, st_bg, weak_bg);
                    }
                });
            });
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_extract_firmware_dir_dialog(move || {
            let Some(w) = weak.upgrade() else { return };
            {
                let st = st_ref.lock().unwrap();
                if st.runtime.is_gamescope {
                    w.set_keys_feedback_is_error(true);
                    w.set_keys_feedback_text(SharedString::from(
                        "选择固件文件夹需在桌面模式下使用系统文件管理器进行，请切换至桌面模式打开 DeckShare",
                    ));
                    return;
                }
                if !st.paths.prod_keys.is_file() {
                    w.set_keys_feedback_is_error(true);
                    w.set_keys_feedback_text(SharedString::from(
                        "请先导入 prod.keys（需包含 header_key 与 key_area_key），再从固件目录提取",
                    ));
                    return;
                }
            }
            let st_bg = st_ref.clone();
            let weak_bg = weak.clone();
            std::thread::spawn(move || {
                let picked = pick_via_system_dialog(KeyPickerMode::FirmwareOrNca, true);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(path) = picked {
                        dispatch_key_source(path, KeyPickerMode::FirmwareOrNca, st_bg, weak_bg);
                    }
                });
            });
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_cancel_key_extraction(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            if let Some(cancel) = st.extract_cancel.take() {
                cancel.store(true, Ordering::Relaxed);
            }
            w.set_keys_extracting(false);
            w.set_keys_feedback_is_error(false);
            w.set_keys_feedback_text(SharedString::from("已取消提取"));
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_register_steam_shortcut(move || {
            let Some(w) = weak.upgrade() else { return };
            let rt = st_ref.lock().unwrap().runtime.clone();
            match register_in_steam_shortcut(&rt) {
                Ok(msg) => {
                    w.set_steam_shortcut_is_error(false);
                    w.set_steam_shortcut_feedback(SharedString::from(msg));
                }
                Err(err) => {
                    w.set_steam_shortcut_is_error(true);
                    w.set_steam_shortcut_feedback(SharedString::from(err.to_string()));
                }
            }
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_finish_onboarding(move |add_to_steam| {
            let Some(w) = weak.upgrade() else { return };
            if add_to_steam {
                let rt = st_ref.lock().unwrap().runtime.clone();
                match register_in_steam_shortcut(&rt) {
                    Ok(msg) => {
                        w.set_steam_shortcut_is_error(false);
                        w.set_steam_shortcut_feedback(SharedString::from(msg));
                    }
                    Err(err) => {
                        w.set_steam_shortcut_is_error(true);
                        w.set_steam_shortcut_feedback(SharedString::from(err.to_string()));
                        return;
                    }
                }
            }
            let mut st = st_ref.lock().unwrap();
            st.cfg.setup_completed = true;
            let _ = st.cfg.save(&st.paths);
            st.sync_to_window(&w);
            w.set_page(0);
            w.set_home_focus(0);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_restart_onboarding(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            if st.runtime.is_gamescope {
                w.set_page(7);
                return;
            }
            st.refresh_adapters();
            st.refresh_steam_accounts(&w);
            st.sync_to_window(&w);
            w.set_wizard_step(0);
            w.set_page(8);
        });
    }

    {
        win.on_quit_app(move || {
            let _ = slint::quit_event_loop();
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_open_name_modal(move || {
            let Some(w) = weak.upgrade() else { return };
            let st = st_ref.lock().unwrap();
            w.set_draft_player_name(SharedString::from(st.cfg.profile.display_name.as_str()));
            w.set_name_modal_error(SharedString::from(""));
            // Default focus to "使用 Steam 昵称" when available so controller users can sync in 1 press,
            // or "保存昵称" otherwise; D-pad Left/Right moves across all 4 modal buttons.
            let has_steam_name = !w.get_steam_persona_name().is_empty();
            w.set_name_modal_focus(if has_steam_name { 1 } else { 3 });
            w.set_show_name_modal(true);
            trigger_steamos_virtual_keyboard();
        });
    }

    {
        win.on_trigger_virtual_keyboard(move || {
            trigger_steamos_virtual_keyboard();
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_apply_steam_persona_name(move || {
            let Some(w) = weak.upgrade() else { return };
            let persona = {
                let st = st_ref.lock().unwrap();
                st.steam_accounts
                    .first()
                    .and_then(|p| p.persona_name.clone())
            };
            let Some(raw) = persona else {
                w.set_name_modal_error(SharedString::from("未读取到本机 Steam 账号昵称"));
                return;
            };
            let safe = sanitize_persona_name(&raw);
            w.set_draft_player_name(SharedString::from(safe.as_str()));
            w.invoke_save_player_name(SharedString::from(safe));
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_save_player_name(move |raw_name| {
            let Some(w) = weak.upgrade() else { return };
            let trimmed = raw_name.trim().to_owned();
            if trimmed.is_empty() {
                w.set_name_modal_error(SharedString::from("昵称不能为空"));
                w.set_profile_feedback_is_error(true);
                w.set_profile_feedback_text(SharedString::from("昵称不能为空"));
                return;
            }
            if trimmed.len() > profile::MAX_NAME_BYTES {
                let msg = format!(
                    "昵称过长（当前 {} 字节，最多 {} 字节）",
                    trimmed.len(),
                    profile::MAX_NAME_BYTES
                );
                w.set_name_modal_error(SharedString::from(msg.as_str()));
                w.set_profile_feedback_is_error(true);
                w.set_profile_feedback_text(SharedString::from(msg));
                return;
            }
            if let Err(err) = profile::validate_name(&trimmed) {
                let msg = format!("昵称不可用：{err}");
                w.set_name_modal_error(SharedString::from(msg.as_str()));
                w.set_profile_feedback_is_error(true);
                w.set_profile_feedback_text(SharedString::from(msg));
                return;
            }
            let mut st = st_ref.lock().unwrap();
            st.cfg.profile.display_name = trimmed.clone();
            if let Err(err) = st.cfg.save(&st.paths) {
                w.set_name_modal_error(SharedString::from(format!("保存失败：{err}")));
                return;
            }
            st.sync_to_window(&w);
            w.set_name_modal_error(SharedString::from(""));
            w.set_profile_feedback_is_error(false);
            w.set_profile_feedback_text(SharedString::from(format!("已保存昵称：{trimmed}")));
            w.set_show_name_modal(false);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_open_steam_profile_modal(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            st.refresh_steam_accounts(&w);
            w.set_steam_account_focus(0);
            w.set_show_steam_profile_modal(true);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_select_steam_account(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let Some(acc) = st.steam_accounts.get(idx.max(0) as usize).cloned() else {
                return;
            };
            let mut imported_parts = Vec::new();
            let safe_name = sanitize_persona_name(&acc.display_label());
            if !safe_name.is_empty() && profile::validate_name(&safe_name).is_ok() {
                st.cfg.profile.display_name = safe_name.clone();
                imported_parts.push(format!("昵称「{safe_name}」"));
            }
            if let Some(av_path) = &acc.avatar_path {
                match convert_local_image_to_avatar_jpeg(av_path) {
                    Ok(jpeg) => {
                        if atomic_write_private(&st.paths.avatar_file, &jpeg, 0o600).is_ok() {
                            st.cfg.profile.custom_avatar = true;
                            imported_parts.push("头像".to_owned());
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to convert selected Steam account avatar");
                    }
                }
            }
            let _ = st.cfg.save(&st.paths);
            st.sync_to_window(&w);
            w.set_profile_feedback_is_error(false);
            w.set_profile_feedback_text(SharedString::from(format!(
                "已从 Steam 账号导入：{}",
                imported_parts.join(" 与 ")
            )));
            w.set_show_steam_profile_modal(false);
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_pick_avatar_file(move || {
            let Some(w) = weak.upgrade() else { return };
            if st_ref.lock().unwrap().runtime.is_gamescope {
                w.set_profile_feedback_is_error(true);
                w.set_profile_feedback_text(SharedString::from(
                    "选择自定义头像图片需在桌面模式下使用系统文件管理器进行",
                ));
                return;
            }
            let st_bg = st_ref.clone();
            let weak_bg = weak.clone();
            std::thread::spawn(move || {
                let picked = pick_image_via_system_dialog();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak_bg.upgrade() else { return };
                    let Some(path) = picked else {
                        return;
                    };
                    let mut st = st_bg.lock().unwrap();
                    match convert_local_image_to_avatar_jpeg(&path) {
                        Ok(jpeg) => {
                            if let Err(err) =
                                atomic_write_private(&st.paths.avatar_file, &jpeg, 0o600)
                            {
                                w.set_profile_feedback_is_error(true);
                                w.set_profile_feedback_text(SharedString::from(format!(
                                    "保存头像失败：{err}"
                                )));
                                return;
                            }
                            st.cfg.profile.custom_avatar = true;
                            let _ = st.cfg.save(&st.paths);
                            st.sync_to_window(&w);
                            w.set_profile_feedback_is_error(false);
                            w.set_profile_feedback_text(SharedString::from(
                                "已导入自定义头像（自动裁切为 180×180 圆形）",
                            ));
                            w.set_show_steam_profile_modal(false);
                        }
                        Err(err) => {
                            w.set_profile_feedback_is_error(true);
                            w.set_profile_feedback_text(SharedString::from(format!(
                                "图片导入失败：{err}"
                            )));
                        }
                    }
                });
            });
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        win.on_reset_default_avatar(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = st_ref.lock().unwrap();
            let _ = fs::remove_file(&st.paths.avatar_file);
            st.cfg.profile.custom_avatar = false;
            let _ = st.cfg.save(&st.paths);
            st.sync_to_window(&w);
            w.set_profile_feedback_is_error(false);
            w.set_profile_feedback_text(SharedString::from("已恢复默认头像"));
            w.set_show_steam_profile_modal(false);
        });
    }

    {
        let weak = win.as_weak();
        win.on_toggle_theme(move || {
            if let Some(w) = weak.upgrade() {
                w.set_dark_mode(!w.get_dark_mode());
            }
        });
    }

    {
        win.on_install_decky_plugin(move || {
            tracing::info!("Decky plugin install requested; run scripts/install-decky-plugin.sh");
        });
    }

    {
        let st_ref = app_state.clone();
        let weak = win.as_weak();
        let sock_path = ipc_socket_path.clone();
        let audio_rx_mute = audio_rx.clone();
        win.on_toggle_audio_mute(move || {
            let Some(w) = weak.upgrade() else { return };
            let muted = !w.get_audio_muted();
            w.set_audio_muted(muted);
            if let Some(ref rx) = audio_rx_mute {
                rx.set_muted(muted);
            }
            let owner = st_ref.lock().unwrap().active_child.as_ref().map(Child::id);
            if let Some(pid) = owner {
                let _ = ControlClient::new(sock_path.clone())
                    .send_for(&ControlRequest::SetAudioMuted { muted }, Some(pid));
            }
            let mut st = st_ref.lock().unwrap();
            st.cfg.audio.enabled = !muted;
            let _ = st.cfg.save(&st.paths);
        });
    }

    {
        let weak = win.as_weak();
        let sock = ipc_socket_path.clone();
        let st_ref = app_state.clone();
        win.on_toggle_fps_overlay(move || {
            if let Some(w) = weak.upgrade() {
                let enabled = !w.get_fps_overlay();
                w.set_fps_overlay(enabled);
                let owner = st_ref.lock().unwrap().active_child.as_ref().map(Child::id);
                if let Some(pid) = owner {
                    let _ = ControlClient::new(sock.clone()).send_for(&ControlRequest::SetFpsOverlay { enabled }, Some(pid));
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        win.on_resume_stream(move || {
            if let Some(w) = weak.upgrade() {
                if w.get_has_live_video() {
                    w.set_show_stream_qam(false);
                } else {
                    w.set_show_stream_qam(false);
                    w.set_page(4);
                }
            }
        });
    }

    // Unified gamepad + keyboard navigation handlers
    // Settings uses authentic SteamOS 2-level Left/Right hierarchy (pane 0 = sidebar, pane 1 = cards)
    {
        let weak = win.as_weak();
        win.on_navigate_up(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_dropdown_modal() {
                let count = w.get_dropdown_options().row_count() as i32;
                if count > 0 {
                    w.set_dropdown_focus((w.get_dropdown_focus() + count - 1) % count);
                }
                return;
            }
            if w.get_show_howto_modal() || w.get_show_name_modal() { return; }
            if w.get_show_steam_profile_modal() {
                let acc_count = w.get_steam_accounts().row_count() as i32;
                let total = acc_count + 3;
                w.set_steam_account_focus((w.get_steam_account_focus() + total - 1) % total);
                return;
            }
            match w.get_page() {
                0 => w.set_home_focus((w.get_home_focus() + 2) % 3),
                4 => {
                    if w.get_settings_pane() == 0 {
                        w.set_settings_tab((w.get_settings_tab() + 4) % 5);
                        w.set_settings_row(0);
                    } else {
                        let max = settings_row_count(w.get_settings_tab());
                        w.set_settings_row((w.get_settings_row() + max - 1) % max);
                    }
                }
                5 if w.get_show_stream_qam() => w.set_qam_focus((w.get_qam_focus() + 4) % 5),
                6 => w.set_timeout_focus((w.get_timeout_focus() + 1) % 2),
                _ => {}
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_navigate_down(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_dropdown_modal() {
                let count = w.get_dropdown_options().row_count() as i32;
                if count > 0 {
                    w.set_dropdown_focus((w.get_dropdown_focus() + 1) % count);
                }
                return;
            }
            if w.get_show_howto_modal() || w.get_show_name_modal() { return; }
            if w.get_show_steam_profile_modal() {
                let acc_count = w.get_steam_accounts().row_count() as i32;
                let total = acc_count + 3;
                w.set_steam_account_focus((w.get_steam_account_focus() + 1) % total);
                return;
            }
            match w.get_page() {
                0 => w.set_home_focus((w.get_home_focus() + 1) % 3),
                4 => {
                    if w.get_settings_pane() == 0 {
                        w.set_settings_tab((w.get_settings_tab() + 1) % 5);
                        w.set_settings_row(0);
                    } else {
                        let max = settings_row_count(w.get_settings_tab());
                        w.set_settings_row((w.get_settings_row() + 1) % max);
                    }
                }
                5 if w.get_show_stream_qam() => w.set_qam_focus((w.get_qam_focus() + 1) % 5),
                6 => w.set_timeout_focus((w.get_timeout_focus() + 1) % 2),
                _ => {}
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_navigate_left(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_dropdown_modal() { return; }
            if w.get_show_name_modal() {
                let has_steam_name = !w.get_steam_persona_name().is_empty();
                let next = match w.get_name_modal_focus() {
                    0 => 3,
                    1 => 0,
                    2 => if has_steam_name { 1 } else { 0 },
                    _ => 2,
                };
                w.set_name_modal_focus(next);
                return;
            }
            if w.get_show_steam_profile_modal() {
                let acc_count = w.get_steam_accounts().row_count() as i32;
                let total = acc_count + 3;
                w.set_steam_account_focus((w.get_steam_account_focus() + total - 1) % total);
                return;
            }
            if w.get_page() == 4 && w.get_settings_pane() == 1 {
                if w.get_settings_tab() == 1 && w.get_settings_row() == 0 && w.get_active_slot_idx() > 0 {
                    w.invoke_select_slot(w.get_active_slot_idx() - 1);
                } else {
                    w.set_settings_pane(0);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_navigate_right(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_dropdown_modal() { return; }
            if w.get_show_name_modal() {
                let has_steam_name = !w.get_steam_persona_name().is_empty();
                let next = match w.get_name_modal_focus() {
                    0 => if has_steam_name { 1 } else { 2 },
                    1 => 2,
                    2 => 3,
                    _ => 0,
                };
                w.set_name_modal_focus(next);
                return;
            }
            if w.get_show_steam_profile_modal() {
                let acc_count = w.get_steam_accounts().row_count() as i32;
                let total = acc_count + 3;
                w.set_steam_account_focus((w.get_steam_account_focus() + 1) % total);
                return;
            }
            if w.get_page() == 4 {
                if w.get_settings_pane() == 0 {
                    w.set_settings_pane(1);
                    w.set_settings_row(0);
                } else if w.get_settings_tab() == 1 && w.get_settings_row() == 0 {
                    let next = (w.get_active_slot_idx() + 1) % 9;
                    w.invoke_select_slot(next);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_confirm_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_dropdown_modal() {
                let idx = w.get_dropdown_focus();
                w.invoke_select_dropdown_option(idx);
                return;
            }
            if w.get_show_howto_modal() {
                w.set_show_howto_modal(false);
                return;
            }
            if w.get_show_name_modal() {
                match w.get_name_modal_focus() {
                    0 => w.invoke_trigger_virtual_keyboard(),
                    1 => w.invoke_apply_steam_persona_name(),
                    2 => w.set_show_name_modal(false),
                    _ => {
                        let draft = w.get_draft_player_name();
                        w.invoke_save_player_name(draft);
                    }
                }
                return;
            }
            if w.get_show_steam_profile_modal() {
                let acc_count = w.get_steam_accounts().row_count() as i32;
                let f = w.get_steam_account_focus();
                if f < acc_count {
                    w.invoke_select_steam_account(f);
                } else if f == acc_count {
                    w.invoke_pick_avatar_file();
                } else if f == acc_count + 1 {
                    w.invoke_reset_default_avatar();
                } else {
                    w.set_show_steam_profile_modal(false);
                }
                return;
            }
            match w.get_page() {
                0 => match w.get_home_focus() {
                    0 => w.invoke_start_receive(),
                    1 => {
                        w.set_page(4);
                        w.set_settings_pane(0);
                        w.set_settings_row(0);
                    }
                    _ => w.set_show_howto_modal(true),
                },
                2 => w.invoke_accept_room(),
                4 => {
                    if w.get_settings_pane() == 0 {
                        w.set_settings_pane(1);
                        w.set_settings_row(0);
                    } else {
                        match (w.get_settings_tab(), w.get_settings_row()) {
                            (0, 0) => w.invoke_open_adapter_dropdown(),
                            (0, 1) => w.invoke_rescan_adapters(),
                            (0, 2) => w.invoke_toggle_ethernet_guard(),
                            (0, 4) => w.invoke_install_wifi_helper(),
                            (1, 0) => w.invoke_open_slot_model_dropdown(),
                            (1, 1) => w.invoke_open_device_picker(false),
                            (4, 4) => w.invoke_open_device_picker(true),
                            (1, 2) => w.invoke_toggle_nintendo_abxy(),
                            (1, 3) => w.invoke_open_mapper(),
                            (1, 4) => w.invoke_open_slot_color_dropdown(),
                            (1, 5) => w.invoke_open_deadzone_dropdown(),
                            (2, 0) => w.invoke_open_name_modal(),
                            (2, 1) => w.invoke_open_steam_profile_modal(),
                            (2, 2) => {
                                w.set_settings_tab(3);
                                w.set_settings_row(0);
                            }
                            (2, 3) => w.invoke_open_config_dir(),
                            (3, 0) => w.invoke_import_prod_keys_dialog(),
                            (3, 1) => w.invoke_import_passphrase_dialog(),
                            (3, 2) => {
                                if w.get_keys_extracting() {
                                    w.invoke_cancel_key_extraction();
                                } else {
                                    w.invoke_extract_firmware_file_dialog();
                                }
                            }
                            (3, 3) => w.invoke_open_keys_dir(),
                            (4, 0) => w.invoke_toggle_theme(),
                            (4, 1) => w.invoke_register_steam_shortcut(),
                            (4, 2) => w.invoke_restart_onboarding(),
                            (4, 3) => {
                                w.set_page(5);
                                w.set_show_stream_qam(true);
                                w.set_qam_focus(0);
                            }
                            _ => {}
                        }
                    }
                }
                5 if w.get_show_stream_qam() => match w.get_qam_focus() {
                    0 => w.invoke_resume_stream(),
                    1 => w.invoke_toggle_audio_mute(),
                    2 => w.invoke_toggle_fps_overlay(),
                    3 => w.invoke_cycle_slot_model(),
                    _ => w.invoke_leave_room(),
                },
                6 => match w.get_timeout_focus() {
                    0 => w.invoke_start_receive(),
                    _ => w.set_page(0),
                },
                7 => w.invoke_quit_app(),
                _ => {}
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_back_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_dropdown_modal() {
                w.set_show_dropdown_modal(false);
                return;
            }
            if w.get_show_howto_modal() {
                w.set_show_howto_modal(false);
                return;
            }
            if w.get_show_name_modal() {
                w.set_show_name_modal(false);
                return;
            }
            if w.get_show_steam_profile_modal() {
                w.set_show_steam_profile_modal(false);
                return;
            }
            match w.get_page() {
                1 => w.invoke_cancel_scan(),
                2 | 3 => w.invoke_leave_room(),
                4 => {
                    if w.get_settings_pane() == 1 {
                        w.set_settings_pane(0);
                    } else {
                        w.set_page(0);
                    }
                }
                5 if w.get_show_stream_qam() => w.invoke_resume_stream(),
                6 => w.set_page(0),
                7 => w.invoke_quit_app(),
                _ => {}
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_x_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_page() == 0 {
                w.set_page(4);
                w.set_settings_pane(0);
                w.set_settings_row(0);
            } else if w.get_page() == 4 && w.get_settings_pane() == 1 && w.get_settings_tab() == 2 {
                w.invoke_open_config_dir();
            } else if w.get_page() == 4 && w.get_settings_pane() == 1 && w.get_settings_tab() == 3 {
                w.invoke_open_keys_dir();
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_y_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_page() == 2 {
                w.invoke_rescan_room();
            } else if w.get_page() == 4 && w.get_settings_pane() == 1 && w.get_settings_tab() == 0 {
                w.invoke_rescan_adapters();
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_menu_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_show_howto_modal() {
                w.set_show_howto_modal(false);
            } else if w.get_page() == 0 {
                w.set_show_howto_modal(true);
            } else if w.get_page() == 5 {
                let next = !w.get_show_stream_qam();
                w.set_show_stream_qam(next);
                if next {
                    w.set_qam_focus(0);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_l1_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_page() == 4
                && w.get_settings_tab() == 1
                && !w.get_show_dropdown_modal()
                && !w.get_map_open()
            {
                let prev = (w.get_active_slot_idx() + 8) % 9;
                w.invoke_select_slot(prev);
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_r1_action(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_page() == 4
                && w.get_settings_tab() == 1
                && !w.get_show_dropdown_modal()
                && !w.get_map_open()
            {
                let next = (w.get_active_slot_idx() + 1) % 9;
                w.invoke_select_slot(next);
            }
        });
    }

    // Spawn Linux joydev gamepad navigator thread
    let weak_pad = win.as_weak();
    let pad_handle = spawn_gamepad_nav(stop_flag.clone(), move |ev| {
        let weak = weak_pad.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            // While the controller mapping screen is open (without a dropdown on top),
            // never route gamepad inputs as UI navigation so sticks & buttons act purely as
            // live test preview + capture input (+ Hold-B exit handled inside mapper.rs).
            if w.get_map_open() && !w.get_show_dropdown_modal() {
                return;
            }
            // While streaming fullscreen with Quick Menu CLOSED, only respond to QuickMenuChord
            // so gameplay buttons forwarded to Switch 2 never interfere with the GUI!
            if w.get_page() == 5 && !w.get_show_stream_qam() {
                if matches!(ev, PadNavEvent::QuickMenuChord) {
                    w.set_show_stream_qam(true);
                    w.set_qam_focus(0);
                }
                return;
            }
            match ev {
                PadNavEvent::Up => w.invoke_navigate_up(),
                PadNavEvent::Down => w.invoke_navigate_down(),
                PadNavEvent::Left => w.invoke_navigate_left(),
                PadNavEvent::Right => w.invoke_navigate_right(),
                PadNavEvent::Confirm => w.invoke_confirm_action(),
                PadNavEvent::Back => w.invoke_back_action(),
                PadNavEvent::X => w.invoke_x_action(),
                PadNavEvent::Y => w.invoke_y_action(),
                PadNavEvent::Menu => w.invoke_menu_action(),
                PadNavEvent::L1 => w.invoke_l1_action(),
                PadNavEvent::R1 => w.invoke_r1_action(),
                PadNavEvent::QuickMenuChord => {
                    if w.get_page() == 5 {
                        w.invoke_resume_stream();
                    } else {
                        w.set_page(5);
                        w.set_show_stream_qam(true);
                        w.set_qam_focus(0);
                    }
                }
            }
        });
    });

    let _ = SessionPhase::Idle;
    win.run()?;
    stop_flag.store(true, Ordering::Relaxed);
    let _ = pad_handle.join();
    Ok(())
}
