//! Structured JSON IPC protocol and SCM_RIGHTS FD passing between
//! the unprivileged `deckshare` CLI and the root-owned `deckshare-wifi-helper`.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::PathBuf,
};

pub const INSTALLED_ROOT: &str = "/var/lib/deckshare/libexec";
pub const INSTALLED_HELPER: &str = "/var/lib/deckshare/libexec/deckshare-wifi-helper";
pub const INSTALLED_PYTHON_DIR: &str = "/var/lib/deckshare/libexec/python";
pub const INSTALLED_MANIFEST: &str = "/var/lib/deckshare/libexec/manifest.json";
pub const SUDOERS_FILE: &str = "/etc/sudoers.d/zz-deckshare-wifi";
pub const LEGACY_SUDOERS_FILE: &str = "/etc/sudoers.d/deckshare-wifi";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum HelperRequest {
    Ping,
    Scan {
        interface: String,
        channel: Option<u8>,
        capacity: Option<u8>,
        game_id: Option<String>,
        watch: bool,
        windows: u16,
        allow_no_ethernet: bool,
        keys_path: PathBuf,
    },
    Preview {
        interface: String,
        channel: Option<u8>,
        capacity: Option<u8>,
        game_id: Option<String>,
        cover_only: bool,
        host_only: bool,
        members_only: bool,
        allow_no_ethernet: bool,
        keys_path: PathBuf,
        passphrase_path: PathBuf,
        out_dir: PathBuf,
    },
    Connect {
        interface: String,
        channel: Option<u8>,
        capacity: Option<u8>,
        game_id: Option<String>,
        connect_only: bool,
        standard_ldn: bool,
        allow_no_ethernet: bool,
        keys_path: PathBuf,
        passphrase_path: Option<PathBuf>,
        fd_socket: Option<PathBuf>,
    },
}

impl HelperRequest {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Ping => Ok(()),
            Self::Scan {
                interface,
                channel,
                capacity,
                game_id,
                windows,
                ..
            } => {
                validate_interface_name(interface)?;
                validate_optional_filters(*channel, *capacity, game_id.as_deref())?;
                ensure!((1..=360).contains(windows), "windows must be 1..=360");
                Ok(())
            }
            Self::Preview {
                interface,
                channel,
                capacity,
                game_id,
                cover_only,
                host_only,
                members_only,
                ..
            } => {
                validate_interface_name(interface)?;
                validate_optional_filters(*channel, *capacity, game_id.as_deref())?;
                let modes = usize::from(*cover_only)
                    + usize::from(*host_only)
                    + usize::from(*members_only);
                ensure!(modes <= 1, "at most one of cover_only/host_only/members_only may be set");
                Ok(())
            }
            Self::Connect {
                interface,
                channel,
                capacity,
                game_id,
                ..
            } => {
                validate_interface_name(interface)?;
                validate_optional_filters(*channel, *capacity, game_id.as_deref())?;
                Ok(())
            }
        }
    }
}

pub fn validate_interface_name(iface: &str) -> Result<()> {
    ensure!(
        !iface.is_empty()
            && iface.len() <= 15
            && iface
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid wireless interface name: {iface}"
    );
    Ok(())
}

