use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use deckshare_core::{
    catalog,
    config::{
        AppConfig, AppPaths, atomic_write_private, import_secret_file,
        open_directory_in_file_manager,
    },
    passphrase, profile,
};
use deckshare_input::linux_backend::enumerate_controllers;
use deckshare_media::probe::probe_media;
use deckshare_wifi::{
    compat::assess_all,
    install::{check_status, install_helper, uninstall_helper},
    inventory::discover_wireless,
};
use std::{path::PathBuf, sync::atomic::AtomicBool};

#[derive(Args)]
pub struct ProfileCmd {
    #[command(subcommand)]
    action: ProfileAction,
}

#[derive(Subcommand)]
enum ProfileAction {
    /// Display current participant display name and avatar status
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Set participant display name (UTF-8 <= 32 bytes)
    SetName { name: String },
    /// Set participant avatar from PNG, JPEG, or WebP (auto-cropped to 180x180 JPEG <= 40 KiB)
    SetAvatar { image: PathBuf },
    /// Reset avatar to the built-in default placeholder
    ResetAvatar,
}

pub fn run_profile(paths: &AppPaths, cmd: ProfileCmd) -> Result<()> {
    match cmd.action {
        ProfileAction::Show { json } => {
            let cfg = AppConfig::load(paths)?;
            let avatar_bytes = paths.load_avatar_jpeg()?;
            let (w, h) = profile::validate_avatar_jpeg(&avatar_bytes)?;
            let custom = paths.avatar_file.exists();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "display_name": cfg.profile.display_name,
                        "display_name_utf8_bytes": cfg.profile.display_name.len(),
                        "custom_avatar": custom,
                        "avatar_path": if custom { Some(&paths.avatar_file) } else { None },
                        "avatar_dimensions": [w, h],
                        "avatar_bytes": avatar_bytes.len(),
                    }))?
                );
            } else {
                println!(
                    "Display name : {} ({}/{} UTF-8 bytes)",
                    cfg.profile.display_name,
                    cfg.profile.display_name.len(),
                    profile::MAX_NAME_BYTES
                );
                println!(
                    "Avatar       : {} ({w}x{h} JPEG, {} / {} bytes)",
                    if custom {
                        paths.avatar_file.display().to_string()
                    } else {
                        "built-in default".to_owned()
                    },
                    avatar_bytes.len(),
                    profile::MAX_AVATAR_BYTES
                );
            }
            Ok(())
        }
        ProfileAction::SetName { name } => {
            profile::validate_name(&name)?;
            let mut cfg = AppConfig::load(paths)?;
            cfg.profile.display_name = name.clone();
            cfg.save(paths)?;
            println!(
                "Display name updated to `{name}` ({}/{} UTF-8 bytes).",
                name.len(),
                profile::MAX_NAME_BYTES
            );
            Ok(())
        }
        ProfileAction::SetAvatar { image } => {
            let jpeg = profile::convert_avatar_file(&image)?;
            paths.ensure_initialized()?;
            atomic_write_private(&paths.avatar_file, &jpeg, 0o600)?;
            let mut cfg = AppConfig::load(paths)?;
            cfg.profile.custom_avatar = true;
            cfg.save(paths)?;
            println!(
                "Avatar converted and saved to {} (180x180 JPEG, {} bytes).",
                paths.avatar_file.display(),
                jpeg.len()
            );
            Ok(())
        }
        ProfileAction::ResetAvatar => {
            if paths.avatar_file.exists() {
                std::fs::remove_file(&paths.avatar_file)?;
            }
            let mut cfg = AppConfig::load(paths)?;
            cfg.profile.custom_avatar = false;
            cfg.save(paths)?;
            println!("Avatar reset to built-in default.");
            Ok(())
        }
    }
}

