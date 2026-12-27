//! Unified ~/.config/deckshare configuration, key storage, permission auditing,
//! and desktop directory opening helpers.
use crate::{catalog, ldn::Keys, logging::LogFormat, profile};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

pub const PROD_KEYS_FILE: &str = "prod.keys";
pub const SHARED_PASSPHRASE_FILE: &str = "gameshare-passphrase.bin";
pub const TITLE_PASSPHRASE_FILE: &str = "session.bin";
pub const CONFIG_FILE: &str = "config.toml";
pub const AVATAR_FILE: &str = "avatar.jpg";

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub avatar_file: PathBuf,
    pub keys_dir: PathBuf,
    pub titles_dir: PathBuf,
    pub prod_keys: PathBuf,
    pub shared_passphrase: PathBuf,
    pub controller_profiles_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve(override_dir: Option<&Path>) -> Result<Self> {
        let root = if let Some(dir) = override_dir {
            dir.to_path_buf()
        } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        {
            xdg.join("deckshare")
        } else if let Some(home) = std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        {
            home.join(".config").join("deckshare")
        } else {
            bail!("unable to determine configuration directory (neither XDG_CONFIG_HOME nor HOME is set)");
        };
        Ok(Self::from_root(root))
    }

    pub fn from_root(root: PathBuf) -> Self {
        let keys_dir = root.join("keys");
        let titles_dir = keys_dir.join("titles");
        Self {
            config_file: root.join(CONFIG_FILE),
            avatar_file: root.join(AVATAR_FILE),
            prod_keys: keys_dir.join(PROD_KEYS_FILE),
            shared_passphrase: keys_dir.join(SHARED_PASSPHRASE_FILE),
            controller_profiles_dir: root.join("controller-profiles"),
            cache_dir: root.join("cache"),
            keys_dir,
            titles_dir,
            root,
        }
    }

    pub fn title_passphrase_path(&self, app_id: &str) -> Result<PathBuf> {
        ensure!(
            catalog::validate_app_id(app_id),
            "invalid 16-digit hexadecimal game ID: {app_id}"
        );
        Ok(self
            .titles_dir
            .join(app_id.to_ascii_uppercase())
            .join(TITLE_PASSPHRASE_FILE))
    }

    /// Create all configuration directories with strict 0700 permissions (non-symlink).
    pub fn ensure_initialized(&self) -> Result<()> {
        for dir in [
            &self.root,
            &self.keys_dir,
            &self.titles_dir,
            &self.controller_profiles_dir,
            &self.cache_dir,
        ] {
            ensure_private_dir(dir)?;
        }
        Ok(())
    }

    /// Resolve the passphrase file for a given game ID:
    /// 1) title-specific `keys/titles/<APP_ID>/session.bin`
    /// 2) shared `keys/gameshare-passphrase.bin`
    pub fn resolve_passphrase_path(&self, app_id: Option<&str>) -> Result<(PathBuf, &'static str)> {
        if let Some(id) = app_id {
            let scoped = self.title_passphrase_path(id)?;
            if scoped.exists() || scoped.is_symlink() {
                check_private_regular_file(&scoped, 16..=64)?;
                return Ok((scoped, "title-specific"));
            }
        }
        ensure!(
            self.shared_passphrase.exists() || self.shared_passphrase.is_symlink(),
            "missing shared passphrase at {}; import it with `deckshare keys import-passphrase <file>`",
            self.shared_passphrase.display()
        );
        check_private_regular_file(&self.shared_passphrase, 16..=64)?;
        Ok((self.shared_passphrase.clone(), "shared"))
    }

    pub fn read_passphrase(&self, app_id: Option<&str>) -> Result<(Vec<u8>, &'static str)> {
        let (path, kind) = self.resolve_passphrase_path(app_id)?;
        let bytes = read_private_file(&path, 16..=64)?;
        Ok((bytes, kind))
    }

    pub fn load_prod_keys(&self) -> Result<Keys> {
        ensure!(
            self.prod_keys.exists() || self.prod_keys.is_symlink(),
            "missing prod.keys at {}; import it with `deckshare keys import-prod <file>`",
            self.prod_keys.display()
        );
        check_private_regular_file(&self.prod_keys, 32..=4 * 1024 * 1024)?;
        Keys::load(&self.prod_keys)
    }

    pub fn load_avatar_jpeg(&self) -> Result<Vec<u8>> {
        if !self.avatar_file.exists() {
            return Ok(profile::DEFAULT_AVATAR_JPEG.to_vec());
        }
        let raw = read_private_file(&self.avatar_file, 4..=profile::MAX_AVATAR_BYTES)?;
        profile::validate_avatar_jpeg(&raw)?;
        Ok(raw)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportMode {
    /// Local Linux / Steam Deck Wi-Fi adapter (uses one-time root Wi-Fi helper).
    #[default]
    Wifi,
    /// Reserved ESP32 wireless bridge mode (no root privileges required).
    Esp32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub setup_completed: bool,
    pub transport_mode: TransportMode,
    pub default_interface: Option<String>,
    pub allow_no_ethernet: bool,
    pub profile: ProfileConfig,
    pub video: VideoConfig,
    pub audio: AudioConfig,
    pub logging: LoggingConfig,
    pub active_controller_profile: String,
    pub bridge: BridgeConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            setup_completed: false,
            transport_mode: TransportMode::Wifi,
            default_interface: None,
            allow_no_ethernet: false,
            profile: ProfileConfig::default(),
            video: VideoConfig::default(),
            audio: AudioConfig::default(),
            logging: LoggingConfig::default(),
            active_controller_profile: "default".to_owned(),
            bridge: BridgeConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub display_name: String,
    pub custom_avatar: bool,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            display_name: profile::APP_NAME.to_owned(),
            custom_avatar: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    pub width: u32,
    pub height: u32,
    pub receive_kbps: u32,
    pub hw_decode: bool,
    /// Stable sysfs device key. None selects the first available GPU.
    pub decode_device: Option<String>,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            width: 960,
            height: 540,
            receive_kbps: 1400,
            hw_decode: true,
            decode_device: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub enabled: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    pub format: LogFormat,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            format: LogFormat::Compact,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeConfig {
    pub port: String,
    pub baud: u32,
    pub link_baud: u32,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            port: "auto".to_owned(),
            baud: 2_000_000,
            link_baud: 2_000_000,
        }
    }
}

