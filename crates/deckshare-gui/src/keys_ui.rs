//! Key import, firmware/NCA passphrase extraction helpers, and GameScope-native file browser.
//! Never logs or displays secret key bytes or passphrase values.
use anyhow::{Context, Result, ensure};
use deckshare_core::{
    config::{AppPaths, import_secret_file},
    ldn,
    passphrase::{extract_to_managed_file, prod_keys_has_header_key},
};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPickerMode {
    ProdKeys,
    PassphraseBin,
    FirmwareOrNca,
}

impl KeyPickerMode {
    pub fn modal_title(self) -> &'static str {
        match self {
            Self::ProdKeys => "导入 prod.keys",
            Self::PassphraseBin => "导入 passphrase.bin",
            Self::FirmwareOrNca => "从 NCA / 完整固件包提取 passphrase.bin",
        }
    }

    pub fn modal_hint(self) -> &'static str {
        match self {
            Self::ProdKeys => "选择 Switch 导出的 prod.keys 文件（将以 0600 权限安全保存到本地配置目录）",
            Self::PassphraseBin => "选择已提取的 16–64 字节二进制 gameshare-passphrase.bin 文件",
            Self::FirmwareOrNca => "支持完整固件 .zip、固件文件夹（按 X 选中当前目录）、splay Program .nca 或 ExeFS main NSO",
        }
    }

    pub fn allows_folder_selection(self) -> bool {
        matches!(self, Self::FirmwareOrNca)
    }
}

#[derive(Clone, Debug)]
pub struct BrowserEntry {
    pub label: String,
    pub sublabel: String,
    pub badge: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_firmware_dir: bool,
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/deck"))
}

pub fn quick_location_path(tab: i32) -> Option<PathBuf> {
    let home = home_dir();
    match tab {
        0 => None, // Auto-discovery virtual view
        1 => {
            let dl = home.join("Downloads");
            Some(if dl.is_dir() { dl } else { home })
        }
        2 => Some(home),
        3 => {
            let media = PathBuf::from("/run/media");
            if media.is_dir() {
                Some(media)
            } else {
                Some(PathBuf::from("/mnt"))
            }
        }
        _ => Some(home),
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn is_nso_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == *b"NSO0"
}

fn looks_like_firmware_dir(dir: &Path) -> bool {
    if dir.join("Contents/registered").is_dir() {
        return true;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut nca_count = 0usize;
    for entry in entries.flatten().take(64) {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("nca"))
        {
            nca_count += 1;
            if nca_count >= 2 {
                return true;
            }
        }
    }
    false
}

fn file_matches_mode(path: &Path, len: u64, mode: KeyPickerMode) -> Option<(&'static str, String)> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    match mode {
        KeyPickerMode::ProdKeys => {
            if (lower == "prod.keys" || lower.ends_with(".keys")) && (1..=2 * 1024 * 1024).contains(&len) {
                Some(("KEYS", format_size(len)))
            } else {
                None
            }
        }
        KeyPickerMode::PassphraseBin => {
            if (lower.ends_with(".bin") || lower.contains("passphrase")) && (16..=64).contains(&len) {
                Some(("BIN", format!("{len} B")))
            } else {
                None
            }
        }
        KeyPickerMode::FirmwareOrNca => {
            if lower.ends_with(".zip") && len >= 1024 {
                Some(("ZIP", format!("固件压缩包 · {}", format_size(len))))
            } else if lower.ends_with(".nca") && len >= 0xc00 {
                Some(("NCA", format!("NCA 文件 · {}", format_size(len))))
            } else if (lower == "main" || lower.ends_with(".nso")) && len >= 256 && is_nso_file(path) {
                Some(("NSO", format!("ExeFS main · {}", format_size(len))))
            } else {
                None
            }
        }
    }
}

fn friendly_parent(path: &Path) -> String {
    let home = home_dir();
    let parent = path.parent().unwrap_or(path);
    if let Ok(rel) = parent.strip_prefix(&home) {
        let s = rel.display().to_string();
        if s.is_empty() {
            "~".to_owned()
        } else {
            format!("~/{s}")
        }
    } else {
        parent.display().to_string()
    }
}