fn validate_optional_filters(
    channel: Option<u8>,
    capacity: Option<u8>,
    game_id: Option<&str>,
) -> Result<()> {
    if let Some(ch) = channel {
        ensure!(
            crate::inventory::LDN_CHANNELS.contains(&ch),
            "channel {ch} is not a supported LDN channel"
        );
    }
    if let Some(cap) = capacity {
        ensure!((2..=8).contains(&cap), "capacity must be within 2..=8");
    }
    if let Some(id) = game_id {
        ensure!(
            deckshare_core::catalog::validate_app_id(id),
            "invalid 16-digit hexadecimal game ID: {id}"
        );
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredRoom {
    pub index: usize,
    pub app_id: String,
    pub title: String,
    pub channel: u8,
    pub players: u8,
    pub capacity: u8,
    pub control_port: u16,
    pub rssi_dbm: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default)]
    pub host_ref: Option<String>,
    #[serde(default)]
    pub variant: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum HelperEvent {
    Pong {
        version: String,
        euid: u32,
        python_ldn_ready: bool,
    },
    Log {
        level: String,
        target: String,
        msg: String,
        #[serde(default)]
        fields: serde_json::Value,
    },
    Room(DiscoveredRoom),
    SelectPrompt {
        rooms: Vec<DiscoveredRoom>,
    },
    SocketsReady {
        local_ip: String,
        host_ip: String,
        control_port: u16,
        game_id: String,
        channel: u8,
        temporary_iface: String,
        #[serde(default)]
        host_ref: Option<String>,
        #[serde(default)]
        variant: u8,
    },
    PreviewArtifact {
        kind: String,
        path: PathBuf,
        bytes: usize,
    },
    MembersChanged {
        previous: usize,
        current: usize,
    },
    SessionEnded {
        reason: String,
        code: i32,
    },
    Error {
        stage: String,
        message: String,
    },
    Done {
        code: i32,
    },
}

/// Receive between 1 and `max_fds` file descriptors over a Unix stream socket via SCM_RIGHTS.
#[cfg(unix)]
pub fn recv_fds_vec(sock: &impl AsRawFd, max_fds: usize) -> Result<Vec<OwnedFd>> {
    let mut data = [0u8; 16];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    let cmsg_space =
        unsafe { libc::CMSG_SPACE((max_fds * std::mem::size_of::<RawFd>()) as u32) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_buf.len() as _;

    let received = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if received < 0 {
        return Err(std::io::Error::last_os_error()).context("recvmsg(SCM_RIGHTS) failed");
    }
    ensure!(received > 0, "helper closed FD handoff socket before sending descriptors");

    let mut fds = Vec::with_capacity(max_fds);
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_ptr = libc::CMSG_DATA(cmsg);
                let data_len = (*cmsg).cmsg_len as usize - (data_ptr as usize - cmsg as usize);
                let count = data_len / std::mem::size_of::<RawFd>();
                for i in 0..count {
                    let mut raw: RawFd = -1;
                    std::ptr::copy_nonoverlapping(
                        data_ptr.add(i * std::mem::size_of::<RawFd>()),
                        (&mut raw as *mut RawFd).cast::<u8>(),
                        std::mem::size_of::<RawFd>(),
                    );
                    if raw >= 0 {
                        fds.push(OwnedFd::from_raw_fd(raw));
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Ok(fds)
}

/// Receive exactly `N` file descriptors over a connected Unix domain stream socket via SCM_RIGHTS.
#[cfg(unix)]
pub fn recv_fds<const N: usize>(sock: &impl AsRawFd) -> Result<[OwnedFd; N]> {
    let fds = recv_fds_vec(sock, N)?;
    if fds.len() != N {
        bail!("expected {N} sockets via SCM_RIGHTS, received {}", fds.len());
    }
    Ok(fds.try_into().ok().unwrap())
}

/// Send file descriptors over a connected Unix domain stream socket via SCM_RIGHTS.
#[cfg(unix)]
pub fn send_fds(sock: &impl AsRawFd, fds: &[RawFd]) -> Result<()> {
    let payload = b"DSFD";
    let mut iov = libc::iovec {
        iov_base: payload.as_ptr() as *mut _,
        iov_len: payload.len(),
    };
    let fds_bytes = std::mem::size_of_val(fds);
    let cmsg_space = unsafe { libc::CMSG_SPACE(fds_bytes as u32) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_buf.len() as _;

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fds_bytes as u32) as _;
        std::ptr::copy_nonoverlapping(
            fds.as_ptr().cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            fds_bytes,
        );
    }

    let sent = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, 0) };
    if sent < 0 {
        return Err(std::io::Error::last_os_error()).context("sendmsg(SCM_RIGHTS) failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn validates_helper_requests() {
        let req = HelperRequest::Scan {
            interface: "wlp4s0".into(),
            channel: Some(6),
            capacity: Some(2),
            game_id: Some("0400D5302788C000".into()),
            watch: false,
            windows: 1,
            allow_no_ethernet: false,
            keys_path: PathBuf::from("/tmp/prod.keys"),
        };
        assert!(req.validate().is_ok());

        assert!(validate_interface_name("../etc").is_err());
        assert!(validate_interface_name("wlan0;rm").is_err());
    }

    #[test]
    fn scm_rights_passes_descriptors_between_sockets() {
        let (a, b) = UnixStream::pair().unwrap();
        let (pipe_r, pipe_w) = UnixStream::pair().unwrap();
        send_fds(&a, &[pipe_r.as_raw_fd(), pipe_w.as_raw_fd()]).unwrap();
        let [rx_a, rx_b]: [OwnedFd; 2] = recv_fds(&b).unwrap();
        assert!(rx_a.as_raw_fd() >= 0);
        assert!(rx_b.as_raw_fd() >= 0);
    }
}
