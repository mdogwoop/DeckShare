//! Minimal root-owned Wi-Fi helper for DeckShare.
//!
//! Security contract:
//! - Accepts zero CLI arguments (matches the no-wildcard /etc/sudoers.d/deckshare-wifi rule).
//! - Reads exactly one strongly-typed JSON `HelperRequest` line from stdin.
//! - Validates that the target interface exists as a real wireless device under /sys/class/net.
//! - Clears untrusted environment variables before executing the root-owned frozen Python LDN backend.
use anyhow::{Context, Result, bail, ensure};
use deckshare_wifi::protocol::{HelperEvent, HelperRequest, INSTALLED_PYTHON_DIR};
use std::{
    fs,
    io::{self, BufRead, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn emit(event: &HelperEvent) {
    if let Ok(line) = serde_json::to_string(event) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn resolve_python_dir(euid: u32) -> Result<PathBuf> {
    let installed = PathBuf::from(INSTALLED_PYTHON_DIR);
    if installed.join("ldn_backend.py").is_file() {
        if euid == 0 {
            let meta = fs::symlink_metadata(&installed)?;
            ensure!(
                !meta.file_type().is_symlink() && meta.uid() == 0,
                "installed python backend directory must be owned by root"
            );
            let script_meta = fs::symlink_metadata(installed.join("ldn_backend.py"))?;
            ensure!(
                !script_meta.file_type().is_symlink() && script_meta.uid() == 0,
                "installed ldn_backend.py must be owned by root"
            );
        }
        return Ok(installed);
    }

    // Fallback only for unprivileged local development testing.
    if euid != 0 {
        let local = PathBuf::from("python");
        if local.join("ldn_backend.py").is_file() {
            return Ok(local);
        }
    }
    bail!(
        "frozen Python LDN backend not found at {}; run `sudo deckshare setup install`",
        installed.display()
    )
}

fn check_python_ldn_ready(py_dir: &Path) -> bool {
    let vendor_ldn = py_dir.join("vendor");
    let vendor_deps = py_dir.join("vendor/deps");
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.args(["-I", "-c", "import sys; sys.path[:0]=sys.argv[1:]; import ldn, trio; print('ok')"])
        .arg(&vendor_ldn)
        .arg(&vendor_deps)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

fn verify_wireless_interface(iface: &str) -> Result<()> {
    let dev = Path::new("/sys/class/net").join(iface);
    ensure!(
        dev.join("phy80211").exists() || dev.join("wireless").exists(),
        "interface `{iface}` is not a Linux wireless device"
    );
    Ok(())
}

fn run() -> Result<i32> {
    ensure!(
        std::env::args_os().len() == 1,
        "deckshare-wifi-helper does not accept CLI arguments; send JSON on stdin"
    );

    let euid = unsafe { libc::geteuid() };
    let mut stdin = io::stdin().lock();
    let mut first_line = String::new();
    let n = stdin.read_line(&mut first_line)?;
    ensure!(n > 0, "empty request on stdin");

    let req: HelperRequest =
        serde_json::from_str(first_line.trim()).context("invalid JSON HelperRequest")?;
    req.validate()?;

    if matches!(req, HelperRequest::Ping) {
        let ldn_ready = resolve_python_dir(euid)
            .map(|d| check_python_ldn_ready(&d))
            .unwrap_or(false);
        emit(&HelperEvent::Pong {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            euid,
            python_ldn_ready: ldn_ready,
        });
        emit(&HelperEvent::Done { code: 0 });
        return Ok(0);
    }

    ensure!(
        euid == 0,
        "wireless operations require root; run `sudo deckshare setup install` once"
    );

    let iface = match &req {
        HelperRequest::Scan { interface, .. }
        | HelperRequest::Preview { interface, .. }
        | HelperRequest::Connect { interface, .. } => interface.as_str(),
        HelperRequest::Ping => unreachable!(),
    };
    verify_wireless_interface(iface)?;

    let py_dir = resolve_python_dir(euid)?;
    let script = py_dir.join("ldn_backend.py");
    let invoking_uid = std::env::var("SUDO_UID")
        .or_else(|_| std::env::var("PKEXEC_UID"))
        .unwrap_or_default();

    let mut child = Command::new("/usr/bin/python3")
        .arg("-I")
        .arg(&script)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("LANG", "C.UTF-8")
        .env("DECKSHARE_PY_DIR", &py_dir)
        .env("DECKSHARE_INVOKING_UID", invoking_uid)
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .context("failed to execute frozen Python LDN backend")?;

    {
        let mut child_stdin = child.stdin.take().context("child stdin unavailable")?;
        child_stdin.write_all(first_line.as_bytes())?;
        child_stdin.flush()?;
        // Forward any interactive room-selection lines until stdin closes.
        let mut rest = String::new();
        while stdin.read_line(&mut rest)? > 0 {
            if child_stdin.write_all(rest.as_bytes()).is_err() {
                break;
            }
            let _ = child_stdin.flush();
            rest.clear();
        }
    }

    let status = child.wait()?;
    Ok(status.code().unwrap_or(1))
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            emit(&HelperEvent::Error {
                stage: "wifi-helper".to_owned(),
                message: format!("{err:#}"),
            });
            emit(&HelperEvent::Done { code: 1 });
            std::process::exit(1);
        }
    }
}
