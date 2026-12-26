//! One-time root installation, verification, and clean removal of the passwordless Wi-Fi helper.
//! Installs exclusively under /var/lib/deckshare/libexec and /etc/sudoers.d/deckshare-wifi
//! so SteamOS read-only /usr remains untouched.
use crate::protocol::{
    HelperEvent, HelperRequest, INSTALLED_HELPER, INSTALLED_MANIFEST, INSTALLED_PYTHON_DIR,
    INSTALLED_ROOT, LEGACY_SUDOERS_FILE, SUDOERS_FILE,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelperManifest {
    pub version: String,
    pub installed_for_user: String,
    pub helper_sha256: String,
    pub python_backend_sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SetupStatus {
    pub helper_installed: bool,
    pub sudoers_present: bool,
    pub manifest: Option<HelperManifest>,
    pub passwordless_ping_ok: bool,
    pub python_ldn_ready: bool,
    pub detail: String,
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    Ok(deckshare_core::ldn::hex(&Sha256::digest(&bytes)))
}

fn set_owner_root_and_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("failed to chmod {:o} {}", mode, path.display()))?;
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    let rc = unsafe { libc::lchown(c_path.as_ptr(), 0, 0) };
    ensure!(
        rc == 0,
        "failed to chown root:root {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn copy_dir_root_readonly(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    set_owner_root_and_mode(dst, 0o755)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        let meta = fs::symlink_metadata(&s)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_dir_root_readonly(&s, &d)?;
        } else if meta.is_file() {
            fs::copy(&s, &d)?;
            set_owner_root_and_mode(&d, 0o644)?;
        }
    }
    Ok(())
}

fn detect_installing_user() -> Result<String> {
    if let Ok(sudo_user) = std::env::var("SUDO_USER")
        && !sudo_user.is_empty()
        && sudo_user != "root"
    {
        validate_unix_username(&sudo_user)?;
        return Ok(sudo_user);
    }
    if let Ok(pk_uid) = std::env::var("PKEXEC_UID")
        && let Ok(uid) = pk_uid.parse::<u32>()
        && uid > 0
        && let Some(name) = username_for_uid(uid)
    {
        validate_unix_username(&name)?;
        return Ok(name);
    }
    bail!(
        "cannot determine invoking non-root username; run via `sudo deckshare setup install` from your normal user account"
    )
}

fn validate_unix_username(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
        "unsafe username for sudoers rule: {name}"
    );
    Ok(())
}