#[derive(Args)]
pub struct ConfigCmd {
    #[command(subcommand)]
    action: ConfigAction,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Print the configuration (or keys) directory path
    Dir {
        #[arg(long)]
        keys: bool,
    },
    /// Open the configuration (or keys) directory in the desktop file manager
    Open {
        #[arg(long)]
        keys: bool,
    },
    /// Initialize ~/.config/deckshare directories with strict 0700 permissions
    Init,
    /// Print the effective configuration
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Update general playback preferences
    Set {
        /// Requested video resolution, e.g. 960x540 or 1280x720
        #[arg(long)]
        video_size: Option<String>,
        /// Target receive bitrate ceiling in kbps (600..2000)
        #[arg(long)]
        receive_kbps: Option<u32>,
        /// Enable or disable live audio playback
        #[arg(long)]
        audio: Option<bool>,
        /// Allow starting Wi-Fi sessions without wired Ethernet connected
        #[arg(long)]
        allow_no_ethernet: Option<bool>,
    },
}

pub fn parse_video_size(spec: &str) -> Result<(u32, u32)> {
    let (w, h) = spec
        .split_once(['x', 'X'])
        .ok_or_else(|| anyhow::anyhow!("expected WIDTHxHEIGHT (e.g. 1280x720)"))?;
    let w: u32 = w.parse()?;
    let h: u32 = h.parse()?;
    ensure!(
        (320..=1920).contains(&w) && (180..=1080).contains(&h),
        "video size must be between 320x180 and 1920x1080"
    );
    Ok((w, h))
}

pub fn run_config(paths: &AppPaths, cmd: ConfigCmd) -> Result<()> {
    match cmd.action {
        ConfigAction::Dir { keys } => {
            let dir = if keys { &paths.keys_dir } else { &paths.root };
            println!("{}", dir.display());
            Ok(())
        }
        ConfigAction::Open { keys } => {
            let dir = if keys { &paths.keys_dir } else { &paths.root };
            let launched = open_directory_in_file_manager(dir)?;
            if launched {
                println!("Opened directory: {}", dir.display());
            } else {
                println!("Directory path: {}", dir.display());
                println!("(No graphical session / xdg-open available; open this path manually.)");
            }
            Ok(())
        }
        ConfigAction::Init => {
            paths.ensure_initialized()?;
            let cfg = AppConfig::load(paths)?;
            cfg.save(paths)?;
            println!("Initialized DeckShare directory at {}", paths.root.display());
            println!("  Config : {}", paths.config_file.display());
            println!("  Keys   : {}", paths.keys_dir.display());
            Ok(())
        }
        ConfigAction::Show { json } => {
            let cfg = AppConfig::load(paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            } else {
                println!("{}", toml::to_string_pretty(&cfg)?);
            }
            Ok(())
        }
        ConfigAction::Set {
            video_size,
            receive_kbps,
            audio,
            allow_no_ethernet,
        } => {
            let mut cfg = AppConfig::load(paths)?;
            if let Some(size) = video_size {
                let (w, h) = parse_video_size(&size)?;
                cfg.video.width = w;
                cfg.video.height = h;
            }
            if let Some(kbps) = receive_kbps {
                cfg.video.receive_kbps = kbps;
            }
            if let Some(a) = audio {
                cfg.audio.enabled = a;
            }
            if let Some(allow) = allow_no_ethernet {
                cfg.allow_no_ethernet = allow;
            }
            cfg.save(paths)?;
            println!("Configuration saved to {}", paths.config_file.display());
            Ok(())
        }
    }
}

#[derive(Args)]
pub struct KeysCmd {
    #[command(subcommand)]
    action: KeysAction,
}

