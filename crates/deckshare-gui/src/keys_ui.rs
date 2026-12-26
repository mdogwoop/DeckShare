//! Key import, firmware/NCA passphrase extraction helpers, and Desktop Mode native file/folder dialogs.
//! Never scans user folders automatically and never logs or displays secret key bytes.
use anyhow::{Context, Result, ensure};
use deckshare_core::{
    config::{AppPaths, import_secret_file},
    ldn,
    passphrase::{extract_to_managed_file, prod_keys_has_header_key},
};
use std::{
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

fn default_start_dir() -> String {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/deck"));
    let dl = home.join("Downloads");
    if dl.is_dir() {
        dl.display().to_string()
    } else {
        home.display().to_string()
    }
}

/// Native Desktop Mode file or folder picker (`kdialog` on SteamOS KDE, fallback `zenity`).
pub fn pick_via_system_dialog(mode: KeyPickerMode, pick_directory: bool) -> Option<PathBuf> {
    let start_dir = default_start_dir();

    if pick_directory {
        if let Ok(out) = Command::new("kdialog")
            .args([
                "--title",
                "选择 Switch 完整固件 / SYSTEM 文件夹",
                "--getexistingdirectory",
                &start_dir,
            ])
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
                "--directory",
                "--title=选择 Switch 完整固件 / SYSTEM 文件夹",
            ])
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
    if prod_keys_has_header_key(&paths.prod_keys) {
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