impl AppConfig {
    pub fn validate(&self) -> Result<()> {
        profile::validate_name(&self.profile.display_name)?;
        ensure!(
            (320..=1920).contains(&self.video.width) && (180..=1080).contains(&self.video.height),
            "video dimensions out of supported range (320x180..=1920x1080)"
        );
        ensure!(
            (600..=2000).contains(&self.video.receive_kbps),
            "receive_kbps must be within 600..=2000"
        );
        if let Some(iface) = &self.default_interface {
            ensure!(
                !iface.is_empty()
                    && iface.len() <= 15
                    && iface
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "invalid default network interface name: {iface}"
            );
        }
        Ok(())
    }

    pub fn load(paths: &AppPaths) -> Result<Self> {
        if !paths.config_file.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&paths.config_file).with_context(|| {
            format!(
                "failed to load config file {}; original file left untouched",
                paths.config_file.display()
            )
        })?;
        let cfg: Self = toml::from_str(&text)
            .context("failed to parse config.toml; original file left untouched")?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        self.validate()?;
        paths.ensure_initialized()?;
        let body = toml::to_string_pretty(self).context("failed to serialize config.toml")?;
        atomic_write_private(&paths.config_file, body.as_bytes(), 0o600)
    }
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    if path.exists() || path.is_symlink() {
        let meta = fs::symlink_metadata(path)?;
        ensure!(
            !meta.file_type().is_symlink() && meta.is_dir(),
            "refusing symlink or non-directory at {}",
            path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
        }
        return Ok(());
    }
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn check_private_regular_file(path: &Path, len_range: std::ops::RangeInclusive<usize>) -> Result<u64> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("cannot inspect file {}", path.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "refusing symlink or non-regular file at {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mode = meta.permissions().mode() & 0o777;
        ensure!(
            mode & 0o077 == 0,
            "file {} has unsafe permissions {:03o}; run `chmod 600` to make it owner-only",
            path.display(),
            mode
        );
        let euid = unsafe { libc::geteuid() };
        if euid != 0 {
            ensure!(
                meta.uid() == euid,
                "file {} is not owned by the current user",
                path.display()
            );
        }
    }
    let len = meta.len();
    ensure!(
        len >= *len_range.start() as u64 && len <= *len_range.end() as u64,
        "file {} size ({len} bytes) is outside expected range {}..={}",
        path.display(),
        len_range.start(),
        len_range.end()
    );
    Ok(len)
}