#[derive(Subcommand)]
enum KeysAction {
    /// Inspect presence and validity of prod.keys and passphrases (never prints secrets)
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Import your prod.keys into ~/.config/deckshare/keys/prod.keys (0600)
    ImportProd {
        source: PathBuf,
        #[arg(long)]
        force: bool,
    },
    /// Import a shared or per-game GameShare passphrase (16..64 raw bytes, 0600)
    ImportPassphrase {
        source: PathBuf,
        /// Optional 16-digit hex game ID for a title-specific override
        #[arg(long)]
        game: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Extract the 16-byte passphrase offline from your own SYSTEM / splay NCA / main NSO
    ExtractPassphrase {
        #[arg(long)]
        source: PathBuf,
        /// Optional path to prod.keys (defaults to ~/.config/deckshare/keys/prod.keys)
        #[arg(long)]
        keys: Option<PathBuf>,
        /// Optional output path (defaults to ~/.config/deckshare/keys/gameshare-passphrase.bin)
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

pub fn run_keys(paths: &AppPaths, cmd: KeysCmd) -> Result<()> {
    match cmd.action {
        KeysAction::Status { json } => {
            let inv = paths.inspect_keys();
            if json {
                println!("{}", serde_json::to_string_pretty(&inv)?);
                return Ok(());
            }
            println!("Keys directory   : {}", inv.keys_dir.display());
            println!(
                "prod.keys        : {}",
                if inv.prod_keys_valid {
                    format!(
                        "OK (master_keys={}, auth_key_12={})",
                        inv.prod_keys_master_count, inv.prod_keys_has_auth_key
                    )
                } else if inv.prod_keys_present {
                    format!("INVALID ({})", inv.prod_keys_error.as_deref().unwrap_or("unknown"))
                } else {
                    "missing".to_owned()
                }
            );
            println!(
                "Shared passphrase: {}",
                if inv.shared_passphrase_valid {
                    format!("OK ({} bytes)", inv.shared_passphrase_bytes.unwrap_or(0))
                } else if inv.shared_passphrase_present {
                    format!(
                        "INVALID ({})",
                        inv.shared_passphrase_error.as_deref().unwrap_or("unknown")
                    )
                } else {
                    "missing".to_owned()
                }
            );
            if !inv.title_overrides.is_empty() {
                println!("Title overrides  : {}", inv.title_overrides.join(", "));
            }
            Ok(())
        }
        KeysAction::ImportProd { source, force } => {
            // Validate parseability before copying.
            let _ = deckshare_core::ldn::Keys::load(&source)?;
            paths.ensure_initialized()?;
            let n = import_secret_file(&source, &paths.prod_keys, 32..=4 * 1024 * 1024, force)?;
            println!(
                "Imported prod.keys ({n} bytes, mode 0600) to {}.",
                paths.prod_keys.display()
            );
            Ok(())
        }
        KeysAction::ImportPassphrase {
            source,
            game,
            force,
        } => {
            paths.ensure_initialized()?;
            let dest = match &game {
                Some(id) => {
                    ensure!(catalog::validate_app_id(id), "invalid 16-digit hex game ID");
                    paths.title_passphrase_path(id)?
                }
                None => paths.shared_passphrase.clone(),
            };
            let n = import_secret_file(&source, &dest, 16..=64, force)?;
            println!(
                "Imported passphrase ({n} bytes, mode 0600) to {}.",
                dest.display()
            );
            Ok(())
        }
        KeysAction::ExtractPassphrase {
            source,
            keys,
            output,
        } => {
            paths.ensure_initialized()?;
            let keys_path = keys.unwrap_or_else(|| paths.prod_keys.clone());
            let out_path = output.unwrap_or_else(|| paths.shared_passphrase.clone());
            passphrase::extract_to_file(&source, &keys_path, &out_path, &AtomicBool::new(false))?;
            println!(
                "Extracted 16-byte passphrase to {} (secret bytes are never displayed).",
                out_path.display()
            );
            Ok(())
        }
    }
}

#[derive(Args)]
pub struct SetupCmd {
    #[command(subcommand)]
    action: SetupAction,
}

#[derive(Subcommand)]
enum SetupAction {
    /// One-time root installation of the passwordless Wi-Fi helper under /var/lib/deckshare
    Install {
        /// Username to grant passwordless helper access (defaults to $SUDO_USER)
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        helper_bin: Option<PathBuf>,
        #[arg(long)]
        python_dir: Option<PathBuf>,
        /// Directory containing vendored ldn-0.0.22 and deps (e.g. ../Deck-Receiver/build/ldn)
        #[arg(long)]
        ldn_vendor: Option<PathBuf>,
    },
    /// Verify whether the passwordless Wi-Fi helper is installed and responding
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Remove /var/lib/deckshare and /etc/sudoers.d/deckshare-wifi cleanly
    Uninstall,
}

pub fn run_setup(cmd: SetupCmd) -> Result<()> {
    match cmd.action {
        SetupAction::Install {
            user,
            helper_bin,
            python_dir,
            ldn_vendor,
        } => {
            let manifest = install_helper(
                user.as_deref(),
                helper_bin.as_deref(),
                python_dir.as_deref(),
                ldn_vendor.as_deref(),
            )?;
            println!(
                "Installed passwordless Wi-Fi helper v{} for user `{}`.",
                manifest.version, manifest.installed_for_user
            );
            println!("  Helper  : /var/lib/deckshare/libexec/deckshare-wifi-helper");
            println!("  Sudoers : /etc/sudoers.d/zz-deckshare-wifi");
            println!("SteamOS read-only /usr partition was NOT modified.");
            println!("Run `deckshare setup status` as your normal user to confirm passwordless access.");
            Ok(())
        }
        SetupAction::Status { json } => {
            let status = check_status();
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            println!("Helper installed  : {}", status.helper_installed);
            println!("Sudoers present   : {}", status.sudoers_present);
            println!("Passwordless ping : {}", status.passwordless_ping_ok);
            println!("Python LDN ready  : {}", status.python_ldn_ready);
            println!("Detail            : {}", status.detail);
            Ok(())
        }
        SetupAction::Uninstall => {
            uninstall_helper()?;
            println!("Removed DeckShare Wi-Fi helper and sudoers rule.");
            Ok(())
        }
    }
}

#[derive(Args)]
pub struct DoctorArgs {
    /// Also run VA-API hardware decode smoke tests via FFmpeg
    #[arg(long)]
    pub vaapi: bool,
    #[arg(long)]
    pub json: bool,
}

pub fn run_doctor(paths: &AppPaths, args: &DoctorArgs) -> Result<()> {
    let wifi = discover_wireless()?;
    let assessments = assess_all(&wifi);
    let helper = check_status();
    let media = probe_media(args.vaapi);
    let controllers = enumerate_controllers();
    let keys = paths.inspect_keys();

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "config_dir": paths.root,
                "keys": keys,
                "wifi_helper": helper,
                "ethernet_connected": wifi.ethernet_connected,
                "adapters": assessments,
                "media": media,
                "controllers": controllers,
            }))?
        );
        return Ok(());
    }

    println!("=== DeckShare Doctor ===");
    println!("Config directory  : {}", paths.root.display());
    println!(
        "Keys              : prod.keys={}, shared_passphrase={}",
        if keys.prod_keys_valid { "OK" } else { "MISSING/INVALID" },
        if keys.shared_passphrase_valid { "OK" } else { "MISSING/INVALID" }
    );
    println!(
        "Wi-Fi helper      : installed={}, passwordless={}, python_ldn={}",
        helper.helper_installed, helper.passwordless_ping_ok, helper.python_ldn_ready
    );
    println!(
        "Wireless adapters : {} detected (wired ethernet={})",
        assessments.len(),
        wifi.ethernet_connected
    );
    for a in &assessments {
        println!(
            "  - {:<8} {:<26} driver={:<13} compat={}",
            a.adapter.interface,
            a.chipset_label,
            a.adapter.driver.as_deref().unwrap_or("-"),
            a.grade.as_str()
        );
    }
    println!(
        "Media tools       : ffmpeg={}, ffplay={}, render_nodes={}",
        media.ffmpeg_found,
        media.ffplay_found,
        media.render_nodes.len()
    );
    for v in &media.vaapi {
        println!(
            "  - VA-API {:<10} {} ({})",
            v.codec,
            v.status,
            v.detail.as_deref().unwrap_or("")
        );
    }
    println!("Controllers       : {} detected", controllers.len());
    for c in &controllers {
        println!("  - {} ({}, preset={})", c.name, c.stable_id, c.detected_preset.as_str());
    }
    Ok(())
}
