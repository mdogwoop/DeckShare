//! Unprivileged client for communicating with `deckshare-wifi-helper`.
use crate::protocol::{HelperEvent, HelperRequest, INSTALLED_HELPER, recv_fds_vec};
use anyhow::{Context, Result, bail, ensure};
use deckshare_core::logging::forward_helper_log;
use std::{
    io::{BufRead, BufReader, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixListener},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub struct HelperProcess {
    child: Child,
    pub stdin: std::process::ChildStdin,
    pub stdout: BufReader<std::process::ChildStdout>,
}

impl HelperProcess {
    /// Spawn the installed root-owned helper passwordlessly via `sudo -n`.
    /// Falls back to an explicit local binary path when `dev_helper` is supplied.
    pub fn spawn(request: &HelperRequest, dev_helper: Option<&Path>) -> Result<Self> {
        request.validate()?;
        let mut cmd = if let Some(bin) = dev_helper {
            let mut c = Command::new("/usr/bin/sudo");
            c.arg(bin);
            c
        } else if Path::new(INSTALLED_HELPER).is_file() {
            let mut c = Command::new("/usr/bin/sudo");
            c.args(["-n", INSTALLED_HELPER]);
            c
        } else {
            bail!(
                "passwordless Wi-Fi helper is not installed; run `sudo deckshare setup install` once"
            );
        };

        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("failed to launch deckshare-wifi-helper")?;

        let mut stdin = child.stdin.take().context("helper stdin unavailable")?;
        let stdout = BufReader::new(child.stdout.take().context("helper stdout unavailable")?);

        serde_json::to_writer(&mut stdin, request)?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;

        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    pub fn send_choice(&mut self, choice: usize) -> Result<()> {
        writeln!(self.stdin, "{{\"select\":{choice}}}")?;
        self.stdin.flush()?;
        Ok(())
    }

    pub fn next_event(&mut self) -> Result<Option<HelperEvent>> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line)?;
            if n == 0 {
                return Ok(None);
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<HelperEvent>(trimmed) {
                Ok(HelperEvent::Log {
                    level,
                    target,
                    msg,
                    fields,
                }) => {
                    forward_helper_log(&level, &target, &msg, &fields);
                }
                Ok(ev) => return Ok(Some(ev)),
                Err(err) => {
                    tracing::debug!(raw = trimmed, error = %err, "ignoring non-JSON line from wifi helper");
                }
            }
        }
    }

    pub fn finish(&mut self) -> Result<i32> {
        let status = self.child.wait()?;
        Ok(status.code().unwrap_or(1))
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Private per-session Unix socket listener used to receive TCP + 3xUDP FDs from the helper.
pub struct FdHandoffListener {
    listener: UnixListener,
    pub path: PathBuf,
}

impl FdHandoffListener {
    pub fn bind(runtime_dir: &Path) -> Result<Self> {
        deckshare_core::config::ensure_private_dir(runtime_dir)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = runtime_dir.join(format!("fds-{}-{stamp}.sock", std::process::id()));
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("failed to bind FD handoff socket {}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self { listener, path })
    }

    pub fn accept_session_fds_with_cover(&self) -> Result<([OwnedFd; 4], Option<OwnedFd>)> {
        let (stream, _) = self
            .listener
            .accept()
            .context("timed out waiting for helper socket handoff")?;
        // Verify peer is root (the installed helper).
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let rc = unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast(),
                    &mut len,
                )
            };
            ensure!(rc == 0 && cred.uid == 0, "unexpected non-root peer on FD handoff socket");
        }
        let mut fds = recv_fds_vec(&stream, 5)?;
        ensure!(
            fds.len() == 4 || fds.len() == 5,
            "expected 4 or 5 sockets via SCM_RIGHTS, received {}",
            fds.len()
        );
        let cover_fd = if fds.len() == 5 { fds.pop() } else { None };
        let core: [OwnedFd; 4] = fds.try_into().ok().unwrap();
        Ok((core, cover_fd))
    }
}

impl Drop for FdHandoffListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
