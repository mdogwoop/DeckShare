//! Runtime environment detection (SteamOS Gamescope vs Desktop Mode),
//! AppImage path resolution, GUI `pkexec` Wi-Fi helper setup, and Steam shortcut registration.
use anyhow::{Context, Result, bail, ensure};
use deckshare_wifi::install::check_status;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct RuntimeEnvironment {
    pub is_gamescope: bool,
    pub appimage_path: Option<PathBuf>,
    pub appdir_path: Option<PathBuf>,
}

impl RuntimeEnvironment {
    pub fn is_desktop(&self) -> bool {
        !self.is_gamescope
    }
}

/// Pure, unit-testable Gamescope vs Desktop classifier.
pub fn detect_gamescope_from_vars(
    gamescope_wayland_display: Option<&str>,
    steam_gamepad_ui: Option<&str>,
    xdg_current_desktop: Option<&str>,
    desktop_session: Option<&str>,
) -> bool {
    if gamescope_wayland_display.is_some_and(|v| !v.trim().is_empty()) {
        return true;
    }
    let desk = xdg_current_desktop.unwrap_or("").to_ascii_lowercase();
    let sess = desktop_session.unwrap_or("").to_ascii_lowercase();
    if desk.contains("gamescope") || sess.contains("gamescope") {
        return true;
    }
    let has_standard_desktop = desk.contains("kde")
        || desk.contains("plasma")
        || desk.contains("gnome")
        || desk.contains("xfce")
        || desk.contains("sway")
        || desk.contains("hyprland")
        || sess.contains("plasma");
    if steam_gamepad_ui.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        && !has_standard_desktop
    {
        return true;
    }
    false
}

/// Detect whether we are running inside Steam Gaming Mode (Gamescope) or Desktop Mode,
/// and capture AppImage paths when launched from a `.AppImage`.
pub fn detect_runtime_environment() -> RuntimeEnvironment {
    // Allow developer override for testing either flow explicitly.
    let is_gamescope = match env::var("DECKSHARE_FORCE_MODE").ok().as_deref() {
        Some("gamescope") => true,
        Some("desktop") => false,
        _ => {
            let gs = env::var("GAMESCOPE_WAYLAND_DISPLAY").ok();
            let ui = env::var("SteamGamepadUI")
                .ok()
                .or_else(|| env::var("STEAM_GAMEPADUI").ok());
            let xdg = env::var("XDG_CURRENT_DESKTOP").ok();
            let sess = env::var("DESKTOP_SESSION").ok();
            detect_gamescope_from_vars(
                gs.as_deref(),
                ui.as_deref(),
                xdg.as_deref(),
                sess.as_deref(),
            )
        }
    };

    let appimage_path = env::var_os("APPIMAGE")
        .or_else(|| env::var_os("DECKSHARE_APPIMAGE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let appdir_path = env::var_os("APPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    RuntimeEnvironment {
        is_gamescope,
        appimage_path,
        appdir_path,
    }
}

fn exe_dir() -> Option<PathBuf> {
    env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Locate the `deckshare` CLI binary (AppImage `usr/bin` -> sibling -> repo target -> PATH).
pub fn locate_deckshare_cli(rt: &RuntimeEnvironment) -> PathBuf {
    if let Some(appdir) = &rt.appdir_path {
        let p = appdir.join("usr/bin/deckshare");
        if p.is_file() {
            return p;
        }
    }
    if let Some(dir) = exe_dir() {
        let sibling = dir.join("deckshare");
        if sibling.is_file() {
            return sibling;
        }
        // Development tree: target/x86_64-unknown-linux-gnu/release -> musl/release
        if let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            for rel in [
                "target/x86_64-unknown-linux-musl/release/deckshare",
                "target/release/deckshare",
                "target/x86_64-unknown-linux-musl/debug/deckshare",
            ] {
                let cand = repo_root.join(rel);
                if cand.is_file() {
                    return cand;
                }
            }
        }
    }
    PathBuf::from("deckshare")
}

/// Locate `deckshare-wifi-helper` binary for one-time GUI root installation.
pub fn locate_wifi_helper_bin(rt: &RuntimeEnvironment) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdir) = &rt.appdir_path {
        candidates.push(appdir.join("usr/bin/deckshare-wifi-helper"));
    }
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("deckshare-wifi-helper"));
        if let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            candidates.push(repo_root.join("target/x86_64-unknown-linux-musl/release/deckshare-wifi-helper"));
            candidates.push(repo_root.join("target/release/deckshare-wifi-helper"));
            candidates.push(repo_root.join("target/x86_64-unknown-linux-musl/debug/deckshare-wifi-helper"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Locate the bundled `python/` directory containing `ldn_backend.py` (and optional `vendor/`).
pub fn locate_python_dir(rt: &RuntimeEnvironment) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdir) = &rt.appdir_path {
        candidates.push(appdir.join("usr/share/deckshare/python"));
    }
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("../share/deckshare/python"));
        candidates.push(dir.join("../python"));
        if let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            candidates.push(repo_root.join("python"));
        }
    }
    candidates.push(PathBuf::from("python"));
    candidates
        .into_iter()
        .find(|p| p.join("ldn_backend.py").is_file())
}