pub fn read_private_file(path: &Path, len_range: std::ops::RangeInclusive<usize>) -> Result<Vec<u8>> {
    check_private_regular_file(path, len_range.clone())?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .with_context(|| format!("failed to open private file {}", path.display()))?;
    let mut buf = Vec::new();
    file.take((*len_range.end() + 1) as u64)
        .read_to_end(&mut buf)?;
    ensure!(
        len_range.contains(&buf.len()),
        "file {} length ({} bytes) out of bounds",
        path.display(),
        buf.len()
    );
    Ok(buf)
}

pub fn atomic_write_private(target: &Path, data: &[u8], mode: u32) -> Result<()> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_private_dir(parent)?;
    }
    let tmp = target.with_extension(format!("tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(&tmp)
        .with_context(|| format!("failed to create temporary file {}", tmp.display()))?;
    let write_res = (|| -> Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    drop(file);
    fs::rename(&tmp, target)?;
    Ok(())
}

/// Safely import a private key or passphrase file into the managed keys directory.
pub fn import_secret_file(
    source: &Path,
    dest: &Path,
    len_range: std::ops::RangeInclusive<usize>,
    force: bool,
) -> Result<usize> {
    let meta = fs::symlink_metadata(source)
        .with_context(|| format!("cannot inspect source {}", source.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "source {} must be a regular file, not a symlink",
        source.display()
    );
    let data = fs::read(source)
        .with_context(|| format!("failed to read source {}", source.display()))?;
    ensure!(
        len_range.contains(&data.len()),
        "source {} size ({} bytes) is outside valid range {}..={}",
        source.display(),
        data.len(),
        len_range.start(),
        len_range.end()
    );
    if !force && (dest.exists() || dest.is_symlink()) {
        bail!(
            "destination {} already exists; pass --force to overwrite",
            dest.display()
        );
    }
    atomic_write_private(dest, &data, 0o600)?;
    Ok(data.len())
}

#[derive(Clone, Debug, Serialize)]
pub struct KeyInventory {
    pub keys_dir: PathBuf,
    pub prod_keys_present: bool,
    pub prod_keys_valid: bool,
    pub prod_keys_master_count: usize,
    pub prod_keys_has_auth_key: bool,
    pub prod_keys_error: Option<String>,
    pub shared_passphrase_present: bool,
    pub shared_passphrase_valid: bool,
    pub shared_passphrase_bytes: Option<u64>,
    pub shared_passphrase_error: Option<String>,
    pub title_overrides: Vec<String>,
}

impl AppPaths {
    pub fn inspect_keys(&self) -> KeyInventory {
        let prod_present = self.prod_keys.exists() || self.prod_keys.is_symlink();
        let (prod_valid, master_count, has_auth, prod_err) = if prod_present {
            match self.load_prod_keys() {
                Ok(k) => (true, k.master_key_count(), k.has_auth_key(), None),
                Err(e) => (false, 0, false, Some(e.to_string())),
            }
        } else {
            (false, 0, false, None)
        };

        let pass_present = self.shared_passphrase.exists() || self.shared_passphrase.is_symlink();
        let (pass_valid, pass_bytes, pass_err) = if pass_present {
            match check_private_regular_file(&self.shared_passphrase, 16..=64) {
                Ok(n) => (true, Some(n), None),
                Err(e) => (false, None, Some(e.to_string())),
            }
        } else {
            (false, None, None)
        };

        let mut title_overrides = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.titles_dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && catalog::validate_app_id(name)
                    && entry.path().join(TITLE_PASSPHRASE_FILE).is_file()
                {
                    title_overrides.push(name.to_ascii_uppercase());
                }
            }
            title_overrides.sort();
        }

        KeyInventory {
            keys_dir: self.keys_dir.clone(),
            prod_keys_present: prod_present,
            prod_keys_valid: prod_valid,
            prod_keys_master_count: master_count,
            prod_keys_has_auth_key: has_auth,
            prod_keys_error: prod_err,
            shared_passphrase_present: pass_present,
            shared_passphrase_valid: pass_valid,
            shared_passphrase_bytes: pass_bytes,
            shared_passphrase_error: pass_err,
            title_overrides,
        }
    }
}

/// Open a directory in the desktop file manager (Linux xdg-open).
/// Returns Ok(true) if launched, Ok(false) if no graphical session/opener is available.
pub fn open_directory_in_file_manager(dir: &Path) -> Result<bool> {
    ensure_private_dir(dir)?;
    let has_display = std::env::var_os("DISPLAY").is_some()
        || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if !has_display {
        return Ok(false);
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match Command::new(opener).arg(dir).spawn() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to launch {opener}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(label: &str) -> AppPaths {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "deckshare-cfg-test-{label}-{}-{stamp}",
            std::process::id()
        ));
        AppPaths::from_root(dir)
    }

    #[test]
    fn decoder_settings_preserve_legacy_software_mode() {
        let legacy: VideoConfig = toml::from_str("hw_decode = false").unwrap();
        assert!(!legacy.hw_decode && legacy.decode_device.is_none());
        let automatic: VideoConfig = toml::from_str("").unwrap();
        assert!(automatic.hw_decode && automatic.decode_device.is_none());
    }

    #[test]
    fn config_round_trip_and_key_import() {
        let paths = temp_paths("rt");
        paths.ensure_initialized().unwrap();
        let mut cfg = AppConfig::default();
        cfg.setup_completed = true;
        cfg.transport_mode = TransportMode::Esp32;
        cfg.default_interface = Some("wlp4s0".into());
        cfg.profile.display_name = "SteamDeck".into();
        cfg.video.width = 1280;
        cfg.video.height = 720;
        cfg.video.decode_device = Some("0000:01:00.0".into());
        cfg.save(&paths).unwrap();

        let loaded = AppConfig::load(&paths).unwrap();
        assert!(loaded.setup_completed);
        assert_eq!(loaded.video.decode_device, cfg.video.decode_device);
        assert_eq!(loaded.transport_mode, TransportMode::Esp32);
        assert_eq!(loaded.default_interface.as_deref(), Some("wlp4s0"));
        assert_eq!(loaded.profile.display_name, "SteamDeck");
        assert_eq!((loaded.video.width, loaded.video.height), (1280, 720));

        // Import passphrase and verify no-overwrite protection.
        let src = paths.cache_dir.join("src-pass.bin");
        fs::write(&src, [0x11u8; 16]).unwrap();
        import_secret_file(&src, &paths.shared_passphrase, 16..=64, false).unwrap();
        assert!(import_secret_file(&src, &paths.shared_passphrase, 16..=64, false).is_err());
        let (bytes, kind) = paths.read_passphrase(None).unwrap();
        assert_eq!(kind, "shared");
        assert_eq!(bytes, vec![0x11u8; 16]);

        let _ = fs::remove_dir_all(&paths.root);
    }
}