fn username_for_uid(uid: u32) -> Option<String> {
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() || (*pw).pw_name.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr((*pw).pw_name)
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

/// Locate the compiled `deckshare-wifi-helper` binary and `python/` backend directory
/// next to the running `deckshare` executable or in the repository tree.
pub fn locate_install_sources(
    explicit_helper: Option<&Path>,
    explicit_python_dir: Option<&Path>,
    explicit_ldn_vendor: Option<&Path>,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>)> {
    let exe = std::env::current_exe().context("cannot determine current executable path")?;
    let exe_dir = exe.parent().unwrap_or_else(|| Path::new("."));

    let helper = if let Some(p) = explicit_helper {
        p.to_path_buf()
    } else {
        let candidate = exe_dir.join("deckshare-wifi-helper");
        ensure!(
            candidate.is_file(),
            "deckshare-wifi-helper binary not found next to {}; build the workspace or pass --helper-bin",
            exe.display()
        );
        candidate
    };

    let python_dir = if let Some(p) = explicit_python_dir {
        p.to_path_buf()
    } else {
        let candidates = [
            PathBuf::from("python"),
            exe_dir.join("python"),
            exe_dir.join("../../python"),
            exe_dir.join("../../../python"),
        ];
        candidates
            .into_iter()
            .find(|p| p.join("ldn_backend.py").is_file())
            .context("could not locate python/ldn_backend.py; pass --python-dir explicitly")?
    };

    let ldn_vendor = if let Some(p) = explicit_ldn_vendor {
        Some(p.to_path_buf())
    } else {
        // Optional local vendor checkout if user keeps Deck-Receiver/build/ldn adjacent.
        let candidates = [
            python_dir.join("vendor"),
            python_dir.join("../../Deck-Receiver/build/ldn"),
            PathBuf::from("../Deck-Receiver/build/ldn"),
            exe_dir.join("../../../Deck-Receiver/build/ldn"),
            exe_dir.join("../../../../Deck-Receiver/build/ldn"),
        ];
        candidates
            .into_iter()
            .find(|p| p.join("ldn-0.0.22").is_dir() || p.join("ldn").is_dir())
    };

    Ok((helper, python_dir, ldn_vendor))
}

/// Perform the one-time root installation of the passwordless Wi-Fi helper.
pub fn install_helper(
    target_user: Option<&str>,
    explicit_helper: Option<&Path>,
    explicit_python_dir: Option<&Path>,
    explicit_ldn_vendor: Option<&Path>,
) -> Result<HelperManifest> {
    let euid = unsafe { libc::geteuid() };
    ensure!(
        euid == 0,
        "one-time installation requires root privileges; run `sudo deckshare setup install`"
    );

    let user = match target_user {
        Some(u) => {
            validate_unix_username(u)?;
            u.to_owned()
        }
        None => detect_installing_user()?,
    };

    let (helper_src, python_src, ldn_vendor_src) =
        locate_install_sources(explicit_helper, explicit_python_dir, explicit_ldn_vendor)?;
    let backend_src = python_src.join("ldn_backend.py");
    ensure!(
        backend_src.is_file(),
        "missing {}",
        backend_src.display()
    );

    // 1. Create root-owned /var/lib/deckshare/libexec (persistent on SteamOS without touching /usr).
    let root_parent = Path::new("/var/lib/deckshare");
    fs::create_dir_all(INSTALLED_ROOT)?;
    set_owner_root_and_mode(root_parent, 0o755)?;
    set_owner_root_and_mode(Path::new(INSTALLED_ROOT), 0o755)?;

    // 2. Install helper binary atomically with root:root 0755.
    let helper_dst = Path::new(INSTALLED_HELPER);
    let helper_tmp = Path::new(INSTALLED_ROOT).join(".deckshare-wifi-helper.new");
    fs::copy(&helper_src, &helper_tmp).context("failed to copy deckshare-wifi-helper")?;
    set_owner_root_and_mode(&helper_tmp, 0o755)?;
    fs::rename(&helper_tmp, helper_dst)?;

    // 3. Install frozen Python LDN backend & optional vendored ldn runtime as root-owned read-only files.
    let py_dst = Path::new(INSTALLED_PYTHON_DIR);
    if py_dst.exists() {
        fs::remove_dir_all(py_dst)?;
    }
    copy_dir_root_readonly(&python_src, py_dst)?;

    if let Some(vendor_src) = ldn_vendor_src {
        let vendor_dst = py_dst.join("vendor");
        fs::create_dir_all(&vendor_dst)?;
        set_owner_root_and_mode(&vendor_dst, 0o755)?;
        for sub in ["ldn-0.0.22/ldn", "deps"] {
            let s = vendor_src.join(sub);
            if s.is_dir() {
                let d = if sub == "ldn-0.0.22/ldn" {
                    vendor_dst.join("ldn")
                } else {
                    vendor_dst.join("deps")
                };
                copy_dir_root_readonly(&s, &d)?;
            }
        }
    }

    let manifest = HelperManifest {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        installed_for_user: user.clone(),
        helper_sha256: sha256_file(helper_dst)?,
        python_backend_sha256: sha256_file(&py_dst.join("ldn_backend.py"))?,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    fs::write(INSTALLED_MANIFEST, &manifest_bytes)?;
    set_owner_root_and_mode(Path::new(INSTALLED_MANIFEST), 0o644)?;

    // 4. Write strict no-wildcard sudoers rule and validate with `visudo -cf` before installing.
    let sudoers_content = format!(
        "# Managed by DeckShare (`deckshare setup install`)\n\
         # Allows passwordless execution of the root-owned Wi-Fi helper with no CLI arguments.\n\
         Defaults!{INSTALLED_HELPER} !requiretty, env_reset\n\
         {user} ALL=(root) NOPASSWD: {INSTALLED_HELPER}\n"
    );
    let tmp_sudoers = Path::new("/etc/sudoers.d/.deckshare-wifi.tmp");
    fs::write(tmp_sudoers, sudoers_content.as_bytes())
        .context("failed to stage temporary sudoers file")?;
    set_owner_root_and_mode(tmp_sudoers, 0o440)?;

    let check = Command::new("visudo")
        .args(["-cf"])
        .arg(tmp_sudoers)
        .output();
    match check {
        Ok(out) if out.status.success() => {
            fs::rename(tmp_sudoers, SUDOERS_FILE)?;
            set_owner_root_and_mode(Path::new(SUDOERS_FILE), 0o440)?;
            // Remove older `deckshare-wifi` filename that sorts before `wheel` on SteamOS.
            if Path::new(LEGACY_SUDOERS_FILE).exists() {
                let _ = fs::remove_file(LEGACY_SUDOERS_FILE);
            }
        }
        Ok(out) => {
            let _ = fs::remove_file(tmp_sudoers);
            bail!(
                "visudo syntax check failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Err(e) => {
            let _ = fs::remove_file(tmp_sudoers);
            return Err(e).context("visudo is required to safely install /etc/sudoers.d rule");
        }
    }

    Ok(manifest)
}

/// Remove the installed Wi-Fi helper and sudoers rule cleanly.
pub fn uninstall_helper() -> Result<()> {
    let euid = unsafe { libc::geteuid() };
    ensure!(
        euid == 0,
        "uninstalling the helper requires root privileges; run `sudo deckshare setup uninstall`"
    );
    if Path::new(SUDOERS_FILE).exists() {
        fs::remove_file(SUDOERS_FILE)?;
    }
    if Path::new(LEGACY_SUDOERS_FILE).exists() {
        fs::remove_file(LEGACY_SUDOERS_FILE)?;
    }
    if Path::new("/var/lib/deckshare").exists() {
        fs::remove_dir_all("/var/lib/deckshare")?;
    }
    Ok(())
}

/// Check whether passwordless helper authorization is installed and responding to `Ping`.
pub fn check_status() -> SetupStatus {
    let helper_installed = Path::new(INSTALLED_HELPER).is_file();
    let sudoers_present = Path::new(SUDOERS_FILE).exists();
    let manifest = fs::read_to_string(INSTALLED_MANIFEST)
        .ok()
        .and_then(|s| serde_json::from_str::<HelperManifest>(&s).ok());

    if !helper_installed {
        return SetupStatus {
            helper_installed,
            sudoers_present,
            manifest,
            passwordless_ping_ok: false,
            python_ldn_ready: false,
            detail: "Wi-Fi helper is not installed. Run `sudo deckshare setup install` once."
                .to_owned(),
        };
    }

    match ping_installed_helper() {
        Ok((version, euid, ldn_ready)) => SetupStatus {
            helper_installed,
            sudoers_present,
            manifest,
            passwordless_ping_ok: euid == 0,
            python_ldn_ready: ldn_ready,
            detail: format!(
                "Passwordless helper v{version} active (euid={euid}, python_ldn_ready={ldn_ready})."
            ),
        },
        Err(err) => SetupStatus {
            helper_installed,
            sudoers_present,
            manifest,
            passwordless_ping_ok: false,
            python_ldn_ready: false,
            detail: format!(
                "Helper installed but passwordless invocation failed ({err}). Re-run `sudo deckshare setup install`."
            ),
        },
    }
}

pub fn ping_installed_helper() -> Result<(String, u32, bool)> {
    let mut child = Command::new("/usr/bin/sudo")
        .args(["-n", INSTALLED_HELPER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to invoke sudo -n on installed helper")?;
    {
        let stdin = child.stdin.as_mut().context("helper stdin missing")?;
        serde_json::to_writer(&mut *stdin, &HelperRequest::Ping)?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;
    }
    drop(child.stdin.take());
    let stdout = child.stdout.take().context("helper stdout missing")?;
    let mut pong = None;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        if let Ok(HelperEvent::Pong {
            version,
            euid,
            python_ldn_ready,
        }) = serde_json::from_str::<HelperEvent>(&line)
        {
            pong = Some((version, euid, python_ldn_ready));
        }
    }
    let status = child.wait()?;
    ensure!(status.success(), "helper exited with {status}");
    pong.context("helper did not return a pong event")
}