fn locate_icon_svg(rt: &RuntimeEnvironment) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdir) = &rt.appdir_path {
        candidates.push(appdir.join("usr/share/deckshare/assets/deckshare-icon.svg"));
        candidates.push(appdir.join("deckshare.svg"));
    }
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("../share/deckshare/assets/deckshare-icon.svg"));
        if let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            candidates.push(repo_root.join("assets/deckshare-icon.svg"));
        }
    }
    candidates.push(PathBuf::from("assets/deckshare-icon.svg"));
    candidates.into_iter().find(|p| p.is_file())
}

fn locate_add_to_steam_script(rt: &RuntimeEnvironment) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdir) = &rt.appdir_path {
        candidates.push(appdir.join("usr/share/deckshare/scripts/add-to-steam.py"));
    }
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("../share/deckshare/scripts/add-to-steam.py"));
        if let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            candidates.push(repo_root.join("scripts/add-to-steam.py"));
        }
    }
    candidates.push(PathBuf::from("scripts/add-to-steam.py"));
    candidates.into_iter().find(|p| p.is_file())
}

struct TempStageGuard(PathBuf);

impl Drop for TempStageGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_dir_readable(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755))?;
    for entry in fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let meta = fs::metadata(&src_path)
            .with_context(|| format!("stat {}", src_path.display()))?;
        if meta.is_dir() {
            copy_dir_readable(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)
                .with_context(|| format!("copy {} -> {}", src_path.display(), dst_path.display()))?;
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                0o755
            } else {
                0o644
            };
            fs::set_permissions(&dst_path, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// Stage the CLI, Wi-Fi helper, and Python LDN tree into a root-readable directory under `/tmp`.
/// Standard AppImage FUSE mounts do not pass `allow_root`, so `pkexec` (running as UID 0)
/// gets EACCES if pointed directly at `/tmp/.mount_*`.
fn stage_pkexec_payload(
    cli: &Path,
    helper: &Path,
    py_dir: &Path,
) -> Result<(TempStageGuard, PathBuf, PathBuf, PathBuf)> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stage_root = env::temp_dir().join(format!(
        "deckshare-pkexec-stage-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&stage_root)
        .with_context(|| format!("create staging dir {}", stage_root.display()))?;
    fs::set_permissions(&stage_root, fs::Permissions::from_mode(0o755))?;
    let guard = TempStageGuard(stage_root.clone());

    let staged_cli = stage_root.join("deckshare");
    fs::copy(cli, &staged_cli)
        .with_context(|| format!("stage CLI {}", cli.display()))?;
    fs::set_permissions(&staged_cli, fs::Permissions::from_mode(0o755))?;

    let staged_helper = stage_root.join("deckshare-wifi-helper");
    fs::copy(helper, &staged_helper)
        .with_context(|| format!("stage helper {}", helper.display()))?;
    fs::set_permissions(&staged_helper, fs::Permissions::from_mode(0o755))?;

    let staged_py = stage_root.join("python");
    copy_dir_readable(py_dir, &staged_py)?;

    Ok((guard, staged_cli, staged_helper, staged_py))
}

/// Install the one-time root Wi-Fi helper via Desktop Mode's graphical `pkexec` prompt.
/// Copies helper & Python LDN runtime into root-owned `/var/lib/deckshare/libexec/`
/// so it persists even after an AppImage unmounts.
pub fn install_wifi_helper_via_pkexec(rt: &RuntimeEnvironment) -> Result<String> {
    ensure!(
        rt.is_desktop(),
        "无线守护程序授权需要在桌面模式下通过系统密码弹窗完成"
    );
    let cli = locate_deckshare_cli(rt);
    ensure!(cli.is_file(), "未找到 deckshare 主程序：{}", cli.display());
    let helper = locate_wifi_helper_bin(rt)
        .context("未找到 deckshare-wifi-helper 程序，请确认安装包完整")?;
    let py_dir = locate_python_dir(rt)
        .context("未找到内置 Python LDN 无线后端目录")?;

    let (_stage_guard, staged_cli, staged_helper, staged_py) =
        stage_pkexec_payload(&cli, &helper, &py_dir)
            .context("准备管理员授权安装文件失败")?;

    let output = Command::new("pkexec")
        .arg(&staged_cli)
        .args(["setup", "install", "--helper-bin"])
        .arg(&staged_helper)
        .arg("--python-dir")
        .arg(&staged_py)
        .output()
        .context("无法启动系统图形授权弹窗（pkexec），请确认处于桌面模式")?;

    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if code == 126 || code == 127 || stderr.to_ascii_lowercase().contains("dismissed") {
            bail!("已取消管理员授权，未安装无线守护程序");
        }
        if stderr.is_empty() {
            bail!("无线守护程序安装失败（退出码 {code}）");
        }
        bail!("无线守护程序安装失败：{stderr}");
    }

    let status = check_status();
    if status.passwordless_ping_ok {
        Ok("无线守护程序已安装并通过免密验证，后续游戏模式无需再次输入密码".to_owned())
    } else {
        Ok(format!(
            "无线守护程序已安装（状态：{}）",
            status.detail
        ))
    }
}

/// Register the running AppImage (or local launcher) in Steam's `shortcuts.vdf` + `.desktop` menu.
pub fn register_in_steam_shortcut(rt: &RuntimeEnvironment) -> Result<String> {
    let script = locate_add_to_steam_script(rt)
        .context("未找到 Steam 快捷方式注册脚本 add-to-steam.py")?;

    // Prefer exact $APPIMAGE path when launched as an AppImage so Steam launches the AppImage directly.
    let target_exe = if let Some(appimg) = &rt.appimage_path {
        appimg.clone()
    } else if let Some(dir) = exe_dir()
        && let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent())
        && repo_root.join("scripts/launch-deckshare.sh").is_file()
    {
        repo_root.join("scripts/launch-deckshare.sh")
    } else {
        env::current_exe().context("无法获取当前程序路径")?
    };

    let start_dir = target_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));

    // Persist icon outside the ephemeral AppImage mount so Steam always displays the icon.
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/deck"));
    let persisted_icon = home.join(".local/share/deckshare/deckshare-icon.svg");
    let icon_arg = if let Some(src_icon) = locate_icon_svg(rt) {
        if let Some(parent) = persisted_icon.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::copy(&src_icon, &persisted_icon).is_ok() {
            Some(persisted_icon)
        } else {
            Some(src_icon)
        }
    } else {
        None
    };

    let mut cmd = Command::new("python3");
    cmd.arg(&script)
        .args(["--name", "DeckShare", "--exe"])
        .arg(&target_exe)
        .arg("--start-dir")
        .arg(&start_dir);
    if let Some(icon) = &icon_arg {
        cmd.arg("--icon").arg(icon);
    }

    let out = cmd
        .output()
        .context("无法运行 Python Steam 快捷方式注册工具")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if stderr.contains("no Steam userdata") {
            bail!("未在本机检测到 Steam 账号目录，暂无法自动添加非 Steam 游戏");
        }
        bail!("添加 Steam 快捷方式失败：{stderr}");
    }

    Ok("已添加到 Steam 非 Steam 游戏库（重启 Steam 或切回游戏模式即可看到 DeckShare）".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_gamescope_from_desktop_sessions() {
        // Real Steam Deck Desktop Mode (KDE Plasma)
        assert!(!detect_gamescope_from_vars(
            None,
            None,
            Some("KDE"),
            Some("plasma")
        ));
        // Real Steam Deck Gaming Mode (Gamescope)
        assert!(detect_gamescope_from_vars(
            Some("gamescope-0"),
            Some("1"),
            Some("gamescope"),
            None
        ));
        // Gamescope Wayland display alone
        assert!(detect_gamescope_from_vars(
            Some("gamescope-0"),
            None,
            None,
            None
        ));
        // Steam Big Picture inside KDE desktop still counts as desktop
        assert!(!detect_gamescope_from_vars(
            None,
            Some("1"),
            Some("KDE"),
            Some("plasma")
        ));
        // Pure GamepadUI session without desktop environment
        assert!(detect_gamescope_from_vars(None, Some("1"), None, None));
    }

    #[test]
    fn stages_pkexec_payload_and_cleans_up_on_drop() {
        let src = env::temp_dir().join(format!(
            "deckshare-stage-test-src-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&src);
        let py = src.join("python");
        fs::create_dir_all(py.join("vendor/ldn")).unwrap();
        fs::create_dir_all(py.join("__pycache__")).unwrap();
        let cli = src.join("deckshare");
        let helper = src.join("deckshare-wifi-helper");
        fs::write(&cli, b"#!/bin/sh\n").unwrap();
        fs::write(&helper, b"#!/bin/sh\n").unwrap();
        fs::write(py.join("ldn_backend.py"), b"# ok\n").unwrap();
        fs::write(py.join("vendor/ldn/__init__.py"), b"").unwrap();
        fs::write(py.join("__pycache__/ignored.pyc"), b"x").unwrap();

        let staged_root = {
            let (guard, s_cli, s_helper, s_py) = stage_pkexec_payload(&cli, &helper, &py).unwrap();
            assert!(s_cli.is_file());
            assert!(s_helper.is_file());
            assert!(s_py.join("ldn_backend.py").is_file());
            assert!(s_py.join("vendor/ldn/__init__.py").is_file());
            assert!(!s_py.join("__pycache__").exists());
            assert_eq!(fs::metadata(&s_cli).unwrap().permissions().mode() & 0o777, 0o755);
            assert_eq!(fs::metadata(&guard.0).unwrap().permissions().mode() & 0o777, 0o755);
            guard.0.clone()
        };
        assert!(!staged_root.exists());
        let _ = fs::remove_dir_all(&src);
    }
}