/// Smartly discover candidate key / firmware files across common Steam Deck folders (Downloads, Desktop, Documents, Home, SD/USB).
pub fn discover_key_candidates(mode: KeyPickerMode) -> Vec<BrowserEntry> {
    let home = home_dir();
    let mut roots: Vec<PathBuf> = vec![
        home.join("Downloads"),
        home.join("Desktop"),
        home.join("Documents"),
        home.clone(),
    ];
    if let Ok(media) = fs::read_dir("/run/media") {
        for user_or_mount in media.flatten().take(8) {
            let p = user_or_mount.path();
            if p.is_dir() {
                roots.push(p.clone());
                if let Ok(sub) = fs::read_dir(&p) {
                    for m in sub.flatten().take(8) {
                        if m.path().is_dir() {
                            roots.push(m.path());
                        }
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten().take(200) {
            let path = entry.path();
            if !seen.insert(path.clone()) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let fname = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if fname.starts_with('.') {
                continue;
            }
            if meta.is_dir() {
                if mode == KeyPickerMode::FirmwareOrNca && looks_like_firmware_dir(&path) {
                    out.push(BrowserEntry {
                        label: fname,
                        sublabel: format!("固件目录 · {}", friendly_parent(&path)),
                        badge: "固件".to_owned(),
                        path,
                        is_dir: true,
                        is_firmware_dir: true,
                    });
                } else if root != home {
                    // Check one level deeper inside Downloads/Desktop/Documents/SD for prod.keys or firmware dirs
                    if let Ok(sub_entries) = fs::read_dir(&path) {
                        for sub in sub_entries.flatten().take(80) {
                            let sp = sub.path();
                            if !seen.insert(sp.clone()) {
                                continue;
                            }
                            let Ok(smeta) = fs::symlink_metadata(&sp) else {
                                continue;
                            };
                            if smeta.file_type().is_symlink() {
                                continue;
                            }
                            if smeta.is_file()
                                && let Some((badge, size_txt)) =
                                    file_matches_mode(&sp, smeta.len(), mode)
                            {
                                let sfname = sp
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                out.push(BrowserEntry {
                                    label: sfname,
                                    sublabel: format!("{size_txt} · {}", friendly_parent(&sp)),
                                    badge: badge.to_owned(),
                                    path: sp,
                                    is_dir: false,
                                    is_firmware_dir: false,
                                });
                            }
                        }
                    }
                }
            } else if meta.is_file()
                && let Some((badge, size_txt)) = file_matches_mode(&path, meta.len(), mode)
            {
                out.push(BrowserEntry {
                    label: fname,
                    sublabel: format!("{size_txt} · {}", friendly_parent(&path)),
                    badge: badge.to_owned(),
                    path,
                    is_dir: false,
                    is_firmware_dir: false,
                });
            }
        }
    }

    // Prioritize exact filename matches (e.g. prod.keys, gameshare-passphrase.bin, firmware .zip)
    out.sort_by(|a, b| {
        let rank = |e: &BrowserEntry| -> u8 {
            let l = e.label.to_ascii_lowercase();
            match mode {
                KeyPickerMode::ProdKeys if l == "prod.keys" => 0,
                KeyPickerMode::PassphraseBin if l == "gameshare-passphrase.bin" => 0,
                KeyPickerMode::FirmwareOrNca if e.badge == "ZIP" => 0,
                KeyPickerMode::FirmwareOrNca if e.is_firmware_dir => 1,
                KeyPickerMode::FirmwareOrNca if e.badge == "NCA" => 2,
                _ => 5,
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.label.cmp(&b.label))
    });
    out.truncate(60);
    out
}

/// List a directory's folders + matching files for the GameScope-native file browser.
pub fn list_directory_entries(dir: &Path, mode: KeyPickerMode) -> Vec<BrowserEntry> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    if let Some(parent) = dir.parent()
        && parent != dir
    {
        dirs.push(BrowserEntry {
            label: ".. （返回上级目录）".to_owned(),
            sublabel: parent.display().to_string(),
            badge: "上级".to_owned(),
            path: parent.to_path_buf(),
            is_dir: true,
            is_firmware_dir: false,
        });
    }

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten().take(400) {
            let path = entry.path();
            let fname = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if fname.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let is_fw = mode == KeyPickerMode::FirmwareOrNca && looks_like_firmware_dir(&path);
                dirs.push(BrowserEntry {
                    label: fname,
                    sublabel: if is_fw {
                        "检测到 Switch 固件目录（按 A 进入 / 按 X 选中目录提取）".to_owned()
                    } else {
                        "文件夹".to_owned()
                    },
                    badge: if is_fw { "固件" } else { "目录" }.to_owned(),
                    path,
                    is_dir: true,
                    is_firmware_dir: is_fw,
                });
            } else if meta.is_file()
                && let Some((badge, size_txt)) = file_matches_mode(&path, meta.len(), mode)
            {
                files.push(BrowserEntry {
                    label: fname,
                    sublabel: size_txt,
                    badge: badge.to_owned(),
                    path,
                    is_dir: false,
                    is_firmware_dir: false,
                });
            }
        }
    }

    if dirs.len() > 1 {
        let start = if dirs[0].badge == "上级" { 1 } else { 0 };
        dirs[start..].sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    }
    files.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));

    dirs.extend(files);
    dirs
}

/// Optional desktop system file dialog (`kdialog` on SteamOS KDE or `zenity`).
pub fn pick_via_system_dialog(mode: KeyPickerMode, pick_directory: bool) -> Option<PathBuf> {
    let start_dir = quick_location_path(1)
        .unwrap_or_else(home_dir)
        .display()
        .to_string();

    if pick_directory {
        if let Ok(out) = Command::new("kdialog")
            .args(["--title", "选择 Switch 完整固件 / SYSTEM 文件夹", "--getexistingdirectory", &start_dir])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
        if let Ok(out) = Command::new("zenity")
            .args(["--file-selection", "--directory", "--title=选择 Switch 完整固件 / SYSTEM 文件夹"])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
        return None;
    }

    let (title, kfilter, zfilter) = match mode {
        KeyPickerMode::ProdKeys => (
            "选择 prod.keys 文件",
            "Switch 密钥文件 (*.keys prod.keys);;所有文件 (*)",
            "Switch 密钥文件 | *.keys prod.keys",
        ),
        KeyPickerMode::PassphraseBin => (
            "选择 passphrase.bin 文件",
            "Passphrase 文件 (*.bin);;所有文件 (*)",
            "Passphrase 文件 | *.bin",
        ),
        KeyPickerMode::FirmwareOrNca => (
            "选择固件 ZIP / splay NCA / main NSO 文件",
            "固件包与 NCA (*.zip *.nca main *.nso);;所有文件 (*)",
            "固件包与 NCA | *.zip *.nca main *.nso",
        ),
    };

    if let Ok(out) = Command::new("kdialog")
        .args(["--title", title, "--getopenfilename", &start_dir, kfilter])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return Some(PathBuf::from(s));
        }
    }

    if let Ok(out) = Command::new("zenity")
        .args([
            "--file-selection",
            &format!("--title={title}"),
            &format!("--file-filter={zfilter}"),
        ])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return Some(PathBuf::from(s));
        }
    }

    None
}

/// Validate and import `prod.keys` into `~/.config/deckshare/keys/prod.keys` (0600).
pub fn import_prod_keys_file(source: &Path, paths: &AppPaths) -> Result<String> {
    let parsed = ldn::Keys::load(source)
        .context("该文件不是有效的 Switch prod.keys（缺少有效密钥条目）")?;
    ensure!(
        parsed.master_key_count() > 0 || parsed.has_auth_key(),
        "未在文件中解析到可用的 Switch 主密钥"
    );
    import_secret_file(source, &paths.prod_keys, 1..=2 * 1024 * 1024, true)?;
    let has_hdr = prod_keys_has_header_key(&paths.prod_keys);
    if has_hdr {
        Ok(format!(
            "已导入 prod.keys（{} 组主密钥，支持从 NCA/固件包提取 bin）",
            parsed.master_key_count()
        ))
    } else {
        Ok(format!(
            "已导入 prod.keys（{} 组主密钥；注意：缺少 header_key，暂无法解密 NCA）",
            parsed.master_key_count()
        ))
    }
}

/// Validate and import a 16..=64 byte binary passphrase file into `~/.config/deckshare/keys/gameshare-passphrase.bin` (0600).
pub fn import_passphrase_bin_file(source: &Path, paths: &AppPaths) -> Result<String> {
    let n = import_secret_file(source, &paths.shared_passphrase, 16..=64, true)?;
    Ok(format!("已导入 passphrase.bin（{n} 字节，已设为 0600 私有权限）"))
}

/// Extract `gameshare-passphrase.bin` from NCA / NSO / firmware ZIP / firmware folder using managed `prod.keys`.
pub fn extract_passphrase_from_source(
    source: &Path,
    paths: &AppPaths,
    cancel: &AtomicBool,
) -> Result<String> {
    ensure!(
        paths.prod_keys.is_file(),
        "请先导入 prod.keys 后再从 NCA 或完整固件包提取"
    );
    extract_to_managed_file(source, &paths.prod_keys, &paths.shared_passphrase, true, cancel)
        .map_err(|e| anyhow::anyhow!("{}", humanize_extract_error(&e.to_string())))?;
    Ok("已成功提取并保存 16 字节 gameshare-passphrase.bin（0600）".to_owned())
}

fn humanize_extract_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("cancelled") {
        "已取消提取".to_owned()
    } else if lower.contains("header_key") {
        "prod.keys 缺少有效的 header_key，无法解密 NCA 文件头".to_owned()
    } else if lower.contains("key_area_key_") {
        format!("prod.keys 缺少对应系统版本的 key_area_key（{raw}）")
    } else if lower.contains("0100000000001048") || lower.contains("not a switch splay program nca") {
        "未在所选文件或固件包中找到 Switch splay 程序 NCA（0100000000001048）".to_owned()
    } else if lower.contains("unsupported splay build") {
        "找到 splay 模块但当前固件版本暂不在已验证列表内，未写入密钥文件".to_owned()
    } else if lower.contains("multiple splay") {
        "目录/压缩包中存在多个 splay NCA，请直接选中具体的那个 .nca 文件".to_owned()
    } else if lower.contains("hash mismatch") {
        "NCA/ExeFS 校验失败，请确认 prod.keys 版本与固件包匹配且文件未损坏".to_owned()
    } else {
        format!("提取失败：{raw}")
    }
}
